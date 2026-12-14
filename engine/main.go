// uniray-engine runs a tunnel that UniRay's Xray core cannot - AmneziaWG -
// and serves it to that Xray, and to nothing else, as a SOCKS5 proxy on
// loopback. Xray stays in front (TUN, routing, DNS, stats); for such a server
// its proxy outbound is SOCKS to this engine.
//
// Usage: uniray-engine awg|naive|ovpn|cp --config <file> [--probe <url> [--timeout <duration>]]
//
// With --probe it serves nothing: it fetches the URL through the server,
// prints "delay <ms>" (-1 on failure) and exits - the app's delay test.
//
// awg runs WireGuard/AmneziaWG itself (amneziawg-go, userspace); naive starts
// the official NaiveProxy client as its child and passes connections on; ovpn
// starts uniray-ovpn (the OpenVPN 3 core) as its child, which hands it the
// tunnel's packets for the same userspace stack as awg; it serves at once and
// keeps the tunnel up meanwhile (see ovpnUpstream); cp does the same with
// uniray-cp, a Check Point client (see CPConfig).
//
// The config file holds secrets, so it is read once and removed. Nothing
// secret goes on the command line, which other users can read. The engine
// prints "ready <port>" once it listens (its only line on stdout; the log
// goes to stderr), then takes commands on stdin:
//
//	peer <pid>    accept connections from this process (Xray) from now on
//
// It exits when stdin closes: the app that started it is gone - unless the
// config says "detached" (Android stealth mode, where a script started it as
// root and the teardown kills it).
package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// Config is what the app writes for one run.
type Config struct {
	// SOCKS5 credentials Xray uses; random per run.
	User string `json:"user"`
	Pass string `json:"pass"`
	// Loopback port to listen on; 0 picks a free one (see "ready").
	Port int `json:"port"`
	// Processes allowed to connect from the start (more come over stdin).
	Peers []int `json:"peers"`
	// Accept the connections of this uid instead of given processes: Android,
	// where Xray runs inside the app (VPN mode) or as root (stealth mode).
	OwnerUID *int `json:"ownerUid"`
	// Android in VPN mode: an app may not read /proc/net (Android 10+), so
	// the VPN service answers who owns a connection over this unix socket
	// ("@name" for the abstract namespace). Without one, or when it does not
	// answer, the owner comes from /proc/net.
	OwnerSocket string `json:"ownerSocket"`
	// Keep running when stdin closes.
	Detached bool `json:"detached"`
	// The corporate network this run is, when the app runs several: its
	// reports read "corp[<id>]: up ..." instead of "corp: up ...".
	Corp string `json:"corp"`
	// A corporate tunnel's reconnect request: a file the app writes, which
	// the engine takes (removes) and answers with a new session, the VPN and
	// the other networks untouched. It may hold a typed one-time code, and
	// on a second line a hardware key's PIN (see parseReconnect). A
	// file, as the engine may run as root under the helper, out of the app's
	// reach for signals.
	ReconnectFile string `json:"reconnectFile"`

	AWG   *AWGConfig   `json:"awg"`
	Naive *NaiveConfig `json:"naive"`
	OVPN  *OVPNConfig  `json:"ovpn"`
	CP    *CPConfig    `json:"cp"`
}

