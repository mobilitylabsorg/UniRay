package main

import (
	"bytes"
	"crypto"
	"crypto/ecdsa"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/sha512"
	"crypto/x509"
	"encoding/asn1"
	"encoding/base64"
	"encoding/pem"
	"errors"
	"math/big"
	"strings"
	"sync"
	"testing"
)

// fakeStore is a hardware key in memory: identities with their keys, a PIN
// with a retry counter, as a keyStore.
type fakeStore struct {
	mu      sync.Mutex
	ids     []*keyIdentity
	keys    map[*keyIdentity]crypto.Signer
	pin     string
	tries   int
	signed  []*signRequest
	slots   []byte
	listErr error
}

func (s *fakeStore) identities(slot byte) ([]*keyIdentity, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.slots = append(s.slots, slot)
	return s.ids, s.listErr
}

func (s *fakeStore) verifyPIN(_ *keyIdentity, pin string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if pin != s.pin {
		s.tries--
		return &pinError{left: s.tries, blocked: s.tries == 0}
	}
	s.tries = 3
	return nil
}

func (s *fakeStore) sign(id *keyIdentity, req *signRequest, pin string) ([]byte, error) {
	if err := s.verifyPIN(id, pin); err != nil {
		return nil, err
	}
	s.mu.Lock()
	s.signed = append(s.signed, req)
	key := s.keys[id]
	s.mu.Unlock()
	switch req.kind {
	case sigECDSA:
		return ecdsa.SignASN1(rand.Reader, key.(*ecdsa.PrivateKey), req.digest)
	case sigPKCS1:
		return rsa.SignPKCS1v15(nil, key.(*rsa.PrivateKey), req.hash, req.digest)
	}
	return nil, errors.New("fake: unsupported")
}

// withFakeStore makes newKeyStore return `store` for the test.
func withFakeStore(t *testing.T, store keyStore) {
	t.Helper()
	saved := newKeyStore
	newKeyStore = func() (keyStore, error) { return store, nil }
	t.Cleanup(func() { newKeyStore = saved })
}

func TestParseSignRequest(t *testing.T) {
	message := []byte("transcript")
	sum256 := sha256.Sum256(message)
	sum384 := sha512.Sum384(message)
	for _, c := range []struct {
		algorithm, hashalg, saltlen string
		kind                        sigKind
		hash                        crypto.Hash
		digest                      []byte
		salt                        int
	}{
		{"ECDSA", "SHA256", "", sigECDSA, crypto.SHA256, sum256[:], 0},
		{"ECDSA", "SHA2-384", "", sigECDSA, crypto.SHA384, sum384[:], 0},
		// Without a hashalg the core has hashed already.
		{"ECDSA", "", "", sigECDSA, 0, message, 0},
		{"RSA_PKCS1_PADDING", "sha-256", "", sigPKCS1, crypto.SHA256, sum256[:], 0},
		{"RSA_PKCS1_PSS_PADDING", "SHA256", "digest", sigPSS, crypto.SHA256, sum256[:], 32},
		{"RSA_PKCS1_PSS_PADDING", "SHA256", "20", sigPSS, crypto.SHA256, sum256[:], 20},
		{"RSA_PKCS1_PSS_PADDING", "SHA256", "max", sigPSS, crypto.SHA256, sum256[:], rsa.PSSSaltLengthAuto},
	} {
		req, err := parseSignRequest(c.algorithm, c.hashalg, c.saltlen, message)
		if err != nil {
			t.Fatalf("%v: %v", c, err)
		}
		if req.kind != c.kind || req.hash != c.hash || !bytes.Equal(req.digest, c.digest) || req.saltLength != c.salt {
			t.Errorf("%s %s %s: %+v", c.algorithm, c.hashalg, c.saltlen, req)
		}
	}
	for _, bad := range [][3]string{{"ED448", "", ""}, {"ECDSA", "MD5", ""}, {"RSA_PKCS1_PSS_PADDING", "", ""}, {"RSA_PKCS1_PSS_PADDING", "SHA256", "x"}} {
		if _, err := parseSignRequest(bad[0], bad[1], bad[2], message); err == nil {
			t.Errorf("%v was taken", bad)
		}
	}
}

