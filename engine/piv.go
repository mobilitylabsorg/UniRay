package main

import (
	"bytes"
	"compress/gzip"
	"crypto"
	"crypto/ecdsa"
	"crypto/ed25519"
	"crypto/elliptic"
	"crypto/rsa"
	"crypto/x509"
	"errors"
	"fmt"
	"io"
)

// The PIV card application (NIST SP 800-73-4), as YubiKeys and keys like
// them carry it: the client certificate and its key in a slot, a PIN, and
// GENERAL AUTHENTICATE to sign with the key, which never leaves the card.
// This speaks its APDUs over any transport; Linux gives it pcscd's (see
// pki_linux.go), the tests a card of their own.

// apduTransport sends one command APDU and returns the response with its
// two status bytes.
type apduTransport interface {
	transmit(apdu []byte) ([]byte, error)
}

// pivAID is the PIV application's identifier (its first nine bytes, which
// SELECT takes as a prefix).
var pivAID = []byte{0xA0, 0x00, 0x00, 0x03, 0x08, 0x00, 0x00, 0x10, 0x00}

// The slots and the data objects that hold their certificates.
var pivCertObjects = map[byte][]byte{
	0x9A: {0x5F, 0xC1, 0x05}, // PIV Authentication
	0x9C: {0x5F, 0xC1, 0x0A}, // Digital Signature
	0x9D: {0x5F, 0xC1, 0x0B}, // Key Management
	0x9E: {0x5F, 0xC1, 0x01}, // Card Authentication
}

func init() {
	// The retired key management slots 82..95: objects 5FC10D..5FC120.
	for slot := byte(0x82); slot <= 0x95; slot++ {
		pivCertObjects[slot] = []byte{0x5F, 0xC1, 0x0D + (slot - 0x82)}
	}
}

// The key algorithms of GENERAL AUTHENTICATE.
const (
	pivAlgRSA1024 = 0x06
	pivAlgRSA2048 = 0x07
	pivAlgRSA3072 = 0x05
	pivAlgRSA4096 = 0x16
	pivAlgP256    = 0x11
	pivAlgP384    = 0x14
	pivAlgEd25519 = 0xE0
)

// pivTouch is a slot's touch policy, as the key reports it.
type pivTouch byte

const (
	pivTouchUnknown pivTouch = 0
	pivTouchNever   pivTouch = 1
	pivTouchAlways  pivTouch = 2
	pivTouchCached  pivTouch = 3
)

// pivStatus is a status word other than 9000.
type pivStatus uint16

func (s pivStatus) Error() string {
	switch {
	case s == 0x6982:
		return "the key refused: security status not satisfied (PIN not verified or no touch in time)"
	case s == 0x6985:
		return "the key refused: conditions of use not satisfied (no touch in time?)"
	case s == 0x6A82, s == 0x6A80:
		return "not found on the key"
	case s == 0x6D00:
		return "the key does not know this command"
	}
	return fmt.Sprintf("the key answered %04X", uint16(s))
}

// pinError is a PIN the key did not take.
type pinError struct {
	// Attempts left, -1 when the key does not say.
	left    int
	blocked bool
}

func (e *pinError) Error() string {
	switch {
	case e.blocked:
		return "hardware key: the PIN is blocked; unblock it with the PUK"
	case e.left >= 0:
		return fmt.Sprintf("hardware key: wrong PIN (%d attempts left)", e.left)
	}
	return "hardware key: wrong PIN"
}

// pivCard is the PIV application on a card, selected.
type pivCard struct {
	t apduTransport
}

// command sends one command, chained when its data does not fit one APDU,
// and collects the whole response (61xx: more to GET RESPONSE). Returns the
// data and the final status word.
func (p *pivCard) command(cla, ins, p1, p2 byte, data []byte) ([]byte, uint16, error) {
	for len(data) > 255 {
		apdu := append([]byte{cla | 0x10, ins, p1, p2, 255}, data[:255]...)
		response, err := p.t.transmit(apdu)
		if err != nil {
			return nil, 0, err
		}
		if len(response) < 2 {
			return nil, 0, errors.New("the key gave a short response")
		}
		if sw := uint16(response[len(response)-2])<<8 | uint16(response[len(response)-1]); sw != 0x9000 {
			return nil, sw, nil
		}
		data = data[255:]
	}
	apdu := []byte{cla, ins, p1, p2}
	if len(data) > 0 {
		apdu = append(append(apdu, byte(len(data))), data...)
	}
	// Le: as much as there is; VERIFY takes none.
	if ins != 0x20 {
		apdu = append(apdu, 0x00)
	}
	var out []byte
	for range 64 {
		response, err := p.t.transmit(apdu)
		if err != nil {
			return nil, 0, err
		}
		if len(response) < 2 {
			return nil, 0, errors.New("the key gave a short response")
		}
		sw1, sw2 := response[len(response)-2], response[len(response)-1]
		out = append(out, response[:len(response)-2]...)
		if sw1 != 0x61 {
			return out, uint16(sw1)<<8 | uint16(sw2), nil
		}
		apdu = []byte{0x00, 0xC0, 0x00, 0x00, sw2} // GET RESPONSE
	}
	return nil, 0, errors.New("the key's response does not end")
}

