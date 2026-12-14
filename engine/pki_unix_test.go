//go:build !windows

package main

import (
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/sha256"
	"encoding/base64"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// dialError waits for the upstream's session to end with an error that
// contains `want`.
func dialError(t *testing.T, upstream Upstream, want string) string {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	for {
		_, err := upstream.DialTCP(ctx, "127.0.0.1", 80)
		if err != nil && strings.Contains(err.Error(), want) {
			return err.Error()
		}
		if ctx.Err() != nil {
			t.Fatalf("want %q, got %v", want, err)
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// The External PKI requests travel the same pipes as the rest: uniray-ovpn
// asks for the certificate and a signature on stdout and reads the answers
// on stdin. The profile it gets has no pkcs11-* lines, and it is told to
// use External PKI.
func TestOVPNHardwareKeyOverThePipes(t *testing.T) {
	dir := t.TempDir()
	sidecar := filepath.Join(dir, "test-ovpn")
	script := `#!/bin/sh
read -r user
read -r password
read -r cookie
case "$*" in *"--external-pki uniray"*) ;; *) echo "error no --external-pki: $*"; exit 1 ;; esac
if grep -q '^pkcs11' "$2"; then echo "error pkcs11 lines left"; exit 1; fi
echo pki-cert
read -r cert
echo "pki-sign ECDSA SHA256 - aGVsbG8="
read -r sig
echo "error got $cert $sig"
`
	if err := os.WriteFile(sidecar, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	key := ecKey(t)
	id := &keyIdentity{cert: testCert(t, "kirill", key, nil, nil, false), where: "test"}
	withFakeStore(t, &fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: key}, pin: "123456", tries: 3})
	upstream, err := startOVPN(&OVPNConfig{Binary: sidecar, Profile: pkcs11Profile, HardwareKey: true, PIN: "123456"}, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer upstream.Close()
	message := dialError(t, upstream, "got ")
	fields := strings.Fields(message[strings.Index(message, "got "):])
	if len(fields) != 5 || fields[1] != "pki-cert" || fields[3] != "pki-sig" {
		t.Fatalf("answers: %s", message)
	}
	if fields[2] != base64.StdEncoding.EncodeToString(id.cert.Raw) {
		t.Fatal("another certificate")
	}
	signature, _ := base64.StdEncoding.DecodeString(fields[4])
	digest := sha256.Sum256([]byte("hello"))
	if !ecdsa.VerifyASN1(&key.PublicKey, digest[:], signature) {
		t.Fatal("the signature does not verify")
	}
}

// A wrong PIN ends the session with the key's own words, not the core's
// EPKI_ERROR, and is not tried again by itself: Reconnect with a new PIN
// is.
func TestOVPNHardwareKeyWrongPIN(t *testing.T) {
	dir := t.TempDir()
	sidecar := filepath.Join(dir, "test-ovpn")
	script := `#!/bin/sh
read -r user
read -r password
read -r cookie
echo pki-cert
read -r reply
case "$reply" in
  pki-error*) echo "error EPKI_ERROR: ${reply#pki-error }" ;;
  *) echo "error accepted" ;;
esac
`
	if err := os.WriteFile(sidecar, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	key := ecKey(t)
	id := &keyIdentity{cert: testCert(t, "kirill", key, nil, nil, false), where: "test"}
	store := &fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: key}, pin: "123456", tries: 3}
	withFakeStore(t, store)
	upstream, err := startOVPN(&OVPNConfig{Binary: sidecar, Profile: "client\nremote a 1\n", HardwareKey: true, PIN: "111111"}, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer upstream.Close()
	message := dialError(t, upstream, "PIN")
	if message != "OpenVPN: hardware key: wrong PIN (2 attempts left)" {
		t.Fatalf("message: %s", message)
	}
	time.Sleep(300 * time.Millisecond)
	if store.tries != 2 {
		t.Fatalf("the wrong PIN was tried again: %d attempts left", store.tries)
	}
	upstream.(pinSetter).SetPIN("123456")
	upstream.(reconnecter).Reconnect("")
	dialError(t, upstream, "accepted")
}