// CNG's r||s becomes the DER TLS carries, the same as crypto/ecdsa's, also
// when r or s has a leading zero or the top bit set.
func TestECDSADER(t *testing.T) {
	key := ecKey(t)
	for range 50 {
		digest := make([]byte, 32)
		rand.Read(digest)
		want, _ := ecdsa.SignASN1(rand.Reader, key, digest)
		var parsed struct{ R, S *big.Int }
		if _, err := asn1.Unmarshal(want, &parsed); err != nil {
			t.Fatal(err)
		}
		raw := append(parsed.R.FillBytes(make([]byte, 32)), parsed.S.FillBytes(make([]byte, 32))...)
		got, err := ecdsaDER(raw)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(got, want) {
			t.Fatalf("DER % X, want % X", got, want)
		}
		if !ecdsa.VerifyASN1(&key.PublicKey, digest, got) {
			t.Fatal("does not verify")
		}
	}
	if _, err := ecdsaDER([]byte{1, 2, 3}); err == nil {
		t.Fatal("an odd signature was taken")
	}
}

// The padding made here for a card that signs raw: PKCS #1 v1.5 equals
// crypto/rsa's; PSS verifies.
func TestRSAPadding(t *testing.T) {
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	raw := func(block []byte) []byte {
		m := new(big.Int).SetBytes(block)
		return m.Exp(m, key.D, key.N).FillBytes(make([]byte, key.Size()))
	}
	digest := sha256.Sum256([]byte("transcript"))
	info, _ := digestInfo(crypto.SHA256, digest[:])
	block, err := pkcs1Pad(info, key.Size())
	if err != nil {
		t.Fatal(err)
	}
	if want, _ := rsa.SignPKCS1v15(nil, key, crypto.SHA256, digest[:]); !bytes.Equal(raw(block), want) {
		t.Fatal("PKCS #1 v1.5 padding differs from crypto/rsa's")
	}
	for _, salt := range []int{32, 0, rsa.PSSSaltLengthAuto} {
		block, err := pssEncode(crypto.SHA256, digest[:], salt, key.Size())
		if err != nil {
			t.Fatal(err)
		}
		if err := rsa.VerifyPSS(&key.PublicKey, crypto.SHA256, digest[:], raw(block), &rsa.PSSOptions{SaltLength: rsa.PSSSaltLengthAuto}); err != nil {
			t.Fatalf("salt %d: %v", salt, err)
		}
	}
}

const pkcs11Profile = "client\nremote vpn.example.com 1194\n" +
	"pkcs11-providers /usr/lib/opensc-pkcs11.so\n" +
	"pkcs11-id 'piv_II/PKCS\\x2315\\x20emulated/2a3a1b4e9cf5e1f3/Kirill\\x20(PIV_II)/01'\n" +
	"# pkcs11-id commented\n" +
	"<ca>\nCA\n</ca>\n"

func TestProfilePKCS11(t *testing.T) {
	if !profileUsesPKCS11(pkcs11Profile) || profileUsesPKCS11("client\nremote a 1\n# pkcs11-id x\n") {
		t.Fatal("pkcs11 directives misread")
	}
	if got := profilePKCS11ID(pkcs11Profile); got != `piv_II/PKCS\x2315\x20emulated/2a3a1b4e9cf5e1f3/Kirill\x20(PIV_II)/01` {
		t.Fatalf("pkcs11-id %q", got)
	}
	stripped := withoutPKCS11(pkcs11Profile)
	if strings.Contains(stripped, "pkcs11-providers") || strings.Contains(stripped, "pkcs11-id '") {
		t.Fatalf("still there:\n%s", stripped)
	}
	if !strings.Contains(stripped, "remote vpn.example.com 1194\n") || !strings.Contains(stripped, "<ca>\nCA\n</ca>\n") || !strings.Contains(stripped, "# pkcs11-id commented") {
		t.Fatalf("too much removed:\n%s", stripped)
	}
}

// Several certificates on the key: the one the profile's CA issued, also
// through an intermediate the profile carries or names.
func TestChooseIdentity(t *testing.T) {
	rootKey, interKey := ecKey(t), ecKey(t)
	root := testCert(t, "zb-root-ca", rootKey, nil, nil, true)
	inter := testCert(t, "zb-admin-dev-ca", interKey, root, rootKey, true)
	other := &keyIdentity{cert: testCert(t, "other", ecKey(t), nil, nil, false), where: "9c"}
	user := &keyIdentity{cert: testCert(t, "kirill", ecKey(t), inter, interKey, false), where: "9a"}
	ids := []*keyIdentity{other, user}

	if got, _ := chooseIdentity(ids, []*x509.Certificate{root, inter}); got != user {
		t.Errorf("root and intermediate in the profile: chose %s", got.where)
	}
	if got, _ := chooseIdentity(ids, []*x509.Certificate{inter}); got != user {
		t.Errorf("the intermediate in the profile: chose %s", got.where)
	}
	if got, why := chooseIdentity(ids, nil); got != other || !strings.Contains(why, "first") {
		t.Errorf("no CA: chose %s (%s)", got.where, why)
	}
	if got, _ := chooseIdentity([]*keyIdentity{user}, nil); got != user {
		t.Error("the only one not chosen")
	}

	profile := "client\n<ca>\n" + string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: root.Raw})) +
		string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: inter.Raw})) + "</ca>\n"
	if cas := profileCAs(profile); len(cas) != 2 || cas[1].Subject.CommonName != "zb-admin-dev-ca" {
		t.Fatalf("profile CAs: %d", len(cas))
	}
}