// selectApp selects the PIV application.
func (p *pivCard) selectApp() error {
	_, sw, err := p.command(0x00, 0xA4, 0x04, 0x00, pivAID)
	if err != nil {
		return err
	}
	if sw != 0x9000 {
		return fmt.Errorf("no PIV application: %w", pivStatus(sw))
	}
	return nil
}

// certificate reads the certificate in `slot`.
func (p *pivCard) certificate(slot byte) (*x509.Certificate, error) {
	object, ok := pivCertObjects[slot]
	if !ok {
		return nil, fmt.Errorf("no PIV slot %02x", slot)
	}
	response, sw, err := p.command(0x00, 0xCB, 0x3F, 0xFF, berTLV(0x5C, object))
	if err != nil {
		return nil, err
	}
	if sw != 0x9000 {
		return nil, pivStatus(sw)
	}
	container, _, err := berFind(response, 0x53)
	if err != nil {
		return nil, fmt.Errorf("the certificate object: %w", err)
	}
	der, _, err := berFind(container, 0x70)
	if err != nil {
		return nil, fmt.Errorf("the certificate object: %w", err)
	}
	// CertInfo 01: the certificate is gzipped.
	if info, _, err := berFind(container, 0x71); err == nil && len(info) == 1 && info[0]&0x01 != 0 {
		reader, err := gzip.NewReader(bytes.NewReader(der))
		if err != nil {
			return nil, fmt.Errorf("the compressed certificate: %w", err)
		}
		if der, err = io.ReadAll(io.LimitReader(reader, 1<<16)); err != nil {
			return nil, fmt.Errorf("the compressed certificate: %w", err)
		}
	}
	return x509.ParseCertificate(der)
}

// touchPolicy asks the key (YubiKey 5.3 and later: GET METADATA) whether
// `slot` waits for a touch; pivTouchUnknown when it does not say.
func (p *pivCard) touchPolicy(slot byte) pivTouch {
	response, sw, err := p.command(0x00, 0xF7, 0x00, slot, nil)
	if err != nil || sw != 0x9000 {
		return pivTouchUnknown
	}
	policy, _, err := berFind(response, 0x02)
	if err != nil || len(policy) != 2 {
		return pivTouchUnknown
	}
	return pivTouch(policy[1])
}

// verify presents the PIN: 6 to 8 characters, padded with FF to 8.
func (p *pivCard) verify(pin string) error {
	if len(pin) < 6 || len(pin) > 8 {
		return errors.New("hardware key: a PIV PIN has 6 to 8 characters")
	}
	padded := bytes.Repeat([]byte{0xFF}, 8)
	copy(padded, pin)
	_, sw, err := p.command(0x00, 0x20, 0x00, 0x80, padded)
	if err != nil {
		return err
	}
	return pinStatus(sw)
}

// pinStatus turns VERIFY's status into nil or a pinError.
func pinStatus(sw uint16) error {
	switch {
	case sw == 0x9000:
		return nil
	case sw&0xFFF0 == 0x63C0:
		left := int(sw & 0x0F)
		return &pinError{left: left, blocked: left == 0}
	case sw == 0x6983:
		return &pinError{left: 0, blocked: true}
	}
	return fmt.Errorf("hardware key: VERIFY: %w", pivStatus(sw))
}

// sign has the key in `slot` (algorithm `alg`) sign `input`: for EC the
// digest, sized to the curve; for RSA the whole padded block. Returns the
// card's signature: DER for EC, the raw block for RSA.
func (p *pivCard) sign(slot, alg byte, input []byte) ([]byte, error) {
	template := berTLV(0x7C, append([]byte{0x82, 0x00}, berTLV(0x81, input)...))
	response, sw, err := p.command(0x00, 0x87, alg, slot, template)
	if err != nil {
		return nil, err
	}
	if sw != 0x9000 {
		return nil, fmt.Errorf("hardware key: signing: %w", pivStatus(sw))
	}
	inner, _, err := berFind(response, 0x7C)
	if err != nil {
		return nil, fmt.Errorf("hardware key: the signature: %w", err)
	}
	signature, _, err := berFind(inner, 0x82)
	if err != nil {
		return nil, fmt.Errorf("hardware key: the signature: %w", err)
	}
	return signature, nil
}

