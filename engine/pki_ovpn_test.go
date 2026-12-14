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
			dir := t.TempDir()
			rootKey, interKey := ecKey(t), ecKey(t)
			root := testCert(t, "test-root-ca", rootKey, nil, nil, true)
			inter := testCert(t, "test-admin-ca", interKey, root, rootKey, true)
			serverKey := ecKey(t)
			serverCert := serverCertificate(t, serverKey, inter, interKey)
			userKey := c.key(t)
			user := testCert(t, "kirill", userKey, inter, interKey, false)

			pemOf := func(cert *x509.Certificate) string {
				return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: cert.Raw}))
			}
			keyDER, _ := x509.MarshalPKCS8PrivateKey(serverKey)
			write := func(name, content string) string {
				path := filepath.Join(dir, name)
				if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
					t.Fatal(err)
				}
				return path
			}
			ca := write("ca.pem", pemOf(root)+pemOf(inter))
			certFile := write("server.pem", pemOf(serverCert))
			keyFile := write("server.key", string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER})))
			port := freeUDPPort(t)

			var serverLog bytes.Buffer
			cmd := exec.Command(server, "--dev", "tun", "--disable-dco", "--server", "10.99.0.0", "255.255.255.0",
				"--topology", "subnet", "--proto", "udp", "--port", fmt.Sprint(port), "--local", "127.0.0.1",
				"--ca", ca, "--cert", certFile, "--key", keyFile, "--dh", "none", "--verb", "4",
				"--push", "route 10.98.0.0 255.255.255.0", "--keepalive", "10", "60")
			cmd.Stdout, cmd.Stderr = &serverLog, &serverLog
			if err := cmd.Start(); err != nil {
				t.Fatal(err)
			}
			defer func() {
				cmd.Process.Kill()
				cmd.Wait()
				if t.Failed() {
					t.Logf("server log:\n%s", serverLog.String())
				}
			}()

			profile := fmt.Sprintf("client\ndev tun\nproto udp\nremote 127.0.0.1 %d\nnobind\nremote-cert-tls server\n"+
				"pkcs11-providers /usr/lib/opensc-pkcs11.so\npkcs11-id 'piv_II/PKCS\\x2315\\x20emulated/0/x/01'\n<ca>\n%s</ca>\n", port, pemOf(root))
			id := &keyIdentity{cert: user, where: "software", touch: true}
			store := &softStore{fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: userKey}, pin: "123456", tries: 3}}
			withFakeStore(t, store)
			upstream, err := startOVPN(&OVPNConfig{Binary: binary, Profile: profile, HardwareKey: true, PIN: "123456"}, dir)
			if err != nil {
				t.Fatal(err)
			}
			defer upstream.Close()
			ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
			defer cancel()
			if _, err := upstream.(*ovpnUpstream).net(ctx); err != nil {
				t.Fatalf("the tunnel is not up: %v", err)
			}
			upstream.(*ovpnUpstream).mu.Lock()
			settings := upstream.(*ovpnUpstream).stack.settings
			upstream.(*ovpnUpstream).mu.Unlock()
			if len(settings.Addresses) == 0 || !strings.HasPrefix(settings.Addresses[0].String(), "10.99.0.") {
				t.Fatalf("settings %+v", settings)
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
