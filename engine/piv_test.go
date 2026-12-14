package main

import (
	"bytes"
	"compress/gzip"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"crypto/x509/pkix"
	"errors"
	"math/big"
	"strings"
	"testing"
	"time"
)

// fakePIV is a PIV card application as a YubiKey answers: certificates and
// keys in slots, a PIN with a retry counter, responses in chunks behind
// 61xx, chained commands.
type fakePIV struct {
	pin      string
	tries    int
	verified bool
	selected bool
	certs    map[byte][]byte
	keys     map[byte]crypto.Signer
	touch    map[byte]byte
	gzipped  bool
	// The most a response carries before 61xx.
	chunk int
	// Pending response data for GET RESPONSE, and a chained command's data.
	pending []byte
	chained []byte
	// Every command APDU, for the tests to look at.
	log [][]byte
	// What GENERAL AUTHENTICATE was asked to sign.
	signed []byte
}

func newFakePIV() *fakePIV {
	return &fakePIV{pin: "123456", tries: 3, certs: map[byte][]byte{}, keys: map[byte]crypto.Signer{}, touch: map[byte]byte{}, chunk: 200}
}

func sw(code uint16) []byte { return []byte{byte(code >> 8), byte(code)} }

func (f *fakePIV) respond(data []byte) []byte {
	if len(data) > f.chunk {
		f.pending = data[f.chunk:]
		left := len(f.pending)
		if left > 255 {
			left = 0
		}
		return append(append([]byte{}, data[:f.chunk]...), 0x61, byte(left))
	}
	f.pending = nil
	return append(append([]byte{}, data...), 0x90, 0x00)
}

func (f *fakePIV) transmit(apdu []byte) ([]byte, error) {
	f.log = append(f.log, append([]byte{}, apdu...))
	if len(apdu) < 4 {
		return sw(0x6700), nil
	}
	cla, ins, p1, p2 := apdu[0], apdu[1], apdu[2], apdu[3]
	var data []byte
	if len(apdu) > 5 {
		n := int(apdu[4])
		if len(apdu) < 5+n {
			return sw(0x6700), nil
		}
		data = apdu[5 : 5+n]
	}
	if cla&0x10 != 0 {
		f.chained = append(f.chained, data...)
		return sw(0x9000), nil
	}
	if f.chained != nil {
		data = append(f.chained, data...)
		f.chained = nil
	}
	switch ins {
	case 0xA4:
		if !bytes.HasPrefix(pivAID, data) && !bytes.HasPrefix(data, pivAID) {
			return sw(0x6A82), nil
		}
		f.selected = true
		f.verified = false
		return f.respond([]byte{0x61, 0x02, 0x4F, 0x00}), nil
	case 0xC0:
		return f.respond(f.pending), nil
	}
	if !f.selected {
		return sw(0x6985), nil
	}
	switch ins {
	case 0xCB:
		var slot byte
		for s, object := range pivCertObjects {
			if bytes.Equal(data, berTLV(0x5C, object)) {
				slot = s
			}
		}
		der, ok := f.certs[slot]
		if !ok {
			return sw(0x6A82), nil
		}
		info := byte(0)
		if f.gzipped {
			var packed bytes.Buffer
			w := gzip.NewWriter(&packed)
			w.Write(der)
			w.Close()
			der, info = packed.Bytes(), 1
		}
		object := append(append(berTLV(0x70, der), berTLV(0x71, []byte{info})...), 0xFE, 0x00)
		return f.respond(berTLV(0x53, object)), nil
	case 0x20:
		if len(data) == 0 {
			if f.verified {
				return sw(0x9000), nil
			}
			return sw(0x63C0 | uint16(f.tries)), nil
		}
		if f.tries == 0 {
			return sw(0x6983), nil
		}
		if string(bytes.TrimRight(data, "\xff")) != f.pin {
			f.tries--
			f.verified = false
			return sw(0x63C0 | uint16(f.tries)), nil
		}
		f.tries, f.verified = 3, true
		return sw(0x9000), nil
	case 0xF7:
		touch, ok := f.touch[p2]
		if !ok {
			return sw(0x6A88), nil
		}
		return f.respond(append([]byte{0x01, 0x01, p1}, berTLV(0x02, []byte{1, touch})...)), nil
	case 0x87:
		key, ok := f.keys[p2]
		if !ok {
			return sw(0x6A88), nil
		}
		if !f.verified {
			return sw(0x6982), nil
		}
		template, _, err := berFind(data, 0x7C)
		if err != nil {
			return sw(0x6A80), nil
		}
		challenge, _, err := berFind(template, 0x81)
		if err != nil {
			return sw(0x6A80), nil
		}
		f.signed = append([]byte{}, challenge...)
		var signature []byte
		switch key := key.(type) {
		case *ecdsa.PrivateKey:
			if p1 != pivAlgP256 || len(challenge) != 32 {
				return sw(0x6A80), nil
			}
			signature, _ = ecdsa.SignASN1(rand.Reader, key, challenge)
		case *rsa.PrivateKey:
			if p1 != pivAlgRSA2048 || len(challenge) != key.Size() {
				return sw(0x6A80), nil
			}
			m := new(big.Int).SetBytes(challenge)
			signature = m.Exp(m, key.D, key.N).FillBytes(make([]byte, key.Size()))
		}
		return f.respond(berTLV(0x7C, berTLV(0x82, signature))), nil
	}
	return sw(0x6D00), nil
}

