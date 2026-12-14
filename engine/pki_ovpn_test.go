//go:build linux

package main

import (
	"bytes"
	"context"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"fmt"
	"math/big"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

// The real OpenVPN 3 core (uniray-ovpn) logs in to a real OpenVPN 2 server
// with its key in a software stand-in for the hardware key: the External
// PKI path end to end, the certificate as the core takes it and the
// signatures TLS 1.3 asks for (ECDSA in DER, RSA-PSS), without a YubiKey.
//
// It needs the server to have a TUN device, so it runs in a user and
// network namespace of its own, which needs no root:
//
//	go test -c -o /tmp/engine.test . &&
//	  UNIRAY_OVPN_BIN=/path/to/uniray-ovpn unshare -rn sh -c \
//	  'ip link set lo up && /tmp/engine.test -test.run OVPNExternalPKI -test.v'
func TestOVPNExternalPKIWithTheRealCore(t *testing.T) {
	binary := os.Getenv("UNIRAY_OVPN_BIN")
	if binary == "" {
		t.Skip("UNIRAY_OVPN_BIN is not set")
	}
	server, err := exec.LookPath("openvpn")
	if err != nil {
		t.Skip("no openvpn here")
	}
	for _, c := range []struct {
		name string
		key  func(t *testing.T) crypto.Signer
	}{
		{"ECDSA P-256", func(t *testing.T) crypto.Signer { return ecKey(t) }},
		{"RSA 2048", func(t *testing.T) crypto.Signer {
			key, err := rsa.GenerateKey(rand.Reader, 2048)
			if err != nil {
				t.Fatal(err)
			}
			return key
		}},
	} {
		t.Run(c.name, func(t *testing.T) {
			pki := newTestPKI(t, c.key(t))
			id := &keyIdentity{cert: pki.user, where: "software", touch: true}
			store := &softStore{fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: pki.userKey}, pin: "123456", tries: 3}}
			// The server holds the intermediate itself.
			log, err := pki.login(t, binary, server, store, pemOf(pki.root, pki.inter), pemOf(pki.serverCA, pki.root), "")
			if err != nil {
				t.Fatalf("%v\nserver log:\n%s", err, log)
			}
			store.mu.Lock()
			defer store.mu.Unlock()
			if len(store.signed) == 0 {
				t.Fatal("no signature was asked for")
			}
			for _, req := range store.signed {
				t.Logf("signed %s with %s (salt %d), %d-byte digest", req.algorithm, hashName(req.hash), req.saltLength, len(req.digest))
			}
		})
	}
}

// The server trusts the root only: the core must send the intermediate
// CA in the TLS Certificate message after the key's certificate, from the
// profile's <extra-certs>, from its <ca> (OpenSSL's own chain) or found by
// the key (pki-cert's chain); with none of them the server refuses.
func TestOVPNExternalPKIChainWithTheRealCore(t *testing.T) {
	binary := os.Getenv("UNIRAY_OVPN_BIN")
	if binary == "" {
		t.Skip("UNIRAY_OVPN_BIN is not set")
	}
	server, err := exec.LookPath("openvpn")
	if err != nil {
		t.Skip("no openvpn here")
	}
	pki := newTestPKI(t, ecKey(t))
	for _, c := range []struct {
		name, ca, extra string
		onKey           []*x509.Certificate
		ok              bool
	}{
		{"the profile's extra-certs", pemOf(pki.serverCA, pki.root), pemOf(pki.inter), nil, true},
		{"the profile's ca", pemOf(pki.serverCA, pki.root, pki.inter), "", nil, true},
		{"on the key", pemOf(pki.serverCA, pki.root), "", []*x509.Certificate{pki.inter}, true},
		{"the profile's extra-certs before the key's", pemOf(pki.serverCA, pki.root), pemOf(pki.inter), []*x509.Certificate{pki.root}, true},
		{"nowhere", pemOf(pki.serverCA, pki.root), "", nil, false},
	} {
		t.Run(c.name, func(t *testing.T) {
			id := &keyIdentity{cert: pki.user, where: "software", touch: true}
			store := &chainStore{fakeStore: &fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: pki.userKey}, pin: "123456", tries: 3}, cas: c.onKey}
			log, err := pki.login(t, binary, server, store, pemOf(pki.root), c.ca, c.extra)
			if !c.ok {
				if err == nil {
					t.Fatal("the server took the certificate without its chain")
				}
				if !strings.Contains(log, "VERIFY ERROR: depth=0") {
					t.Fatalf("not refused for the chain: %v\nserver log:\n%s", err, log)
				}
				return
			}
			if err != nil {
				t.Fatalf("%v\nserver log:\n%s", err, log)
			}
			// The server checked the intermediate the client sent.
			if !strings.Contains(log, "VERIFY OK: depth=1, CN=test-admin-ca") {
				t.Fatalf("the server saw no chain:\n%s", log)
			}
		})
	}
}