// The requests uniray-ovpn passes: the certificate after the PIN is
// checked, then signatures; a refused PIN is forgotten, and the reason
// replaces the core's EPKI_ERROR.
func TestHardwareKeyAnswers(t *testing.T) {
	key := ecKey(t)
	id := &keyIdentity{cert: testCert(t, "kirill", key, nil, nil, false), where: "test", touch: true}
	store := &fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: key}, pin: "123456", tries: 3}
	withFakeStore(t, store)
	hk, err := newHardwareKey(pkcs11Profile, "123456")
	if err != nil {
		t.Fatal(err)
	}
	if hk.slot != 0x9A {
		t.Fatalf("slot from pkcs11-id: %02x", hk.slot)
	}

	if reply := hk.answer("pki-sign", "ECDSA SHA256 - aGVsbG8="); !strings.HasPrefix(reply, "pki-error ") {
		t.Fatalf("a signature before the certificate: %s", reply)
	}
	hk.takeFailure()
	reply := hk.answer("pki-cert", "")
	if reply != "pki-cert "+base64.StdEncoding.EncodeToString(id.cert.Raw) {
		t.Fatalf("certificate: %.60s", reply)
	}
	if store.slots[0] != 0x9A {
		t.Fatalf("store asked for slot %02x", store.slots[0])
	}
	reply = hk.answer("pki-sign", "ECDSA SHA256 - "+base64.StdEncoding.EncodeToString([]byte("hello")))
	signature, err := base64.StdEncoding.DecodeString(strings.TrimPrefix(reply, "pki-sig "))
	if err != nil || !strings.HasPrefix(reply, "pki-sig ") {
		t.Fatalf("signature: %s", reply)
	}
	digest := sha256.Sum256([]byte("hello"))
	if !ecdsa.VerifyASN1(&key.PublicKey, digest[:], signature) {
		t.Fatal("the signature does not verify")
	}
	if hk.takeFailure() != "" {
		t.Fatal("a failure after success")
	}

	hk.setPIN("000000")
	reply = hk.answer("pki-cert", "")
	if reply != "pki-error hardware key: wrong PIN (2 attempts left)" {
		t.Fatalf("wrong PIN: %s", reply)
	}
	if failure := hk.takeFailure(); failure != "hardware key: wrong PIN (2 attempts left)" {
		t.Fatalf("failure: %q", failure)
	}
	// Forgotten: a retry does not reach the key.
	reply = hk.answer("pki-cert", "")
	if !strings.Contains(reply, "no PIN") || store.tries != 2 {
		t.Fatalf("after a wrong PIN: %s (tries %d)", reply, store.tries)
	}
	hk.setPIN("123456")
	if reply := hk.answer("pki-cert", ""); !strings.HasPrefix(reply, "pki-cert ") {
		t.Fatalf("the new PIN: %s", reply)
	}

	store.ids = nil
	if reply := hk.answer("pki-cert", ""); !strings.Contains(reply, "plugged in") {
		t.Fatalf("no key: %s", reply)
	}
	for _, bad := range []string{"ECDSA SHA256 -", "ECDSA SHA256 - !!!", "ED448 - - aGVsbG8="} {
		if reply := hk.answer("pki-sign", bad); !strings.HasPrefix(reply, "pki-error hardware key: ") || strings.ContainsAny(reply, "\r\n") {
			t.Errorf("%q: %s", bad, reply)
		}
	}
}

func TestParseReconnect(t *testing.T) {
	for _, c := range []struct {
		data, code, pin string
		ok              bool
	}{
		{"", "", "", true},
		{"123456\n", "123456", "", true},
		{" 123456 ", "123456", "", true},
		{"\n654321", "", "654321", true},
		{"123456\r\n654321\r\n", "123456", "654321", true},
		{"a\nb\nc", "", "", false},
	} {
		code, pin, ok := parseReconnect([]byte(c.data))
		if code != c.code || pin != c.pin || ok != c.ok {
			t.Errorf("%q: %q %q %v", c.data, code, pin, ok)
		}
	}
}