// testCert makes a certificate for `key`, signed by `parent` (self-signed
// when nil).
func testCert(t *testing.T, name string, key crypto.Signer, parent *x509.Certificate, parentKey crypto.Signer, ca bool) *x509.Certificate {
	t.Helper()
	serial, _ := rand.Int(rand.Reader, big.NewInt(1<<62))
	template := &x509.Certificate{
		SerialNumber:          serial,
		Subject:               pkix.Name{CommonName: name},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(24 * time.Hour),
		BasicConstraintsValid: true,
		IsCA:                  ca,
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageCertSign,
	}
	if !ca {
		template.ExtKeyUsage = []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}
	}
	if parent == nil {
		parent, parentKey = template, key
	}
	der, err := x509.CreateCertificate(rand.Reader, template, parent, key.Public(), parentKey)
	if err != nil {
		t.Fatal(err)
	}
	cert, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatal(err)
	}
	return cert
}

func ecKey(t *testing.T) *ecdsa.PrivateKey {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return key
}

// A certificate longer than one response comes through GET RESPONSE, also
// gzipped, as the PIV object's CertInfo says.
func TestPIVReadsTheCertificateInChunks(t *testing.T) {
	for _, gzipped := range []bool{false, true} {
		card := newFakePIV()
		card.chunk = 50
		card.gzipped = gzipped
		key := ecKey(t)
		cert := testCert(t, "user", key, nil, nil, false)
		card.certs[0x9A] = cert.Raw
		piv := &pivCard{t: card}
		if err := piv.selectApp(); err != nil {
			t.Fatal(err)
		}
		got, err := piv.certificate(0x9A)
		if err != nil {
			t.Fatalf("gzipped=%v: %v", gzipped, err)
		}
		if !bytes.Equal(got.Raw, cert.Raw) {
			t.Fatalf("gzipped=%v: another certificate", gzipped)
		}
		if _, err := piv.certificate(0x9C); err == nil {
			t.Fatal("an empty slot gave a certificate")
		}
	}
}

