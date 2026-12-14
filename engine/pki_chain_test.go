package main

import (
	"crypto"
	"crypto/x509"
	"encoding/base64"
	"encoding/pem"
	"strings"
	"testing"
)

// chainStore is a fakeStore that also has CA certificates by the key.
type chainStore struct {
	*fakeStore
	cas   []*x509.Certificate
	asked int
}

func (s *chainStore) caCertificates(*keyIdentity) ([]*x509.Certificate, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.asked++
	return s.cas, nil
}

func pemOf(certs ...*x509.Certificate) string {
	var out strings.Builder
	for _, cert := range certs {
		out.Write(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: cert.Raw}))
	}
	return out.String()
}

// The chain from a certificate to its root, by signature: the CAs between,
// not the root; a CA with the issuer's name and another key is not one.
func TestChainOf(t *testing.T) {
	rootKey, interKey, subKey := ecKey(t), ecKey(t), ecKey(t)
	root := testCert(t, "root", rootKey, nil, nil, true)
	inter := testCert(t, "admin-ca", interKey, root, rootKey, true)
	sub := testCert(t, "sub-ca", subKey, inter, interKey, true)
	leaf := testCert(t, "kirill", ecKey(t), sub, subKey, false)
	impostor := testCert(t, "sub-ca", ecKey(t), inter, interKey, true)
	names := func(chain []*x509.Certificate) string { return describeChain(chain) }

	for _, c := range []struct {
		name     string
		cas      []*x509.Certificate
		want     string
		complete bool
	}{
		{"all of them, in any order", []*x509.Certificate{root, sub, inter}, "sub-ca, admin-ca", true},
		{"no root", []*x509.Certificate{sub, inter}, "sub-ca, admin-ca", false},
		{"a gap", []*x509.Certificate{root, inter}, "", false},
		{"the root only", []*x509.Certificate{root}, "", false},
		{"an impostor first", []*x509.Certificate{impostor, sub, inter, root}, "sub-ca, admin-ca", true},
		{"nothing", nil, "", false},
	} {
		chain, complete := chainOf(leaf, c.cas)
		if names(chain) != c.want || complete != c.complete {
			t.Errorf("%s: %q complete=%v, want %q complete=%v", c.name, names(chain), complete, c.want, c.complete)
		}
	}
	self := testCert(t, "self", ecKey(t), nil, nil, false)
	if chain, complete := chainOf(self, []*x509.Certificate{root}); len(chain) != 0 || !complete {
		t.Errorf("self-signed: %q complete=%v", names(chain), complete)
	}
	if !selfSigned(root) || selfSigned(inter) || !selfSigned(self) {
		t.Error("selfSigned")
	}
}

func TestProfileExtraCerts(t *testing.T) {
	inter := testCert(t, "admin-ca", ecKey(t), nil, nil, true)
	certs, own := profileExtraCerts("client\n<extra-certs>\n" + pemOf(inter) + "</extra-certs>\n")
	if !own || len(certs) != 1 || certs[0].Subject.CommonName != "admin-ca" {
		t.Fatalf("inline: %d %v", len(certs), own)
	}
	if _, own := profileExtraCerts("client\nextra-certs chain.pem\n"); !own {
		t.Error("a file")
	}
	if _, own := profileExtraCerts("client\n# extra-certs chain.pem\n<ca>\nx\n</ca>\n"); own {
		t.Error("commented out")
	}
}

// What pki-cert gives after the certificate: nothing when the profile's
// extra-certs or <ca> make the chain (the core and OpenSSL send it), the
// whole chain when the intermediate is found by the key, once per
// certificate.
func TestHardwareKeySupportingChain(t *testing.T) {
	rootKey, interKey, key := ecKey(t), ecKey(t), ecKey(t)
	root := testCert(t, "zb-root-ca", rootKey, nil, nil, true)
	inter := testCert(t, "zb-admin-dev-ca", interKey, root, rootKey, true)
	leaf := testCert(t, "kirill", key, inter, interKey, false)
	serverCA := testCert(t, "server-ca", ecKey(t), nil, nil, true)
	b64 := func(cert *x509.Certificate) string { return base64.StdEncoding.EncodeToString(cert.Raw) }

	for _, c := range []struct {
		name    string
		profile string
		onKey   []*x509.Certificate
		want    []*x509.Certificate
		asked   int
	}{
		{"the profile's extra-certs", "client\n<ca>\n" + pemOf(serverCA, root) + "</ca>\n<extra-certs>\n" + pemOf(inter) + "</extra-certs>\n",
			[]*x509.Certificate{inter}, nil, 0},
		{"the profile's <ca> has it", "client\n<ca>\n" + pemOf(serverCA, root, inter) + "</ca>\n", []*x509.Certificate{inter}, nil, 0},
		{"on the key", "client\n<ca>\n" + pemOf(serverCA, root) + "</ca>\n", []*x509.Certificate{inter, serverCA}, []*x509.Certificate{inter}, 1},
		{"nowhere", "client\n<ca>\n" + pemOf(serverCA, root) + "</ca>\n", nil, nil, 1},
		{"no <ca> in the profile", "client\n", []*x509.Certificate{inter}, nil, 0},
	} {
		t.Run(c.name, func(t *testing.T) {
			id := &keyIdentity{cert: leaf, where: "test"}
			store := &chainStore{fakeStore: &fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: key}, pin: "123456", tries: 3}, cas: c.onKey}
			withFakeStore(t, store)
			hk, err := newHardwareKey(c.profile, "123456")
			if err != nil {
				t.Fatal(err)
			}
			want := "pki-cert " + b64(leaf)
			for _, ca := range c.want {
				want += " " + b64(ca)
			}
			for range 2 {
				if reply := hk.answer("pki-cert", ""); reply != want {
					t.Fatalf("got  %.120s\nwant %.120s", reply, want)
				}
			}
			if store.asked != c.asked {
				t.Fatalf("the key was asked for CAs %d times, want %d", store.asked, c.asked)
			}
		})
	}

	// A store without CAs (no caStore) gives the certificate alone.
	id := &keyIdentity{cert: leaf, where: "test"}
	withFakeStore(t, &fakeStore{ids: []*keyIdentity{id}, keys: map[*keyIdentity]crypto.Signer{id: key}, pin: "123456", tries: 3})
	hk, _ := newHardwareKey("client\n<ca>\n"+pemOf(root)+"</ca>\n", "123456")
	if reply := hk.answer("pki-cert", ""); reply != "pki-cert "+b64(leaf) {
		t.Fatalf("no caStore: %.120s", reply)
	}
}
