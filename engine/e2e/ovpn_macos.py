"""Run the macOS OpenVPN sidecars against loopback OpenVPN 2.7 and OpenLDAP.

Prepare the native sidecars and install Homebrew openvpn and openldap first.
The PKI, LDAP account and TOTP key are ephemeral test fixtures. OpenVPN uses
a Unix socket in place of a system tunnel. No administrator rights required.
"""

import base64
import contextlib
import hmac
import json
import os
import platform
import select
import socket
import struct
import subprocess
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def brew_prefix(*formula):
    return Path(
        subprocess.check_output(["brew", "--prefix", *formula], text=True).strip()
    )


OVPN = brew_prefix("openvpn") / "sbin/openvpn"
LDAP = brew_prefix("openldap")
SCHEMA = brew_prefix() / "etc/openldap/schema/core.schema"
ARCH = {"arm64": "aarch64", "x86_64": "x86_64"}[platform.machine()]
ENGINE = ROOT / f"src-tauri/binaries/uniray-engine-{ARCH}-apple-darwin"
CHILD = ROOT / f"src-tauri/binaries/uniray-ovpn-{ARCH}-apple-darwin"
SECRET = "JBSWY3DPEHPK3PXP"


def code(step):
    digest = hmac.digest(base64.b32decode(SECRET), struct.pack(">Q", step), "sha1")
    return "%06d" % (
        (struct.unpack_from(">I", digest, digest[-1] & 15)[0] & 0x7FFFFFFF) % 1000000
    )


def cmd(*args):
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=None)


def wait(test):
    end = time.monotonic() + 14
    while not test():
        if time.monotonic() > end:
            raise RuntimeError("timed out")
        time.sleep(0.035)


def gen_pki(d):
    cmd(
        "openssl",
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        str(d / "ca.key"),
        "-out",
        str(d / "ca.pem"),
        "-subj",
        "/CN=Test CA",
        "-days",
        "2",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
    )
    cmd(
        "openssl",
        "req",
        "-new",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        str(d / "server.key"),
        "-out",
        str(d / "server.csr"),
        "-subj",
        "/CN=localhost",
    )
    (d / "ext").write_text(
        "extendedKeyUsage=serverAuth\nkeyUsage=digitalSignature,keyEncipherment\n"
    )
    cmd(
        "openssl",
        "x509",
        "-req",
        "-in",
        str(d / "server.csr"),
        "-CA",
        str(d / "ca.pem"),
        "-CAkey",
        str(d / "ca.key"),
        "-CAcreateserial",
        "-out",
        str(d / "server.pem"),
        "-days",
        "1",
        "-extfile",
        str(d / "ext"),
    )