// A wrong PIN says how many attempts are left; none left is blocked. VERIFY
// carries the PIN padded with FF to 8 bytes and no Le.
func TestPIVVerifyPIN(t *testing.T) {
	card := newFakePIV()
	piv := &pivCard{t: card}
	if err := piv.selectApp(); err != nil {
		t.Fatal(err)
	}
	var refused *pinError
	if err := piv.verify("000000"); !errors.As(err, &refused) || refused.left != 2 || refused.blocked {
		t.Fatalf("wrong PIN: %v", err)
	}
	if !strings.Contains(refused.Error(), "2 attempts left") {
		t.Fatalf("message: %s", refused.Error())
	}
	last := card.log[len(card.log)-1]
	if want := []byte{0x00, 0x20, 0x00, 0x80, 0x08, '0', '0', '0', '0', '0', '0', 0xFF, 0xFF}; !bytes.Equal(last, want) {
		t.Fatalf("VERIFY APDU % X, want % X", last, want)
	}
	if err := piv.verify("123456"); err != nil {
		t.Fatalf("right PIN: %v", err)
	}
	piv.verify("000000")
	piv.verify("000000")
	if err := piv.verify("000000"); !errors.As(err, &refused) || !refused.blocked {
		t.Fatalf("third wrong PIN: %v", err)
	}
	if err := piv.verify("123456"); !errors.As(err, &refused) || !refused.blocked {
		t.Fatalf("blocked PIN: %v", err)
	}
	if !strings.Contains(refused.Error(), "blocked") {
		t.Fatalf("message: %s", refused.Error())
	}
	if err := piv.verify("12345"); err == nil {
		t.Fatal("a 5-digit PIN went to the card")
	}
}

// ECDSA P-256: the card signs the digest fitted to 32 bytes and returns
// DER, which verifies against the certificate's key.
func TestPIVSignsECDSA(t *testing.T) {
	card := newFakePIV()
	key := ecKey(t)
	cert := testCert(t, "user", key, nil, nil, false)
	card.certs[0x9A], card.keys[0x9A] = cert.Raw, key
	piv := &pivCard{t: card}
	piv.selectApp()
	alg, size, err := pivAlgorithm(cert)
	if err != nil || alg != pivAlgP256 || size != 32 {
		t.Fatalf("algorithm %02x %d %v", alg, size, err)
	}
	for _, hashalg := range []string{"SHA256", "SHA384", "SHA1"} {
		req, err := parseSignRequest("ECDSA", hashalg, "", []byte("handshake transcript"))
		if err != nil {
			t.Fatal(err)
		}
		input, err := pivSignInput(req, alg, size)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := piv.sign(0x9A, alg, input); err == nil {
			t.Fatal("signed without the PIN")
		}
		if err := piv.verify("123456"); err != nil {
			t.Fatal(err)
		}
		signature, err := piv.sign(0x9A, alg, input)
		if err != nil {
			t.Fatal(err)
		}
		// ECDSA truncates a longer digest itself; a shorter one keeps its value.
		if !ecdsa.VerifyASN1(&key.PublicKey, req.digest, signature) {
			t.Fatalf("%s: the signature does not verify", hashalg)
		}
		card.verified = false
	}
}

