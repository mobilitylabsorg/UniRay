//go:build linux && !android

package main

import (
	"bytes"
	"crypto/ecdsa"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
)

// lockedBuffer collects the engine's log for a test.
type lockedBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *lockedBuffer) Write(data []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(data)
}

func (b *lockedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func captureLog(t *testing.T) *lockedBuffer {
	t.Helper()
	saved := logOutput
	buffer := &lockedBuffer{}
	logOutput = buffer
	t.Cleanup(func() { logOutput = saved })
	return buffer
}

// A key on the pcscd model: its certificate in 9a, PIN 123456.
func fakeKeyOverPCSC(t *testing.T) (*fakePCSCD, *ecdsa.PrivateKey) {
	t.Helper()
	server, path := startFakePCSCD(t, 6, true)
	key := ecKey(t)
	server.card.certs[0x9A], server.card.keys[0x9A] = testCert(t, "kirill", key, nil, nil, false).Raw, key
	saved := newKeyStore
	newKeyStore = func() (keyStore, error) { return &pivStore{socket: path}, nil }
	t.Cleanup(func() { newKeyStore = saved })
	return server, key
}

// The app restarts the whole run (for the networks a server pushed, for
// another server): a new engine and a new uniray-ovpn, which get the PIN
// the app kept, from the run's config. The key checks it each time and the
// attempts are not touched; nobody asks for it.
func TestOVPNRestartedRunTakesTheKeptPIN(t *testing.T) {
	server, _ := fakeKeyOverPCSC(t)
	dir := t.TempDir()
	sidecar := filepath.Join(dir, "test-ovpn")
	script := `#!/bin/sh
read -r user
read -r password
read -r cookie
echo pki-cert
read -r cert
echo "pki-sign ECDSA SHA256 - aGVsbG8="
read -r sig
case "$sig" in pki-sig*) echo "error signed" ;; *) echo "error refused: $sig" ;; esac
`
	if err := os.WriteFile(sidecar, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	log := captureLog(t)
	for run := range 3 {
		upstream, err := startOVPN(&OVPNConfig{Binary: sidecar, Profile: pkcs11Profile, HardwareKey: true, PIN: "123456"}, dir)
		if err != nil {
			t.Fatal(err)
		}
		if message := dialError(t, upstream, "signed"); !strings.HasSuffix(message, "signed") {
			t.Fatalf("run %d: %s", run, message)
		}
		upstream.Close()
	}
	server.mu.Lock()
	tries, connected := server.card.tries, server.connected
	server.mu.Unlock()
	if connected < 3*3 {
		t.Fatalf("the key was reached %d times for 3 runs", connected)
	}
	if tries != 3 {
		t.Fatalf("PIN attempts left %d", tries)
	}
	if strings.Contains(log.String(), "pin forgotten") {
		t.Fatalf("the PIN was forgotten:\n%s", log)
	}
}

// The key taken out: its PIN goes with it (the engine says so, for the app
// to forget it too); with the key back the session needs it typed again.
func TestHardwareKeyForgetsThePINOfAKeyTakenOut(t *testing.T) {
	server, _ := fakeKeyOverPCSC(t)
	log := captureLog(t)
	hk, err := newHardwareKey(pkcs11Profile, "123456")
	if err != nil {
		t.Fatal(err)
	}
	if reply := hk.answer("pki-cert", ""); !strings.HasPrefix(reply, "pki-cert ") {
		t.Fatalf("plugged in: %s", reply)
	}
	server.mu.Lock()
	server.removed = true
	server.mu.Unlock()
	if reply := hk.answer("pki-cert", ""); !strings.Contains(reply, "not found; plug it in") {
		t.Fatalf("taken out: %s", reply)
	}
	if !strings.Contains(log.String(), "engine: corp: pin forgotten") {
		t.Fatalf("no \"pin forgotten\":\n%s", log)
	}
	server.mu.Lock()
	server.removed = false
	server.mu.Unlock()
	if reply := hk.answer("pki-cert", ""); !strings.Contains(reply, "no PIN") {
		t.Fatalf("back in, the old PIN used: %s", reply)
	}
	hk.setPIN("123456")
	if reply := hk.answer("pki-cert", ""); !strings.HasPrefix(reply, "pki-cert ") {
		t.Fatalf("the PIN typed again: %s", reply)
	}
}

// Another key in its place (another certificate): the PIN is not tried on
// it.
func TestHardwareKeyDoesNotTryThePINOnAnotherKey(t *testing.T) {
	server, _ := fakeKeyOverPCSC(t)
	captureLog(t)
	hk, _ := newHardwareKey(pkcs11Profile, "123456")
	if reply := hk.answer("pki-cert", ""); !strings.HasPrefix(reply, "pki-cert ") {
		t.Fatalf("first key: %s", reply)
	}
	other := ecKey(t)
	server.mu.Lock()
	server.card.certs[0x9A], server.card.keys[0x9A] = testCert(t, "someone", other, nil, nil, false).Raw, other
	server.card.pin = "654321"
	server.mu.Unlock()
	reply := hk.answer("pki-cert", "")
	if !strings.Contains(reply, "another certificate") {
		t.Fatalf("another key: %s", reply)
	}
	server.mu.Lock()
	defer server.mu.Unlock()
	if server.card.tries != 3 {
		t.Fatalf("the old PIN was tried on the other key: %d attempts left", server.card.tries)
	}
	var gone *keyGone
	if !errors.As(errKeyGone("x"), &gone) {
		t.Fatal("keyGone")
	}
}

// A login without a client certificate leaves the profile's extra-certs
// out; one with a certificate or a hardware key keeps them.
func TestExtraCertsOnlyWithACertificate(t *testing.T) {
	profile := "client\nremote a 1\n<ca>\nCA\n</ca>\nextra-certs [inline]\n<extra-certs>\nX\n</extra-certs>\nverb 3\n"
	if got := withoutExtraCerts(profile); got != "client\nremote a 1\n<ca>\nCA\n</ca>\nverb 3\n" {
		t.Fatalf("stripped: %q", got)
	}
	if profileHasCert(profile) {
		t.Error("no certificate in it")
	}
	for _, with := range []string{"cert client.crt\n", "<cert>\nC\n</cert>\n", "pkcs12 a.p12\n", "<pkcs12>\nP\n</pkcs12>\n"} {
		if !profileHasCert(profile + with) {
			t.Errorf("%q", with)
		}
	}
}