def run_case(base, mode, ldap):
    d = base / mode
    d.mkdir()
    # OpenVPN hands raw IP datagrams to the server's external TUN program.
    # Echo UDP datagrams, exchanging addresses and ports (IPv4 UDP checksum optional).
    echo = d / "echo"
    echo.write_text("""#!/usr/bin/env python3
import os,socket
s=socket.socket(fileno=int(os.environ['TUNTAP_SOCKET_FD']))
while True:
    p=s.recv(65535)
    if not p: break
    if len(p)<28 or p[0]!=69 or p[9]!=17: continue
    s.send(p[:12]+p[16:20]+p[12:16]+p[22:24]+p[20:22]+p[24:26]+bytes(2)+p[28:])
""")
    echo.chmod(0o700)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    mgmt = str(d / "mgmt")
    conf = d / "server.conf"
    conf.write_text(f"""local 127.0.0.1
port {port}
proto udp4
dev tun
dev-node unix:{echo}
ifconfig-noexec
route-noexec
topology subnet
server 10.83.0.0 255.255.255.0
ca {base}/ca.pem
cert {base}/server.pem
key {base}/server.key
dh none
verify-client-cert none
username-as-common-name
management {mgmt} unix
management-client-auth
management-hold
script-security 2
verb 3
""")
    with contextlib.ExitStack() as ctx:

        def proc(args, name):
            log = ctx.enter_context((d / (name + ".log")).open("w"))
            if name == "engine":
                p = subprocess.Popen(
                    args,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=log,
                    cwd=d,
                )
            else:
                p = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT, cwd=d)

            def stop():
                if p.poll() is None:
                    if name == "engine":
                        p.stdin.close()
                    else:
                        p.terminate()
                    try:
                        p.wait(4)
                    except subprocess.TimeoutExpired:
                        p.kill()
                        p.wait()

            ctx.callback(stop)
            return p

        server = proc([OVPN, "--config", str(conf)], "server")
        wait(lambda: Path(mgmt).exists() or server.poll() is not None)
        if server.poll() is not None:
            raise RuntimeError((d / "server.log").read_text()[-1800:])
        sock = ctx.enter_context(socket.socket(socket.AF_UNIX))
        sock.connect(mgmt)
        attempts = []

        def auth():
            try:
                with sock.makefile("r", encoding="utf8") as file:
                    sock.sendall(b"version 5\nhold release\n")
                    cid = None
                    for line in file:
                        line = line.strip()
                        if line.startswith(">CLIENT:CR_RESPONSE,"):
                            _, cid, key, encoded = line.split(",", 3)
                            ok = base64.b64decode(encoded).decode() in [
                                code(int(time.time() / 30) + i) for i in [-1, 0, 1]
                            ]
                            attempts.append("accepted" if ok else "rejected")
                            sock.sendall(
                                (
                                    f"client-auth-nt {cid} {key}\n"
                                    if ok
                                    else f'client-deny {cid} {key} "invalid OTP"\n'
                                ).encode()
                            )
                            cid = None
                            continue
                        if line.startswith(">CLIENT:CONNECT,"):
                            cid = line.split(",")[1:3]
                            env = {}
                        elif cid and line.startswith(">CLIENT:ENV,"):
                            pair = line.split(",", 1)[1]
                            if pair != "END":
                                k, _, v = pair.partition("=")
                                env[k] = v
                                continue
                            pw = env.get("password", "")
                            who = env.get("username")
                            ok = False
                            codes = [
                                code(int(time.time() / 30) + i) for i in [-1, 0, 1]
                            ]
                            if mode == "pending" and not attempts and ldap(who, pw):
                                assert "crtext" in env.get("IV_SSO", "")
                                decision = (
                                    'client-pending-auth %s %s "CR_TEXT:R:OTP" 30'
                                    % tuple(cid)
                                )
                                attempts.append("pending")
                            elif mode == "dynamic" and not attempts and ldap(who, pw):
                                decision = (
                                    'client-deny %s %s "challenge" "CRV1:R:session:bGFi:OTP"'
                                    % tuple(cid)
                                )
                                attempts.append("challenge")
                            else:
                                if mode in ("append", "rejected"):
                                    ok = pw[-6:] in codes and ldap(who, pw[:-6])
                                if mode == "static":
                                    prefix, passwd, otp = pw.split(":")
                                    ok = (
                                        prefix == "SCRV1"
                                        and base64.b64decode(otp).decode() in codes
                                        and ldap(who, base64.b64decode(passwd).decode())
                                    )
                                if mode == "dynamic":
                                    ok = pw in ["CRV1::session::" + v for v in codes]
                                ok = ok and who == "lab"
                                decision = (
                                    "client-auth-nt %s %s"
                                    if ok
                                    else 'client-deny %s %s "invalid credentials"'
                                ) % tuple(cid)
                                attempts.append("accepted" if ok else "rejected")
                            sock.sendall((decision + "\n").encode())
                            cid = None
            except (OSError, ValueError):
                pass

        threading.Thread(target=auth, daemon=True).start()
        profile = f"client\ndev tun\nproto udp\nnobind\nremote 127.0.0.1 {port}\nauth-user-pass\nremote-cert-tls server\n<ca>\n{(base / 'ca.pem').read_text()}</ca>\n"
        if mode == "static":
            profile += 'static-challenge "OTP" 0\n'
        c = d / "engine.json"
        c.write_text(
            json.dumps(
                dict(
                    user="test",
                    **{"pass": "test"},
                    peers=[os.getpid()],
                    ovpn=dict(
                        binary=str(CHILD),
                        profile=profile,
                        username="lab",
                        password="invalid-password"
                        if mode == "rejected"
                        else "demo-password",
                        otpSecret=SECRET,
                        otpMode="append"
                        if mode in ("append", "rejected")
                        else "challenge",
                    ),
                )
            )
        )
        engine = proc([str(ENGINE), "ovpn", "--config", str(c)], "engine")
        if not select.select([engine.stdout], [], [], 10)[0]:
            raise RuntimeError("engine did not announce its SOCKS port")
        listen = int(engine.stdout.readline().split()[1])

        def logs():
            return (d / "engine.log").read_text()

        try:
            wait(lambda: "corp: up" in logs() or "corp: down" in logs())
        except RuntimeError as exc:
            raise RuntimeError(
                (d / "server.log").read_text()[-1700:] + logs()[-1400:]
            ) from exc
        if mode == "rejected":
            assert attempts == ["rejected"] and "corp: down" in logs()
            print(mode, attempts, flush=True)
            return
        if "corp: up" not in logs():
            raise RuntimeError(str(attempts) + logs()[-1100:])
        with (
            socket.create_connection(("127.0.0.1", listen), 5) as tcp,
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp,
        ):
            stream = tcp.makefile("rb", buffering=0)
            tcp.sendall(bytes.fromhex("050102"))
            assert stream.read(2) == bytes.fromhex("0502")
            tcp.sendall(b"\x01\x04test\x04test")
            assert stream.read(2) == b"\x01\x00"
            tcp.sendall(bytes.fromhex("05030001000000000000"))
            reply = stream.read(10)
            assert reply[:2] == b"\x05\x00", reply
            udp.bind(("127.0.0.1", 0))
            udp.settimeout(5)
            msg = b"UniRay packet framing test"
            udp.sendto(
                bytes.fromhex("00000001")
                + socket.inet_aton("10.83.0.1")
                + struct.pack(">H", 20330)
                + msg,
                ("127.0.0.1", struct.unpack(">H", reply[-2:])[0]),
            )
            assert udp.recv(4096)[10:] == msg
        assert "CRV1:" not in logs()
        print(mode, attempts, "UDP echo passed", flush=True)


