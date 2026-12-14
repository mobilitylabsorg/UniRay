package main

import (
	"bytes"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha1"
	"crypto/sha256"
	"crypto/sha512"
	"crypto/x509"
	"encoding/asn1"
	"encoding/base64"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"fmt"
	"hash"
	"math/big"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Seams for the tests.
var (
	cryptoRand = rand.Read
	timeNow    = time.Now
)

// The client certificate on a hardware key: a YubiKey-like PIV token or a
// smart card, whose private key never leaves it. OpenVPN 3's External PKI
// asks uniray-ovpn for the certificate and for each signature of the TLS
// handshake; uniray-ovpn passes those requests to the engine on its stdout
// and reads the answers on its stdin (see follow):
//
//	pki-cert                                  -> pki-cert <certificate> [<CA> ...]
//	                                             (DER in base64; the CAs are the
//	                                             chain to send after it, see
//	                                             supportingChain)
//	pki-sign <algorithm> <hashalg> <saltlen> <data, base64>
//	                                          -> pki-sig <signature, base64>
//	either                                    -> pki-error <message>
//
// "-" stands for an empty hashalg or saltlen. The engine does the work with
// the operating system's own way to the key (keyStore): PC/SC on Linux,
// CryptoTokenKit on macOS, CNG on Windows. uniray-ovpn is a static binary,
// on Linux on musl, that could not load the system's libraries for that.
//
// The PIN comes with the run's config (the app asks for it at each
// connection, as for a one-time code) and stays in memory only; a PIN the
// key refused is forgotten, so that a retry does not use up the attempts.

// The signature OpenVPN 3 asks for (ExternalPKISignRequest).
type sigKind int

const (
	sigECDSA sigKind = iota
	sigPKCS1
	sigPSS
	sigRaw
)

// signRequest is one signature: what kind, with what hash, of what digest.
type signRequest struct {
	kind sigKind
	// The algorithm as OpenVPN named it, for errors.
	algorithm string
	// The digest's hash; 0 for PKCS #1 when digest is a DigestInfo already
	// (and for a raw RSA block).
	hash   crypto.Hash
	digest []byte
	// PSS: the salt's length.
	saltLength int
}

// parseSignRequest turns OpenVPN 3's request into a digest to sign. With a
// hashalg the core passes the message itself (DigestSign) and the digest
// is made here; without one the data is the digest (Sign), for PKCS #1 a
// DigestInfo.
func parseSignRequest(algorithm, hashalg, saltlen string, data []byte) (*signRequest, error) {
	req := &signRequest{algorithm: algorithm, digest: data}
	var err error
	if hashalg != "" {
		if req.hash, err = hashByName(hashalg); err != nil {
			return nil, err
		}
		h := newHash(req.hash)
		h.Write(data)
		req.digest = h.Sum(nil)
	}
	switch algorithm {
	case "ECDSA":
		req.kind = sigECDSA
		if len(req.digest) == 0 || len(req.digest) > 64 {
			return nil, errors.New("an ECDSA digest of a wrong size")
		}
	case "RSA_PKCS1_PADDING":
		req.kind = sigPKCS1
	case "RSA_PKCS1_PSS_PADDING":
		req.kind = sigPSS
		if req.hash == 0 {
			return nil, errors.New("a PSS signature without its hash")
		}
		switch saltlen {
		case "", "digest", "-1":
			req.saltLength = req.hash.Size()
		case "max", "auto", "-2", "-3":
			req.saltLength = rsa.PSSSaltLengthAuto
		default:
			if req.saltLength, err = strconv.Atoi(saltlen); err != nil || req.saltLength < 0 {
				return nil, fmt.Errorf("a PSS salt length of %q", saltlen)
			}
		}
	case "RSA_NO_PADDING":
		req.kind = sigRaw
	default:
		return nil, fmt.Errorf("the signature algorithm %s is not supported", algorithm)
	}
	return req, nil
}

// hashByName reads OpenSSL's digest names: SHA256, SHA2-256, SHA-256.
func hashByName(name string) (crypto.Hash, error) {
	clean := strings.ToUpper(name)
	clean = strings.ReplaceAll(strings.Replace(clean, "SHA2-", "SHA", 1), "-", "")
	switch clean {
	case "SHA1":
		return crypto.SHA1, nil
	case "SHA224":
		return crypto.SHA224, nil
	case "SHA256":
		return crypto.SHA256, nil
	case "SHA384":
		return crypto.SHA384, nil
	case "SHA512":
		return crypto.SHA512, nil
	}
	return 0, fmt.Errorf("the hash %s is not supported", name)
}

func newHash(hash crypto.Hash) hash.Hash {
	switch hash {
	case crypto.SHA1:
		return sha1.New()
	case crypto.SHA224:
		return sha256.New224()
	case crypto.SHA256:
		return sha256.New()
	case crypto.SHA384:
		return sha512.New384()
	}
	return sha512.New()
}

// The DER prefixes of a PKCS #1 v1.5 DigestInfo, by hash (RFC 8017 9.2).
var digestInfoPrefixes = map[crypto.Hash][]byte{
	crypto.SHA1:   {0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14},
	crypto.SHA224: {0x30, 0x2d, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x04, 0x05, 0x00, 0x04, 0x1c},
	crypto.SHA256: {0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20},
	crypto.SHA384: {0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30},
	crypto.SHA512: {0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40},
}

func digestInfo(hash crypto.Hash, digest []byte) ([]byte, error) {
	prefix, ok := digestInfoPrefixes[hash]
	if !ok || len(digest) != hash.Size() {
		return nil, fmt.Errorf("no PKCS #1 digest info for %s", hashName(hash))
	}
	return append(append([]byte{}, prefix...), digest...), nil
}

// pkcs1Pad is EMSA-PKCS1-v1_5's block for a key of `size` bytes:
// 00 01 FF..FF 00 DigestInfo.
func pkcs1Pad(info []byte, size int) ([]byte, error) {
	if len(info)+11 > size {
		return nil, errors.New("the digest does not fit the RSA key")
	}
	block := make([]byte, size)
	block[1] = 0x01
	for i := 2; i < size-len(info)-1; i++ {
		block[i] = 0xFF
	}
	copy(block[size-len(info):], info)
	return block, nil
}

// pssEncode is EMSA-PSS-ENCODE (RFC 8017 9.1.1) with MGF1 on the same hash,
// for a key of `size` bytes (a modulus of size*8 bits: the top bit of the
// block is cleared). saltLength rsa.PSSSaltLengthAuto takes the most room.
func pssEncode(hash crypto.Hash, digest []byte, saltLength, size int) ([]byte, error) {
	hLen := hash.Size()
	if len(digest) != hLen {
		return nil, errors.New("a PSS digest of the wrong size")
	}
	emLen := size // emBits = 8*size - 1 fits in size bytes
	if saltLength == rsa.PSSSaltLengthAuto {
		saltLength = emLen - hLen - 2
	}
	if saltLength < 0 || emLen < hLen+saltLength+2 {
		return nil, errors.New("the PSS salt does not fit the RSA key")
	}
	salt := make([]byte, saltLength)
	if _, err := cryptoRand(salt); err != nil {
		return nil, err
	}
	h := newHash(hash)
	h.Write(make([]byte, 8))
	h.Write(digest)
	h.Write(salt)
	mHash := h.Sum(nil)
	db := make([]byte, emLen-hLen-1)
	db[len(db)-saltLength-1] = 0x01
	copy(db[len(db)-saltLength:], salt)
	mask := mgf1(hash, mHash, len(db))
	for i := range db {
		db[i] ^= mask[i]
	}
	db[0] &= 0x7F
	return append(append(db, mHash...), 0xBC), nil
}

func mgf1(hash crypto.Hash, seed []byte, length int) []byte {
	var out []byte
	for counter := uint32(0); len(out) < length; counter++ {
		h := newHash(hash)
		h.Write(seed)
		h.Write([]byte{byte(counter >> 24), byte(counter >> 16), byte(counter >> 8), byte(counter)})
		out = h.Sum(out)
	}
	return out[:length]
}

// ecdsaDER turns a raw ECDSA signature, r and s side by side (CNG's), into
// the DER SEQUENCE of two INTEGERs that TLS carries and OpenSSL expects.
func ecdsaDER(raw []byte) ([]byte, error) {
	if len(raw) == 0 || len(raw)%2 != 0 {
		return nil, errors.New("an ECDSA signature of an odd size")
	}
	half := len(raw) / 2
	return asn1.Marshal(struct{ R, S *big.Int }{new(big.Int).SetBytes(raw[:half]), new(big.Int).SetBytes(raw[half:])})
}

// keyIdentity is a certificate with its private key on a hardware key.
type keyIdentity struct {
	cert *x509.Certificate
	// Where it is, for the log: the reader and slot, the token.
	where string
	// A signature may wait for a touch of the key.
	touch bool
	// The store's own handle on the key.
	handle any
}

// keyStore is the operating system's way to the hardware key.
type keyStore interface {
	// The certificates with a private key on a hardware key; `slot`, when
	// not 0, is the PIV slot a profile's pkcs11-id names.
	identities(slot byte) ([]*keyIdentity, error)
	// verifyPIN checks the PIN before the TLS handshake, where the store can
	// do that alone (a pinError when refused); a no-op elsewhere.
	verifyPIN(id *keyIdentity, pin string) error
	// sign returns the signature as TLS carries it (DER for ECDSA).
	sign(id *keyIdentity, req *signRequest, pin string) ([]byte, error)
}

// caStore is a keyStore that also finds CA certificates by the key: on the
// key itself (Linux: the PIV objects of its other slots) or in the
// operating system's stores (macOS: the keychains and tokens; Windows: the
// chain Windows builds from its stores). They may be the intermediate CA
// that issued the key's certificate, which the server may not hold.
type caStore interface {
	// caCertificates returns the CA certificates found, in no order; none
	// found is no error. It needs no PIN and no touch.
	caCertificates(id *keyIdentity) ([]*x509.Certificate, error)
}

// keyGone: the key is not there, taken out or another in its place. Its
// PIN is forgotten with it: the next key may be another one, whose
// attempts a wrong PIN would use up.
type keyGone struct{ message string }

func (e *keyGone) Error() string { return e.message }

func errKeyGone(message string) error { return &keyGone{message} }

// newKeyStore is the platform's store (pki_<os>.go); tests replace it.
var newKeyStore = platformKeyStore

// hardwareKey answers uniray-ovpn's External PKI requests for one network.
type hardwareKey struct {
	store keyStore
	// The PIV slot the profile's pkcs11-id names, 0 for none.
	slot byte
	// The profile's CAs, to pick the certificate they issued when the key
	// holds several, and to build the chain from.
	cas []*x509.Certificate
	// The profile has its own extra-certs: the chain the core sends.
	extraCerts []*x509.Certificate
	ownChain   bool

	mu  sync.Mutex
	pin string
	// The certificate the PIN was last used with: another one means
	// another key, which the PIN may not be for.
	pinCert []byte
	// The identity chosen for this session (at pki-cert).
	chosen *keyIdentity
	// Why the key failed, for the user: it replaces the core's EPKI_ERROR.
	failure string
	// The chain found for a certificate (its DER), not to read the key
	// for it again at each reconnect.
	chainFor []byte
	chain    []*x509.Certificate
}

func newHardwareKey(profile, pin string) (*hardwareKey, error) {
	store, err := newKeyStore()
	if err != nil {
		return nil, err
	}
	key := &hardwareKey{store: store, pin: pin, cas: profileCAs(profile)}
	key.extraCerts, key.ownChain = profileExtraCerts(profile)
	if id := profilePKCS11ID(profile); id != "" {
		if slot, ok := pkcs11IDSlot(id); ok {
			key.slot = slot
		} else {
			logf("Warning", "%s: hardware key: cannot tell the PIV slot from pkcs11-id %q; using the certificate the profile's CA issued", corpLabel, id)
		}
	}
	return key, nil
}

// setPIN gives it the PIN typed for a reconnect.
func (k *hardwareKey) setPIN(pin string) {
	k.mu.Lock()
	defer k.mu.Unlock()
	k.pin = pin
	k.pinCert = nil
}

// takeFailure returns and clears why the key failed in the last session.
func (k *hardwareKey) takeFailure() string {
	k.mu.Lock()
	defer k.mu.Unlock()
	failure := k.failure
	k.failure = ""
	return failure
}

// answer handles one request line (its key and the rest) and returns the
// line to write back.
func (k *hardwareKey) answer(request, rest string) string {
	var reply string
	var err error
	switch request {
	case "pki-cert":
		reply, err = k.certificate()
	case "pki-sign":
		reply, err = k.signLine(rest)
	default:
		err = fmt.Errorf("unknown request %s", request)
	}
	if err != nil {
		message := err.Error()
		if !strings.HasPrefix(message, "hardware key") {
			message = "hardware key: " + message
		}
		message = strings.NewReplacer("\r", " ", "\n", " ").Replace(message)
		k.mu.Lock()
		k.failure = message
		k.mu.Unlock()
		logf("Error", "%s: %s", corpLabel, message)
		return "pki-error " + message
	}
	return reply
}

// certificate picks the identity and checks the PIN with it.
func (k *hardwareKey) certificate() (string, error) {
	k.mu.Lock()
	pin := k.pin
	k.mu.Unlock()
	if pin == "" {
		return "", errors.New("hardware key: no PIN: connect again and enter it")
	}
	identities, err := k.store.identities(k.slot)
	if err != nil {
		k.forgetPIN(err)
		return "", err
	}
	// The profile's extra-certs name the intermediate too, when its <ca>
	// has only the root.
	chosen, why := chooseIdentity(identities, append(append([]*x509.Certificate{}, k.cas...), k.extraCerts...))
	if chosen == nil {
		err := errKeyGone("hardware key: no certificate with a key on it; is the key plugged in?")
		k.forgetPIN(err)
		return "", err
	}
	k.mu.Lock()
	swapped := k.pinCert != nil && !bytes.Equal(k.pinCert, chosen.cert.Raw)
	k.mu.Unlock()
	if swapped {
		err := errKeyGone("hardware key: another certificate than before (another key?): connect again and enter its PIN")
		k.forgetPIN(err)
		return "", err
	}
	logf("Info", "%s: hardware key: %s (%s), issued by %s, serial %s; %s", corpLabel,
		describeName(chosen.cert.Subject.CommonName, chosen.cert.Subject.String()), chosen.where,
		describeName(chosen.cert.Issuer.CommonName, chosen.cert.Issuer.String()), hex.EncodeToString(chosen.cert.SerialNumber.Bytes()), why)
	if err := k.store.verifyPIN(chosen, pin); err != nil {
		k.forgetPIN(err)
		return "", err
	}
	k.mu.Lock()
	k.chosen = chosen
	k.pinCert = chosen.cert.Raw
	k.mu.Unlock()
	reply := "pki-cert " + base64.StdEncoding.EncodeToString(chosen.cert.Raw)
	for _, ca := range k.supportingChain(chosen) {
		reply += " " + base64.StdEncoding.EncodeToString(ca.Raw)
	}
	return reply, nil
}

// supportingChain is the chain of CAs that the TLS Certificate message
// carries after the key's certificate, so that a server that trusts only
// the root takes it: the intermediate CA that issued it (zb-admin-dev-ca
// for ZeBrains' admin keys) and any above it, without the root. The
// sources, first found first used:
//
//   - the profile's own extra-certs: OpenVPN 3 sends those itself (and
//     ignores a chain from External PKI then), so none is given here;
//   - the profile's <ca>: OpenSSL builds the chain from the CAs it trusts
//     by itself (no extra chain set), so none is given here either;
//   - the CAs by the key (caStore): its other PIV slots, the system's
//     stores. Then the whole chain is given, the profile's part included:
//     a chain from External PKI turns OpenSSL's own off.
//
// None is given for a profile without a <ca> either: OpenVPN 3 would take
// it as the CAs to check the server by.
func (k *hardwareKey) supportingChain(id *keyIdentity) []*x509.Certificate {
	switch {
	case k.ownChain:
		logf("Info", "%s: hardware key: chain: %s (the profile's extra-certs)", corpLabel, describeChain(k.extraCerts))
		return nil
	case len(k.cas) == 0:
		return nil
	}
	chain, complete := chainOf(id.cert, k.cas)
	if complete {
		if len(chain) > 0 {
			logf("Info", "%s: hardware key: chain: %s (the profile's CA)", corpLabel, describeChain(chain))
		}
		return nil
	}
	k.mu.Lock()
	cached := bytes.Equal(k.chainFor, id.cert.Raw)
	found := k.chain
	k.mu.Unlock()
	if !cached {
		found = nil
		if store, ok := k.store.(caStore); ok {
			cas, err := store.caCertificates(id)
			if err != nil {
				logf("Warning", "%s: hardware key: looking for its CA: %v", corpLabel, err)
			}
			candidates := append(append([]*x509.Certificate{}, k.cas...), cas...)
			if longer, _ := chainOf(id.cert, candidates); len(longer) > len(chain) {
				found = longer
			}
		}
		k.mu.Lock()
		k.chainFor, k.chain = id.cert.Raw, found
		k.mu.Unlock()
	}
	if len(found) > 0 {
		logf("Info", "%s: hardware key: chain: %s (found by the key)", corpLabel, describeChain(found))
		return found
	}
	if len(chain) > 0 {
		logf("Info", "%s: hardware key: chain: %s (the profile's CA)", corpLabel, describeChain(chain))
	} else if !selfSigned(id.cert) {
		logf("Warning", "%s: hardware key: no chain: neither the profile nor the key has the CA that issued the certificate (%s); the server must hold it, or add it to the profile as <extra-certs>",
			corpLabel, describeName(id.cert.Issuer.CommonName, id.cert.Issuer.String()))
	}
	return nil
}

// The longest chain looked for: a loop of CAs stops here.
const maxChain = 8

// chainOf follows `cert`'s issuers among `cas`: the intermediate CAs from
// its issuer up, without the self-signed root; complete when it reaches
// one (cert itself self-signed: an empty chain, complete).
func chainOf(cert *x509.Certificate, cas []*x509.Certificate) (chain []*x509.Certificate, complete bool) {
	current := cert
	for len(chain) < maxChain {
		if selfSigned(current) {
			return chain, true
		}
		next := issuerOf(current, cas)
		if next == nil || next.Equal(cert) {
			return chain, false
		}
		if selfSigned(next) {
			return chain, true
		}
		for _, have := range chain {
			if have.Equal(next) {
				return chain, false
			}
		}
		chain = append(chain, next)
		current = next
	}
	return chain, false
}

// issuerOf is the CA among `cas` whose key signed `cert`.
func issuerOf(cert *x509.Certificate, cas []*x509.Certificate) *x509.Certificate {
	for _, ca := range cas {
		if bytes.Equal(ca.RawSubject, cert.RawIssuer) && cert.CheckSignatureFrom(ca) == nil {
			return ca
		}
	}
	return nil
}

// selfSigned: a root (or a self-signed certificate), signed by its own key.
func selfSigned(cert *x509.Certificate) bool {
	return bytes.Equal(cert.RawSubject, cert.RawIssuer) &&
		cert.CheckSignature(cert.SignatureAlgorithm, cert.RawTBSCertificate, cert.Signature) == nil
}

func describeChain(chain []*x509.Certificate) string {
	names := make([]string, len(chain))
	for i, cert := range chain {
		names[i] = describeName(cert.Subject.CommonName, cert.Subject.String())
	}
	return strings.Join(names, ", ")
}

func describeName(common, full string) string {
	if common != "" {
		return common
	}
	return full
}

// forgetPIN drops a PIN the key refused, or that of a key that is gone:
// using it again would only use up the attempts left. The PIN lives as long
// as the network's sessions otherwise, its own reconnects included. The
// app, which keeps the PIN for the runs of the connection, forgets it too
// on "pin forgotten".
func (k *hardwareKey) forgetPIN(err error) {
	var refused *pinError
	var gone *keyGone
	if !errors.As(err, &refused) && !errors.As(err, &gone) {
		return
	}
	k.mu.Lock()
	had := k.pin != ""
	k.pin = ""
	k.pinCert = nil
	k.mu.Unlock()
	if had {
		logf("Info", "%s: pin forgotten", corpLabel)
	}
}

func (k *hardwareKey) signLine(rest string) (string, error) {
	fields := strings.Fields(rest)
	if len(fields) != 4 {
		return "", errors.New("a malformed signature request")
	}
	dash := func(value string) string {
		if value == "-" {
			return ""
		}
		return value
	}
	data, err := base64.StdEncoding.DecodeString(fields[3])
	if err != nil {
		return "", errors.New("the data to sign is not base64")
	}
	req, err := parseSignRequest(fields[0], dash(fields[1]), dash(fields[2]), data)
	if err != nil {
		return "", err
	}
	k.mu.Lock()
	chosen, pin := k.chosen, k.pin
	k.mu.Unlock()
	if chosen == nil {
		return "", errors.New("a signature before the certificate")
	}
	if pin == "" {
		return "", errors.New("hardware key: no PIN: connect again and enter it")
	}
	// The app shows "touch the key" between these two reports.
	if chosen.touch {
		logf("Info", "%s: touch", corpLabel)
		defer logf("Info", "%s: touched", corpLabel)
	}
	signature, err := k.store.sign(chosen, req, pin)
	if err != nil {
		k.forgetPIN(err)
		return "", err
	}
	return "pki-sig " + base64.StdEncoding.EncodeToString(signature), nil
}

// chooseIdentity picks the certificate to log in with: the one the
// profile's CA issued (directly or through another CA the profile carries),
// a valid one before an expired one, else the first, and says why.
func chooseIdentity(identities []*keyIdentity, cas []*x509.Certificate) (*keyIdentity, string) {
	if len(identities) == 0 {
		return nil, ""
	}
	if len(identities) == 1 {
		return identities[0], "the only certificate on the key"
	}
	var issued []*keyIdentity
	for _, id := range identities {
		if issuedBy(id.cert, cas) {
			issued = append(issued, id)
		}
	}
	if len(issued) > 0 {
		for _, id := range issued {
			if id.cert.NotAfter.After(timeNow()) && id.cert.NotBefore.Before(timeNow()) {
				return id, fmt.Sprintf("issued by the profile's CA (%d of %d certificates)", len(issued), len(identities))
			}
		}
		return issued[0], "issued by the profile's CA, though not valid now"
	}
	return identities[0], fmt.Sprintf("none of the %d certificates is from the profile's CA: the first one", len(identities))
}

// issuedBy says whether `cert` chains to one of `cas`: verified, or at
// least issued by one of them by name (an intermediate the profile lacks).
func issuedBy(cert *x509.Certificate, cas []*x509.Certificate) bool {
	if len(cas) == 0 {
		return false
	}
	roots, intermediates := x509.NewCertPool(), x509.NewCertPool()
	for _, ca := range cas {
		roots.AddCert(ca)
		intermediates.AddCert(ca)
	}
	if _, err := cert.Verify(x509.VerifyOptions{Roots: roots, Intermediates: intermediates, KeyUsages: []x509.ExtKeyUsage{x509.ExtKeyUsageAny}, CurrentTime: cert.NotBefore.Add(1)}); err == nil {
		return true
	}
	for _, ca := range cas {
		if bytes.Equal(cert.RawIssuer, ca.RawSubject) {
			return true
		}
	}
	return false
}

// profileCAs reads the certificates of the profile's <ca> block.
func profileCAs(profile string) []*x509.Certificate {
	block, _ := inlineBlock(profile, "ca")
	return pemCertificates(block)
}

// profileExtraCerts reads the profile's <extra-certs> block (the app
// inlines an extra-certs file), and says whether it has extra-certs at
// all: a file it names is the core's to read.
func profileExtraCerts(profile string) ([]*x509.Certificate, bool) {
	block, inline := inlineBlock(profile, "extra-certs")
	directive := false
	profileLines(profile, func(_, name string, _ bool) {
		directive = directive || name == "extra-certs"
	})
	return pemCertificates(block), inline || directive
}

// pemCertificates parses the PEM certificates in `text`.
func pemCertificates(text string) []*x509.Certificate {
	var cas []*x509.Certificate
	rest := []byte(text)
	for {
		var der *pem.Block
		der, rest = pem.Decode(rest)
		if der == nil {
			return cas
		}
		if cert, err := x509.ParseCertificate(der.Bytes); err == nil {
			cas = append(cas, cert)
		}
	}
}

// inlineBlock is the text of the profile's <name>...</name>.
func inlineBlock(profile, name string) (string, bool) {
	lower := strings.ToLower(profile)
	start := strings.Index(lower, "<"+name+">")
	if start < 0 {
		return "", false
	}
	start += len(name) + 2
	end := strings.Index(lower[start:], "</"+name+">")
	if end < 0 {
		return "", false
	}
	return profile[start : start+end], true
}

// profileLines calls fn with each line of the profile, the directive's
// name for a line outside the inline blocks.
func profileLines(profile string, fn func(line, directive string, inBlock bool)) {
	block := ""
	for _, line := range strings.SplitAfter(profile, "\n") {
		trimmed := strings.TrimSpace(line)
		if block != "" {
			if strings.EqualFold(trimmed, "</"+block+">") {
				block = ""
			}
			fn(line, "", true)
			continue
		}
		if strings.HasPrefix(trimmed, "<") && strings.HasSuffix(trimmed, ">") && !strings.HasPrefix(trimmed, "</") {
			block = strings.ToLower(trimmed[1 : len(trimmed)-1])
			fn(line, "", true)
			continue
		}
		directive := ""
		if fields := strings.Fields(trimmed); len(fields) > 0 && !strings.HasPrefix(trimmed, "#") && !strings.HasPrefix(trimmed, ";") {
			directive = strings.ToLower(fields[0])
		}
		fn(line, directive, false)
	}
}

// profileUsesPKCS11 says whether an OpenVPN 2 profile takes its key from a
// PKCS #11 token (pkcs11-providers, pkcs11-id).
func profileUsesPKCS11(profile string) bool {
	found := false
	profileLines(profile, func(_, directive string, _ bool) {
		found = found || strings.HasPrefix(directive, "pkcs11-")
	})
	return found
}

// profilePKCS11ID is the profile's pkcs11-id, unquoted, or "".
func profilePKCS11ID(profile string) string {
	id := ""
	profileLines(profile, func(line, directive string, _ bool) {
		if directive == "pkcs11-id" && id == "" {
			value := strings.TrimSpace(strings.TrimSpace(line)[len("pkcs11-id"):])
			id = strings.Trim(value, `'"`)
		}
	})
	return id
}

// profileHasCert says whether the profile carries its own client
// certificate (cert, pkcs12; inline or a file).
func profileHasCert(profile string) bool {
	found := false
	profileLines(profile, func(line, directive string, inBlock bool) {
		trimmed := strings.ToLower(strings.TrimSpace(line))
		found = found || directive == "cert" || directive == "pkcs12" || trimmed == "<cert>" || trimmed == "<pkcs12>"
	})
	return found
}

// withoutExtraCerts drops the profile's extra-certs, line and block.
func withoutExtraCerts(profile string) string {
	var out strings.Builder
	inside := false
	profileLines(profile, func(line, directive string, inBlock bool) {
		trimmed := strings.ToLower(strings.TrimSpace(line))
		switch {
		case trimmed == "<extra-certs>":
			inside = true
		case inside:
			inside = trimmed != "</extra-certs>"
		case directive != "extra-certs":
			out.WriteString(line)
		}
	})
	return out.String()
}

// withoutPKCS11 drops the pkcs11-* directives, which OpenVPN 3 refuses as
// unknown: the engine stands in for the token.
func withoutPKCS11(profile string) string {
	var out strings.Builder
	profileLines(profile, func(line, directive string, _ bool) {
		if !strings.HasPrefix(directive, "pkcs11-") {
			out.WriteString(line)
		}
	})
	return out.String()
}

// pkcs11IDSlot reads the PIV slot from a pkcs11-id
// (manufacturer/model/serial/label/id, with \xNN escapes): the last part,
// the key's CKA_ID in hex.
func pkcs11IDSlot(id string) (byte, bool) {
	parts := strings.Split(id, "/")
	last := pkcs11Unescape(parts[len(parts)-1])
	raw, err := hex.DecodeString(last)
	if err != nil || len(raw) != 1 {
		return 0, false
	}
	return pivSlotOfPKCS11ID(raw[0])
}

func pkcs11Unescape(value string) string {
	var out strings.Builder
	for i := 0; i < len(value); i++ {
		if value[i] == '\\' && i+3 < len(value) && value[i+1] == 'x' {
			if b, err := hex.DecodeString(value[i+2 : i+4]); err == nil {
				out.WriteByte(b[0])
				i += 3
				continue
			}
		}
		out.WriteByte(value[i])
	}
	return out.String()
}
