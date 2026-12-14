#!/usr/bin/env bash
# Manual check of the OpenVPN login with the client certificate on a hardware
# key (a YubiKey-like PIV token: certificate and EC key in slot 9a), on Linux,
# against a local throwaway OpenVPN server. No root, nothing installed, no
# system setting changed:
#
#   bash engine/e2e/ovpn_hardware_key.sh          # the engine alone (default)
#   bash engine/e2e/ovpn_hardware_key.sh --app    # the server for UniRay
#   ... [--chain profile|key|server]              # where the intermediate is
#
# The server runs in a user and network namespace of its own (unshare -rn):
# an OpenVPN 2 server in server mode needs a TUN device, which `--dev null`
# does not give it, and the namespace lets it make one without root. It
# has a one-time server certificate from a one-time CA, made here and
# removed on exit. The client CAs (zb-root-ca and zb-admin-dev-ca; public
# certificates, only read) are split into the roots (self-signed) and the
# intermediates; --chain says who has the intermediates:
#
#   profile (default)  the server trusts the roots only; the client's profile
#                      carries the intermediates as <extra-certs>, and the
#                      login works only if the client sends them in its TLS
#                      Certificate message (the server logs
#                      "VERIFY OK: depth=1" for the intermediate).
#   key                the server trusts the roots only, the profile has no
#                      intermediate: the engine must find it on the key (a
#                      CA certificate in another PIV slot). ZeBrains' admin
#                      keys hold only their own certificate in 9a, so with
#                      one this is the check that the server refuses a
#                      certificate without its chain ("unable to get local
#                      issuer certificate").
#   server             the server trusts the intermediates too (as before),
#                      the profile's <ca> has them all.
#
# Default mode: uniray-engine and uniray-ovpn (built from this tree into
# build/hwkey/) log in from the same namespace. The PIN is asked here (not
# echoed), goes to the engine in its config file (mode 600, removed by the
# engine once read) and nowhere else. Before each signature the engine says
# "touch" and this script calls notify-send: touch the key then.
#
# --app: the server only, reachable from this computer at 127.0.0.1:<port>
# (a small forwarder into the namespace), and two profiles in build/hwkey/
# to import into a UniRay built from this tree: one with pkcs11-id (the
# hardware key comes from the profile), one without (turn on "Certificate on
# a hardware key" in the network's options). notify-send fires when a client
# starts a TLS handshake, which waits for a touch. Ctrl-C stops it.
#
# Without a real key: the fake pcscd of engine/pcsclite_test.go
# (TestServeFakePCSCD; UNIRAY_FAKE_PCSCD_CA_ON_KEY=1 puts its intermediate
# CA in the retired PIV slot 82, for --chain key).
#
# Environment: CLIENT_CAS (the client CA files, roots and intermediates,
# space-separated), UNIRAY_ENGINE and UNIRAY_OVPN (binaries to use instead
# of building), PORT (UDP, default 21195), PCSCLITE_CSOCK_NAME (pcscd's
# socket, as libpcsclite reads it).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
mode=engine
chain=profile
while (($#)); do
  case "$1" in
    --app) mode=app ;;
    --chain)
      chain="${2:-}"
      shift ;;
    --chain=*) chain="${1#--chain=}" ;;
    *) echo "usage: $0 [--app] [--chain profile|key|server]" >&2; exit 64 ;;
  esac
  shift
done
case "$chain" in profile | key | server) ;; *) echo "--chain: profile, key or server" >&2; exit 64 ;; esac
port="${PORT:-21195}"
cas_dir="$HOME/Work/zebrains-hsm/zb-hsm-backup-20261214"
read -r -a client_cas <<<"${CLIENT_CAS:-$cas_dir/zb-root-ca.pem $cas_dir/zb-admin-dev-ca.pem}"

say() { printf '\033[1m%s\033[0m\n' "$*" >&2; }
die() { printf 'ovpn_hardware_key.sh: %s\n' "$*" >&2; exit 1; }
notify() { notify-send -u critical -a Claude "$1" "${2:-}" || true; }

for tool in openvpn openssl unshare python3 notify-send ip; do
  command -v "$tool" >/dev/null || die "$tool is needed"