def main():
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="uvpn-") as tmp:
        base = Path(tmp)
        gen_pki(base)
        with socket.socket() as reserve:
            reserve.bind(("127.0.0.1", 0))
            url = "ldap://127.0.0.1:" + str(reserve.getsockname()[1])
        db = base / "db"
        db.mkdir()
        conf = base / "slapd.conf"
        conf.write_text(f"""include {SCHEMA}
pidfile {base}/slapd.pid
argsfile {base}/slapd.args
database ldif
suffix "dc=qa"
rootdn "cn=manager,dc=qa"
rootpw fixture-admin
directory {db}
""")
        ldif = base / "data.ldif"
        ldif.write_text(
            "dn: dc=qa\nobjectClass: organization\nobjectClass: dcObject\no: QA\ndc: qa\n\ndn: cn=lab,dc=qa\nobjectClass: person\ncn: lab\nsn: lab\nuserPassword: demo-password\n"
        )
        cmd(LDAP / "sbin/slapadd", "-f", str(conf), "-l", str(ldif))
        slapd = subprocess.Popen(
            [LDAP / "libexec/slapd", "-d", "1", "-f", str(conf), "-h", url],
            stdout=subprocess.DEVNULL,
            stderr=(base / "ldap.log").open("w"),
        )

        def ldap(user, password):
            if user != "lab" or not password:
                return False
            return (
                subprocess.run(
                    [
                        LDAP / "bin/ldapwhoami",
                        "-x",
                        "-H",
                        url,
                        "-D",
                        "cn=lab,dc=qa",
                        "-w",
                        password,
                    ],
                    capture_output=True,
                    timeout=3,
                ).returncode
                == 0
            )

        try:
            wait(lambda: ldap("lab", "demo-password"))
            for mode in ["dynamic", "pending", "static", "append", "rejected"]:
                run_case(base, mode, ldap)
        finally:
            slapd.terminate()
            slapd.wait(5)


if __name__ == "__main__":
    main()