// RSA 2048: the block is padded here (PKCS #1 v1.5 or PSS) and goes in
// chained commands, as it is longer than one APDU.
func TestPIVSignsRSA(t *testing.T) {
	card := newFakePIV()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	cert := testCert(t, "user", key, nil, nil, false)
	card.certs[0x9A], card.keys[0x9A] = cert.Raw, key
	piv := &pivCard{t: card}
	piv.selectApp()
	alg, size, _ := pivAlgorithm(cert)
	message := []byte("handshake transcript")
	digest := sha256.Sum256(message)

	for _, c := range []struct{ algorithm, hashalg, saltlen string }{
		{"RSA_PKCS1_PADDING", "SHA256", ""},
		{"RSA_PKCS1_PSS_PADDING", "SHA256", "digest"},
		{"RSA_PKCS1_PSS_PADDING", "SHA256", "max"},
	} {
		req, err := parseSignRequest(c.algorithm, c.hashalg, c.saltlen, message)
		if err != nil {
			t.Fatal(err)
		}
		input, err := pivSignInput(req, alg, size)
		if err != nil {
			t.Fatal(err)
		}
		piv.verify("123456")
		card.log = nil
		signature, err := piv.sign(0x9A, alg, input)
		if err != nil {
			t.Fatal(err)
		}
		if card.log[0][0] != 0x10 {
			t.Fatalf("%v: a %d-byte block not chained", c, len(input))
		}
		if c.algorithm == "RSA_PKCS1_PADDING" {
			err = rsa.VerifyPKCS1v15(&key.PublicKey, crypto.SHA256, digest[:], signature)
		} else {
			err = rsa.VerifyPSS(&key.PublicKey, crypto.SHA256, digest[:], signature, &rsa.PSSOptions{SaltLength: rsa.PSSSaltLengthAuto})
		}
		if err != nil {
			t.Fatalf("%v: %v", c, err)
		}
	}

	// Without a hashalg the core gives the DigestInfo itself.
	info, _ := digestInfo(crypto.SHA256, digest[:])
	req, _ := parseSignRequest("RSA_PKCS1_PADDING", "", "", info)
	input, err := pivSignInput(req, alg, size)
	if err != nil {
		t.Fatal(err)
	}
	signature, err := piv.sign(0x9A, alg, input)
	if err != nil {
		t.Fatal(err)
	}
	if want, _ := rsa.SignPKCS1v15(nil, key, crypto.SHA256, digest[:]); !bytes.Equal(signature, want) {
		t.Fatal("PKCS #1 v1.5 over a given DigestInfo differs from crypto/rsa's")
	}
}

func TestPIVTouchPolicy(t *testing.T) {
	card := newFakePIV()
	card.touch[0x9A] = byte(pivTouchAlways)
	card.touch[0x9C] = byte(pivTouchNever)
	piv := &pivCard{t: card}
	piv.selectApp()
	for slot, want := range map[byte]pivTouch{0x9A: pivTouchAlways, 0x9C: pivTouchNever, 0x9D: pivTouchUnknown} {
		if got := piv.touchPolicy(slot); got != want {
			t.Errorf("slot %02x: touch %d, want %d", slot, got, want)
		}
	}
}

func TestPKCS11IDSlot(t *testing.T) {
	for id, want := range map[string]byte{
		`piv_II/PKCS\x2315\x20emulated/a1b2c3d4/Kirill\x20(PIV\x20Card\x20Holder\x20pin)/01`:      0x9A,
		`Yubico\x20%28www.yubico.com%29/YubiKey\x20YK5/12345678/YubiKey\x20PIV\x20%2312345678/02`: 0x9C,
		`x/y/z/label/05`: 0x82,
		`x/y/z/label/18`: 0x95,
	} {
		got, ok := pkcs11IDSlot(id)
		if !ok || got != want {
			t.Errorf("%s: slot %02x %v, want %02x", id, got, ok, want)
		}
	}
	for _, id := range []string{"", "x/y/z/label/zz", "x/y/z/label/0102", "x/y/z/label/40"} {
		if _, ok := pkcs11IDSlot(id); ok {
			t.Errorf("%q gave a slot", id)
		}
	}
}

func TestBERTLV(t *testing.T) {
	for _, size := range []int{0, 1, 127, 128, 255, 256, 1500} {
		value := bytes.Repeat([]byte{0xAB}, size)
		encoded := append(berTLV(0x70, value), berTLV(0x71, []byte{1})...)
		got, rest, err := berFind(encoded, 0x70)
		if err != nil || !bytes.Equal(got, value) {
			t.Fatalf("size %d: %v", size, err)
		}
		if info, _, err := berFind(rest, 0x71); err != nil || !bytes.Equal(info, []byte{1}) {
			t.Fatalf("size %d: after it: %v", size, err)
		}
	}
	if _, _, err := berFind([]byte{0x70, 0x05, 0x01}, 0x70); err == nil {
		t.Fatal("a truncated TLV was read")
	}
}