done
for ca in "${client_cas[@]}"; do
  [[ -r "$ca" ]] || die "cannot read the client CA $ca (set CLIENT_CAS)"
done
socket="${PCSCLITE_CSOCK_NAME:-/run/pcscd/pcscd.comm}"
if [[ "$mode" == engine && ! -S "$socket" ]]; then
  die "pcscd is not running ($socket): systemctl start pcscd.socket"
fi

# The binaries, built from this tree unless given.
bin="$root/build/hwkey"
mkdir -p "$bin"
engine="${UNIRAY_ENGINE:-$bin/uniray-engine}"
ovpn="${UNIRAY_OVPN:-$bin/uniray-ovpn}"
if [[ "$mode" == engine ]]; then
  if [[ -z "${UNIRAY_ENGINE:-}" ]]; then
    say "Building uniray-engine…"
    bash "$root/scripts/build-engine.sh" x86_64-unknown-linux-gnu "$engine"
  fi
  if [[ -z "${UNIRAY_OVPN:-}" && ! -x "$ovpn" ]]; then
    say "Building uniray-ovpn (Docker, a few minutes the first time)…"
    BUILDX_BUILDER="${BUILDX_BUILDER:-default}" bash "$root/scripts/build-ovpn.sh" x86_64-unknown-linux-gnu "$ovpn"
  fi
fi

work="$(mktemp -d)"
chmod 700 "$work"
pids=()
cleanup() {
  # The engine's stdin (when it runs) closes with fd 3: it stops by itself.
  exec 3>&- 2>/dev/null || true
  # unshare --fork ignores SIGTERM and waits for its child: stop the child.
  for pid in "${pids[@]}"; do
    pkill -TERM -P "$pid" 2>/dev/null || true
    kill "$pid" 2>/dev/null || true
  done
  wait 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# A one-time CA and server certificate for this run.
say "Making a one-time server certificate…"
(
  cd "$work"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout server-ca.key -out server-ca.pem \
    -subj "/CN=uniray-hwkey-test-server-ca" -days 1 -addext basicConstraints=critical,CA:TRUE 2>/dev/null
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout server.key -out server.csr \
    -subj "/CN=uniray-hwkey-test-server" 2>/dev/null
  printf 'extendedKeyUsage=serverAuth\nkeyUsage=digitalSignature\n' >server.ext
  openssl x509 -req -in server.csr -CA server-ca.pem -CAkey server-ca.key -CAcreateserial -out server.pem \
    -days 1 -extfile server.ext 2>/dev/null
  rm server-ca.key server.csr server.ext
)
# The client CAs, each certificate of each file: the roots (self-signed)
# and the intermediates.
: >"$work/roots.pem"
: >"$work/intermediates.pem"
for ca in "${client_cas[@]}"; do
  python3 -I - "$ca" "$work/one-" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
for i, block in enumerate(re.findall(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", text, re.S)):
    with open(f"{sys.argv[2]}{i}.pem", "w") as f:
        f.write(block + "\n")
PY
  for one in "$work"/one-*.pem; do
    if [[ "$(openssl x509 -in "$one" -noout -subject -nameopt RFC2253)" == "subject=$(openssl x509 -in "$one" -noout -issuer -nameopt RFC2253 | cut -d= -f2-)" ]]; then
      cat "$one" >>"$work/roots.pem"
    else
      cat "$one" >>"$work/intermediates.pem"
    fi
    rm "$one"
  done
done
[[ -s "$work/roots.pem" ]] || die "no root (self-signed) certificate among the client CAs"
cat "$work/roots.pem" "$work/intermediates.pem" >"$work/client-cas.pem"
if [[ "$chain" == server ]]; then
  cp "$work/client-cas.pem" "$work/server-trusts.pem"
else
  cp "$work/roots.pem" "$work/server-trusts.pem"
  [[ -s "$work/intermediates.pem" ]] || say "Warning: no intermediate CA among the client CAs: nothing for the chain to carry."
fi
say "Chain: $chain. The server trusts for clients: $(grep -c 'BEGIN CERT' "$work/server-trusts.pem") certificate(s), $(grep -c 'BEGIN CERT' "$work/intermediates.pem") intermediate(s) $(
  case "$chain" in profile) echo "in the profile's <extra-certs>" ;; key) echo "left for the key" ;; server) echo "at the server" ;; esac)."