// A login without a client certificate (a hardware key profile with the
// switch off) to a server that wants one: the server drops it without a
// word the core reports, and uniray-ovpn says why it may be instead of the
// session waiting or retrying in silence.
func TestOVPNNoClientCertWithTheRealCore(t *testing.T) {
	binary := os.Getenv("UNIRAY_OVPN_BIN")
	if binary == "" {
		t.Skip("UNIRAY_OVPN_BIN is not set")
	}
	server, err := exec.LookPath("openvpn")
	if err != nil {
		t.Skip("no openvpn here")
	}
	pki := newTestPKI(t, ecKey(t))
	dir := t.TempDir()
	keyDER, _ := x509.MarshalPKCS8PrivateKey(pki.serverKey)
	write := func(name, content string) string {
		path := filepath.Join(dir, name)
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		return path
	}
	port := freeUDPPort(t)
	cmd := exec.Command(server, "--dev", "tun", "--disable-dco", "--server", "10.99.0.0", "255.255.255.0",
		"--topology", "subnet", "--proto", "udp", "--port", fmt.Sprint(port), "--local", "127.0.0.1",
		"--ca", write("ca.pem", pemOf(pki.root)), "--cert", write("server.pem", pemOf(pki.serverCert)),
		"--key", write("server.key", string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER}))), "--dh", "none", "--verb", "3")
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		cmd.Process.Kill()
		cmd.Wait()
	}()
	log := captureLog(t)
	profile := fmt.Sprintf("client\ndev tun\nproto udp\nremote 127.0.0.1 %d\nnobind\nremote-cert-tls server\n<ca>\n%s</ca>\n<extra-certs>\n%s</extra-certs>\n",
		port, pemOf(pki.serverCA, pki.root), pemOf(pki.inter))
	upstream, err := startOVPN(&OVPNConfig{Binary: binary, Profile: profile, Username: "u", Password: "p"}, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer upstream.Close()
	deadline := time.Now().Add(40 * time.Second)
	for !strings.Contains(log.String(), "may want a client certificate") {
		if time.Now().After(deadline) {
			t.Fatalf("no hint in 40 s:\n%s", log)
		}
		time.Sleep(200 * time.Millisecond)
	}
	if !strings.Contains(log.String(), "down the server went silent after its certificate") {
		t.Fatalf("not the reason of the session's end:\n%s", log)
	}
}

// testPKI: a root, the intermediate that issued the user's certificate,
// and the server's own CA.
type testPKI struct {
	root, inter, user, serverCA, serverCert *x509.Certificate
	userKey, serverKey                      crypto.Signer
}

func newTestPKI(t *testing.T, userKey crypto.Signer) *testPKI {
	rootKey, interKey, serverCAKey := ecKey(t), ecKey(t), ecKey(t)
	p := &testPKI{userKey: userKey, serverKey: ecKey(t)}
	p.root = testCert(t, "test-root-ca", rootKey, nil, nil, true)
	p.inter = testCert(t, "test-admin-ca", interKey, p.root, rootKey, true)
	p.user = testCert(t, "kirill", userKey, p.inter, interKey, false)
	p.serverCA = testCert(t, "test-server-ca", serverCAKey, nil, nil, true)
	p.serverCert = serverCertificate(t, p.serverKey, p.serverCA, serverCAKey)
	return p
}