func main() {
	if len(os.Args) < 2 {
		fatalf("usage: uniray-engine awg|naive|ovpn|cp --config <file>")
	}
	mode := os.Args[1]
	flags := flag.NewFlagSet(mode, flag.ExitOnError)
	configPath := flags.String("config", "", "config file, removed once read")
	probeURL := flags.String("probe", "", "measure the delay of one request to this URL, then exit")
	probeTimeout := flags.Duration("timeout", 8*time.Second, "how long the probe may take")
	_ = flags.Parse(os.Args[2:])
	if *configPath == "" {
		fatalf("--config is required")
	}

	config, err := readConfig(*configPath)
	if err != nil {
		fatalf("cannot read the config: %v", err)
	}
	if config.User == "" || config.Pass == "" {
		fatalf("the config has no SOCKS credentials")
	}
	if config.Corp != "" {
		corpLabel = "corp[" + config.Corp + "]"
	}

	verifier, err := newVerifier(config)
	if err != nil {
		fatalf("cannot check connecting processes: %v", err)
	}

	var upstream Upstream
	switch mode {
	case "awg":
		if config.AWG == nil {
			fatalf("the config has no awg section")
		}
		upstream, err = startAWG(config.AWG)
		if err == nil && config.Corp != "" {
			// WireGuard has no session to wait for: the tunnel is there once the
			// device is up, and the first packet makes the handshake. The app
			// takes its networks from the .conf, so only the address is told.
			report, _ := json.Marshal(map[string][]string{"addresses": config.AWG.Addresses})
			logf("Info", "%s: up %s", corpLabel, report)
		}
	case "naive":
		if config.Naive == nil {
			fatalf("the config has no naive section")
		}
		upstream, err = startNaive(config.Naive, filepath.Dir(*configPath), func(err error) {
			fatalf("naive exited: %v", err)
		})
	case "ovpn":
		if config.OVPN == nil {
			fatalf("the config has no ovpn section")
		}
		upstream, err = startOVPN(config.OVPN, filepath.Dir(*configPath))
	case "cp":
		if config.CP == nil {
			fatalf("the config has no cp section")
		}
		upstream, err = startCP(config.CP, filepath.Dir(*configPath))
	default:
		fatalf("unknown mode %q", mode)
	}
	if err != nil {
		if *probeURL != "" {
			printDelay(-1)
		}
		fatalf("cannot start the tunnel: %v", err)
	}
	defer upstream.Close()
	if config.Corp != "" && config.ReconnectFile != "" {
		if r, ok := upstream.(reconnecter); ok {
			go watchReconnect(config.ReconnectFile, r)
		}
	}
	// Asked to stop by a signal (the helper's sweep, a user's kill): end the
	// child tunnel too, which would otherwise outlive us until its stdin closes.
	go func() {
		stop := make(chan os.Signal, 1)
		signal.Notify(stop, syscall.SIGTERM, syscall.SIGINT, syscall.SIGHUP)
		<-stop
		upstream.Close()
		os.Exit(0)
	}()

	if *probeURL != "" {
		printDelay(probe(upstream, *probeURL, *probeTimeout))
		upstream.Close()
		return
	}

	listener, err := net.Listen("tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(config.Port)))
	if err != nil {
		fatalf("cannot listen: %v", err)
	}
	server := &Server{User: config.User, Pass: config.Pass, Upstream: upstream, Verifier: verifier}
	fmt.Printf("ready %d\n", listener.Addr().(*net.TCPAddr).Port)

	go func() {
		readCommands(verifier)
		if config.Detached {
			return
		}
		// The app is gone; take the tunnel down with it.
		upstream.Close()
		os.Exit(0)
	}()
	if err := server.Serve(listener); err != nil {
		fatalf("serving: %v", err)
	}
}

func readConfig(path string) (*Config, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	// Secrets do not linger on disk past the start.
	_ = os.Remove(path)
	var config Config
	if err := json.Unmarshal(data, &config); err != nil {
		return nil, err
	}
	return &config, nil
}

func readCommands(verifier Verifier) {
	scanner := bufio.NewScanner(os.Stdin)
	for scanner.Scan() {
		fields := strings.Fields(scanner.Text())
		if len(fields) == 2 && fields[0] == "peer" {
			if pid, err := strconv.Atoi(fields[1]); err == nil && pid > 0 {
				verifier.AddPeer(pid)
			}
		}
	}
}

// Logs in the shape of Xray's own lines, so the app files them by level.
// How the corporate tunnel's reports begin, see Config.Corp.
var corpLabel = "corp"

// Where logf writes; tests read it.
var logOutput io.Writer = os.Stderr

func logf(level, format string, args ...any) {
	fmt.Fprintf(logOutput, "[%s] engine: %s\n", level, fmt.Sprintf(format, args...))
}

func fatalf(format string, args ...any) {
	logf("Error", format, args...)
	os.Exit(1)
}

// reconnecter is a corporate tunnel that can start a new session on request.
type reconnecter interface {
	Reconnect(code string)
}

// watchReconnect polls for the app's request at `path` (see
// Config.ReconnectFile). Only a small regular file counts: the engine may
// be root, the file the user's.
func watchReconnect(path string, r reconnecter) {
	_ = os.Remove(path) // a request of an earlier run is not this one's
	for range time.Tick(500 * time.Millisecond) {
		info, err := os.Lstat(path)
		if err != nil {
			continue
		}
		var data []byte
		if info.Mode().IsRegular() && info.Size() <= 256 {
			data, _ = os.ReadFile(path)
		}
		_ = os.Remove(path)
		code, pin, ok := parseReconnect(data)
		if !info.Mode().IsRegular() || !ok {
			continue
		}
		logf("Warning", "%s: reconnecting on request", corpLabel)
		if setter, isSetter := r.(pinSetter); isSetter && pin != "" {
			setter.SetPIN(pin)
		}
		r.Reconnect(code)
	}
}

// pinSetter is a corporate tunnel with its key on a hardware key.
type pinSetter interface {
	SetPIN(pin string)
}

// parseReconnect reads a reconnect request: the typed one-time code (may be
// empty) on its first line, the hardware key's PIN on a second line if one
// was asked for. Anything more is not a request.
func parseReconnect(data []byte) (code, pin string, ok bool) {
	lines := strings.Split(strings.TrimRight(string(data), "\r\n"), "\n")
	if len(lines) > 2 {
		return "", "", false
	}
	code = strings.TrimSpace(lines[0])
	if len(lines) == 2 {
		pin = strings.TrimRight(lines[1], "\r")
	}
	return code, pin, true
}