# The profile: the server's CA to check it by, the client CAs the chain
# mode gives it, by which the engine picks the certificate when the key
# holds several.
profile() {
  printf 'client\ndev tun\nproto udp\nremote 127.0.0.1 %s\nnobind\nremote-cert-tls server\nverb 3\n' "$port"
  if [[ "$1" == pkcs11 ]]; then
    # As OpenVPN 2 would take the key: slot 9a is CKA_ID 01.
    printf "pkcs11-providers /usr/lib/opensc-pkcs11.so\npkcs11-id 'piv_II/PKCS\\\\x2315\\\\x20emulated/0/PIV/01'\n"
  fi
  printf '<ca>\n'
  if [[ "$chain" == server ]]; then
    cat "$work/server-ca.pem" "$work/client-cas.pem"
  else
    cat "$work/server-ca.pem" "$work/roots.pem"
  fi
  printf '</ca>\n'
  if [[ "$chain" == profile && -s "$work/intermediates.pem" ]]; then
    printf '<extra-certs>\n'
    cat "$work/intermediates.pem"
    printf '</extra-certs>\n'
  fi
}

# The server, in a user and network namespace of its own.
cat >"$work/server.sh" <<EOF
ip link set lo up
exec openvpn --dev tun --disable-dco --server 10.99.0.0 255.255.255.0 --topology subnet \\
  --proto udp --local 127.0.0.1 --port $port --ca "$work/server-trusts.pem" \\
  --cert "$work/server.pem" --key "$work/server.key" --dh none --verb 4 \\
  --push "route 10.98.0.0 255.255.255.0" --keepalive 10 60
EOF
unshare -rn --fork --kill-child bash "$work/server.sh" >"$work/server.log" 2>&1 &
ns=$!
pids+=("$ns")
for _ in $(seq 50); do
  grep -q "Initialization Sequence Completed" "$work/server.log" 2>/dev/null && break
  kill -0 "$ns" 2>/dev/null || { cat "$work/server.log" >&2; die "the server did not start"; }
  sleep 0.2
done
grep -q "Initialization Sequence Completed" "$work/server.log" || { cat "$work/server.log" >&2; die "the server did not start"; }
say "The test server is up in its namespace (UDP 127.0.0.1:$port)."

if [[ "$mode" == app ]]; then
  # A forwarder from this computer's 127.0.0.1:port into the namespace: it
  # binds here, then moves into the namespace (the socket stays here).
  python3 -I - "$ns" "$port" <<'PY' &
import os, select, socket, sys
pid, port = int(sys.argv[1]), int(sys.argv[2])
outside = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
outside.bind(("127.0.0.1", port))
for kind, flag in (("user", os.CLONE_NEWUSER), ("net", os.CLONE_NEWNET)):
    fd = os.open(f"/proc/{pid}/ns/{kind}", os.O_RDONLY)
    os.setns(fd, flag)
    os.close(fd)
inside = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
inside.connect(("127.0.0.1", port))
client = None
while True:
    ready, _, _ = select.select([outside, inside], [], [])
    if outside in ready:
        data, client = outside.recvfrom(65535)
        inside.send(data)
    if inside in ready:
        data = inside.recv(65535)
        if client:
            outside.sendto(data, client)
PY
  pids+=("$!")
  profile pkcs11 >"$bin/zb-hwkey-test.ovpn"
  profile plain >"$bin/zb-hwkey-test-switch.ovpn"
  say "Import into UniRay (built from this branch), «Маршруты» → корпоративные сети:"
  say "  $bin/zb-hwkey-test.ovpn         (pkcs11-id: the hardware key from the profile)"
  say "  $bin/zb-hwkey-test-switch.ovpn  (turn on «Сертификат с аппаратного ключа»)"
  say "Connect it: UniRay asks for the PIN, then touch the key. Ctrl-C stops the server."
  # A new client's session ("Re-using SSL/TLS context", verb 4) or a
  # renegotiation ("soft reset") is a handshake that waits for a touch.
  watch() {
    tail -n0 -F "$work/server.log" 2>/dev/null | while IFS= read -r line; do
      case "$line" in
        *"Re-using SSL/TLS context"* | *"TLS: soft reset"*)
          notify "Коснитесь ключа" "UniRay входит в тестовую сеть OpenVPN: ключ ждёт касания"
          say "A client started a handshake: touch the key." ;;
        *"Peer Connection Initiated"* | *"VERIFY OK: depth=1"* | *"VERIFY ERROR"* | *"TLS Error"* | *"AUTH_FAILED"*)
          say "Server: ${line#* us=* }" ;;
      esac
    done
  }
  # In the background: a foreground pipeline would hold off the traps.
  watch &
  pids+=("$!")
  wait "$!"
  exit 0