// login brings up an OpenVPN 2 server that trusts `serverCAs` for clients,
// and logs the engine in to it with the key in `store`, the profile with
// `ca` and `extra` (extra-certs, if any). It returns the server's log.
func (p *testPKI) login(t *testing.T, binary, server string, store keyStore, serverCAs, ca, extra string) (string, error) {
	t.Helper()
	dir := t.TempDir()
	keyDER, _ := x509.MarshalPKCS8PrivateKey(p.serverKey)
	write := func(name, content string) string {
		path := filepath.Join(dir, name)
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		return path
	}
	caFile := write("ca.pem", serverCAs)
	certFile := write("server.pem", pemOf(p.serverCert))
	keyFile := write("server.key", string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER})))
	port := freeUDPPort(t)

	var serverLog syncBuffer
	cmd := exec.Command(server, "--dev", "tun", "--disable-dco", "--server", "10.99.0.0", "255.255.255.0",
		"--topology", "subnet", "--proto", "udp", "--port", fmt.Sprint(port), "--local", "127.0.0.1",
		"--ca", caFile, "--cert", certFile, "--key", keyFile, "--dh", "none", "--verb", "4",
		"--push", "route 10.98.0.0 255.255.255.0", "--keepalive", "10", "60")
	cmd.Stdout, cmd.Stderr = &serverLog, &serverLog
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		cmd.Process.Kill()
		cmd.Wait()
	}()

	profile := fmt.Sprintf("client\ndev tun\nproto udp\nremote 127.0.0.1 %d\nnobind\nremote-cert-tls server\n"+
		"pkcs11-providers /usr/lib/opensc-pkcs11.so\npkcs11-id 'piv_II/PKCS\\x2315\\x20emulated/0/x/01'\n<ca>\n%s</ca>\n", port, ca)
	if extra != "" {
		profile += "<extra-certs>\n" + extra + "</extra-certs>\n"
	}
	withFakeStore(t, store)
	upstream, err := startOVPN(&OVPNConfig{Binary: binary, Profile: profile, HardwareKey: true, PIN: "123456"}, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer upstream.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	if _, err := upstream.(*ovpnUpstream).net(ctx); err != nil {
		return serverLog.String(), fmt.Errorf("the tunnel is not up: %w", err)
	}
	upstream.(*ovpnUpstream).mu.Lock()
	settings := upstream.(*ovpnUpstream).stack.settings
	upstream.(*ovpnUpstream).mu.Unlock()
	if len(settings.Addresses) == 0 || !strings.HasPrefix(settings.Addresses[0].String(), "10.99.0.") {
		return serverLog.String(), fmt.Errorf("settings %+v", settings)
	}
	return serverLog.String(), nil
}

// syncBuffer is a bytes.Buffer the server's output goes to while the test
// reads it.
type syncBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *syncBuffer) Write(data []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(data)
}

func (b *syncBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

// softStore signs RSA-PSS too, which TLS 1.3 asks of an RSA key.
type softStore struct{ fakeStore }

func (s *softStore) sign(id *keyIdentity, req *signRequest, pin string) ([]byte, error) {
	if req.kind != sigPSS {
		return s.fakeStore.sign(id, req, pin)
	}
	if err := s.verifyPIN(id, pin); err != nil {
		return nil, err
	}
	s.mu.Lock()
	s.signed = append(s.signed, req)
	key := s.keys[id].(*rsa.PrivateKey)
	s.mu.Unlock()
	// As a card does: the block padded here, then the raw RSA operation.
	block, err := pssEncode(req.hash, req.digest, req.saltLength, key.Size())
	if err != nil {
		return nil, err
	}
	m := new(big.Int).SetBytes(block)
	return m.Exp(m, key.D, key.N).FillBytes(make([]byte, key.Size())), nil
}

func serverCertificate(t *testing.T, key crypto.Signer, parent *x509.Certificate, parentKey crypto.Signer) *x509.Certificate {
	t.Helper()
	template := &x509.Certificate{
		SerialNumber: big.NewInt(time.Now().UnixNano()),
		Subject:      pkix.Name{CommonName: "server"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, template, parent, key.Public(), parentKey)
	if err != nil {
		t.Fatal(err)
	}
	cert, _ := x509.ParseCertificate(der)
	return cert
}

func freeUDPPort(t *testing.T) int {
	t.Helper()
	conn, err := net.ListenPacket("udp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	return conn.LocalAddr().(*net.UDPAddr).Port
}