// pivAlgorithm is the PIV algorithm of the key behind `cert`, and the size
// of what it signs (the curve's or the modulus' bytes).
func pivAlgorithm(cert *x509.Certificate) (byte, int, error) {
	switch key := cert.PublicKey.(type) {
	case *ecdsa.PublicKey:
		switch key.Curve {
		case elliptic.P256():
			return pivAlgP256, 32, nil
		case elliptic.P384():
			return pivAlgP384, 48, nil
		}
		return 0, 0, fmt.Errorf("hardware key: the curve %s is not a PIV one", key.Curve.Params().Name)
	case *rsa.PublicKey:
		size := key.Size()
		switch size * 8 {
		case 1024:
			return pivAlgRSA1024, size, nil
		case 2048:
			return pivAlgRSA2048, size, nil
		case 3072:
			return pivAlgRSA3072, size, nil
		case 4096:
			return pivAlgRSA4096, size, nil
		}
		return 0, 0, fmt.Errorf("hardware key: RSA %d is not a PIV key size", size*8)
	case ed25519.PublicKey:
		return pivAlgEd25519, 0, nil
	}
	return 0, 0, errors.New("hardware key: the certificate's key is neither EC nor RSA")
}

// pivSignInput is what GENERAL AUTHENTICATE signs for `req` with a key of
// algorithm `alg` and `size` bytes: the digest fitted to the curve, or the
// RSA block padded here (PKCS #1 v1.5 or PSS), as the card signs raw.
func pivSignInput(req *signRequest, alg byte, size int) ([]byte, error) {
	switch alg {
	case pivAlgP256, pivAlgP384:
		if req.kind != sigECDSA {
			return nil, fmt.Errorf("hardware key: an EC key cannot sign %s", req.algorithm)
		}
		return fitDigest(req.digest, size), nil
	case pivAlgRSA1024, pivAlgRSA2048, pivAlgRSA3072, pivAlgRSA4096:
		switch req.kind {
		case sigPKCS1:
			info := req.digest
			if req.hash != 0 {
				var err error
				if info, err = digestInfo(req.hash, req.digest); err != nil {
					return nil, err
				}
			}
			return pkcs1Pad(info, size)
		case sigPSS:
			return pssEncode(req.hash, req.digest, req.saltLength, size)
		case sigRaw:
			if len(req.digest) != size {
				return nil, errors.New("hardware key: a raw RSA block of the wrong size")
			}
			return req.digest, nil
		}
		return nil, fmt.Errorf("hardware key: an RSA key cannot sign %s", req.algorithm)
	}
	return nil, errors.New("hardware key: this key type cannot sign for OpenVPN here")
}

// fitDigest sizes an ECDSA input to the curve: a longer digest is cut to
// its leftmost bytes, as ECDSA does anyway; a shorter one gets leading
// zeros, which keep its value.
func fitDigest(digest []byte, size int) []byte {
	if len(digest) >= size {
		return digest[:size]
	}
	return append(make([]byte, size-len(digest)), digest...)
}

// berTLV encodes one BER-TLV with a one-byte tag.
func berTLV(tag byte, value []byte) []byte {
	out := []byte{tag}
	switch n := len(value); {
	case n < 0x80:
		out = append(out, byte(n))
	case n < 0x100:
		out = append(out, 0x81, byte(n))
	default:
		out = append(out, 0x82, byte(n>>8), byte(n))
	}
	return append(out, value...)
}

// berFind finds the first TLV with a one-byte `tag` at the top level of
// `data` and returns its value and what follows it.
func berFind(data []byte, tag byte) ([]byte, []byte, error) {
	for len(data) > 0 {
		if len(data) < 2 {
			return nil, nil, errors.New("truncated TLV")
		}
		got := data[0]
		length, rest := int(data[1]), data[2:]
		switch {
		case length == 0x81 && len(rest) >= 1:
			length, rest = int(rest[0]), rest[1:]
		case length == 0x82 && len(rest) >= 2:
			length, rest = int(rest[0])<<8|int(rest[1]), rest[2:]
		case length == 0x83 && len(rest) >= 3:
			length, rest = int(rest[0])<<16|int(rest[1])<<8|int(rest[2]), rest[3:]
		case length >= 0x80:
			return nil, nil, errors.New("bad TLV length")
		}
		if length > len(rest) {
			return nil, nil, errors.New("truncated TLV")
		}
		if got == tag {
			return rest[:length], rest[length:], nil
		}
		data = rest[length:]
	}
	return nil, nil, fmt.Errorf("no tag %02X", tag)
}

// The pkcs11-id of an OpenVPN 2 profile ends in the key's CKA_ID; OpenSC's
// and Yubico's PKCS #11 modules number PIV slots the same way.
func pivSlotOfPKCS11ID(id byte) (byte, bool) {
	switch {
	case id == 1:
		return 0x9A, true
	case id == 2:
		return 0x9C, true
	case id == 3:
		return 0x9D, true
	case id == 4:
		return 0x9E, true
	case id >= 5 && id <= 0x18:
		return 0x82 + (id - 5), true
	}
	return 0, false
}

// hashName names the crypto.Hash for the log and errors.
func hashName(hash crypto.Hash) string {
	if hash == 0 {
		return "none"
	}
	return hash.String()
}