fi

# The engine with the hardware key, in the server's namespace.
pin=""
read -r -s -p "PIN of the hardware key (not echoed): " pin </dev/tty || read -r pin
echo >&2
[[ -n "$pin" ]] || die "no PIN"
profile pkcs11 >"$work/client.ovpn"
umask 077
printf '%s' "$pin" | python3 -I -c '
import json, secrets, sys
pin = sys.stdin.read()
binary, profile, out = sys.argv[1], open(sys.argv[2]).read(), sys.argv[3]
config = {"user": "test", "pass": secrets.token_hex(16), "port": 0, "peers": [],
          "ovpn": {"binary": binary, "profile": profile, "hardwareKey": True, "pin": pin}}
with open(out, "w") as f:
    json.dump(config, f)
' "$ovpn" "$work/client.ovpn" "$work/engine.json"
pin=""
# The engine stops when its stdin closes: a FIFO this script holds open.
mkfifo "$work/stdin"
exec 3<>"$work/stdin"
nsenter --preserve-credentials -U -n -t "$ns" "$engine" ovpn --config "$work/engine.json" \
  <"$work/stdin" >/dev/null 2>"$work/engine.log" &
pids+=("$!")
say "The engine is logging in with the hardware key…"
result=1
deadline=$((SECONDS + 90))
seen=0
while ((SECONDS < deadline)); do
  mapfile -t lines < <(tail -n "+$((seen + 1))" "$work/engine.log" 2>/dev/null)
  seen=$((seen + ${#lines[@]}))
  for line in "${lines[@]}"; do
    case "$line" in
      *"engine: corp: touch")
        notify "Коснитесь ключа" "Тестовый вход OpenVPN: ключ ждёт касания"
        say "Touch the key now." ;;
      *"engine: corp: hardware key:"*) say "${line#*engine: corp: }" ;;
      *"engine: corp: up "*)
        say "Connected: ${line#*engine: corp: up }"
        result=0 ;;
      *"engine: corp: down "*)
        say "Failed: ${line#*engine: corp: down }"
        result=2 ;;
    esac
  done
  # The server refused the certificate: the core would retry, each time
  # with a touch of the key.
  if ((result == 1)) && grep -q "VERIFY ERROR" "$work/server.log"; then
    say "Failed: the server refused the certificate."
    result=3
  fi
  ((result != 1)) && break
  sleep 0.2
done
if ((result == 0)); then
  say "OK: the server accepted the certificate from the hardware key."
  grep -E "Peer Connection Initiated|VERIFY OK" "$work/server.log" | tail -4 >&2 || true
  if [[ "$chain" != server ]]; then
    if grep -q "VERIFY OK: depth=1" "$work/server.log"; then
      say "The chain reached the server: it trusts only the root and checked the intermediate the client sent (depth=1)."
    else
      say "Warning: the server logged no intermediate (depth=1): was the certificate issued by the root itself?"
    fi
  fi
elif ((result == 1)); then
  say "No result in 90 s. The engine's log:"
  tail -20 "$work/engine.log" >&2
else
  say "The engine's log:"
  grep -v '^ovpn: \(IV_\|  \)' "$work/engine.log" | tail -25 >&2
  say "The server's log:"
  tail -10 "$work/server.log" >&2
  grep "VERIFY ERROR" "$work/server.log" | tail -2 >&2 || true
  if [[ "$chain" == key ]] && grep -q "VERIFY ERROR: depth=0.*local issuer" "$work/server.log"; then
    say "The server refused the certificate without its chain: the key holds no intermediate CA (expected with a ZeBrains admin key; --chain profile carries it)."
  fi
fi
exit "$result"
