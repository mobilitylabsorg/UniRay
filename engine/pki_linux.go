//go:build linux && !android

package main

import (
	"crypto/x509"
	"errors"
	"fmt"
	"sort"
	"strings"
	"time"
)

// Linux: the PIV application through pcscd (pcsc-lite, see pcsclite.go),
// with no OpenSC or PKCS #11 module in between. A YubiKey's CCID interface
// is a reader of its own.
func platformKeyStore() (keyStore, error) {
	return &pivStore{socket: pcscSocket()}, nil
}

// pivStore connects to pcscd for each operation and leaves the card as it
// was: nothing is held between signatures, and other programs (GnuPG, ssh,
// a browser) can use the reader in between.
type pivStore struct {
	socket string
}

// pivHandle is where an identity's key is.
type pivHandle struct {
	reader string
	slot   byte
	alg    byte
	size   int
}

// The slots a certificate for logging in is looked for in, when the
// profile does not name one: PIV Authentication first.
var pivLoginSlots = []byte{0x9A, 0x9C, 0x9D, 0x9E}

func (s *pivStore) identities(slot byte) ([]*keyIdentity, error) {
	client, err := pcscDial(s.socket)
	if err != nil {
		return nil, err
	}
	defer client.close()
	readers, err := client.readers()
	if err != nil {
		return nil, fmt.Errorf("pcscd: %w", err)
	}
	slots := pivLoginSlots
	if slot != 0 {
		slots = []byte{slot}
	}
	var found []*keyIdentity
	var problems []string
	present, busy := 0, 0
	for _, reader := range readers {
		if !reader.present {
			continue
		}
		present++
		ids, err := s.readerIdentities(client, reader.name, slots)
		if err != nil {
			if errors.Is(err, pcscError(pcscSharingViolated)) {
				busy++
			}
			problems = append(problems, reader.name+": "+err.Error())
			continue
		}
		found = append(found, ids...)
	}
	if len(found) == 0 {
		switch {
		case len(readers) == 0 || present == 0:
			return nil, errKeyGone("hardware key: not found; plug it in (pcscd sees no card)")
		case busy > 0:
			return nil, errKeyBusy
		case len(problems) > 0:
			return nil, fmt.Errorf("hardware key: no PIV certificate found (%s)", strings.Join(problems, "; "))
		}
		return nil, errKeyGone("hardware key: no PIV certificate found")
	}
	return found, nil
}

// readerIdentities reads the certificates of `slots` from the card in
// `reader`.
func (s *pivStore) readerIdentities(client *pcscClient, reader string, slots []byte) ([]*keyIdentity, error) {
	card, err := connectShared(client, reader)
	if err != nil {
		return nil, err
	}
	defer card.disconnect()
	if err := card.begin(); err != nil {
		return nil, err
	}
	defer card.end()
	piv := &pivCard{t: card}
	if err := piv.selectApp(); err != nil {
		return nil, err
	}
	var found []*keyIdentity
	for _, slot := range slots {
		cert, err := piv.certificate(slot)
		if err != nil {
			continue
		}
		alg, size, err := pivAlgorithm(cert)
		if err != nil {
			logf("Warning", "%s: hardware key: slot %02x on %s: %v", corpLabel, slot, reader, err)
			continue
		}
		touch := piv.touchPolicy(slot)
		found = append(found, &keyIdentity{
			cert:   cert,
			where:  fmt.Sprintf("PIV slot %02x on %s", slot, reader),
			touch:  touch != pivTouchNever,
			handle: &pivHandle{reader: reader, slot: slot, alg: alg, size: size},
		})
	}
	return found, nil
}

// caCertificates reads the CA certificates the key holds in its other
// slots (9c, 9d, 9e, the retired 82..95): one may be the intermediate CA
// that issued the login certificate, put there for a server that holds
// only the root. GET DATA only: no PIN, no touch, nothing written.
func (s *pivStore) caCertificates(id *keyIdentity) ([]*x509.Certificate, error) {
	handle, ok := id.handle.(*pivHandle)
	if !ok {
		return nil, nil
	}
	client, err := pcscDial(s.socket)
	if err != nil {
		return nil, err
	}
	defer client.close()
	card, err := connectShared(client, handle.reader)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", handle.reader, err)
	}
	defer card.disconnect()
	if err := card.begin(); err != nil {
		return nil, err
	}
	defer card.end()
	piv := &pivCard{t: card}
	if err := piv.selectApp(); err != nil {
		return nil, err
	}
	slots := make([]int, 0, len(pivCertObjects))
	for slot := range pivCertObjects {
		if slot != handle.slot {
			slots = append(slots, int(slot))
		}
	}
	sort.Ints(slots)
	var cas []*x509.Certificate
	for _, slot := range slots {
		cert, err := piv.certificate(byte(slot))
		if err != nil || !cert.IsCA {
			continue
		}
		logf("Info", "%s: hardware key: CA %s in PIV slot %02x", corpLabel, describeName(cert.Subject.CommonName, cert.Subject.String()), slot)
		cas = append(cas, cert)
	}
	return cas, nil
}

// errKeyBusy: another program has the reader to itself. GnuPG's scdaemon
// does that with a YubiKey (its OpenPGP application) unless told
// pcsc-shared.
var errKeyBusy = errors.New("hardware key: another program holds the key (GnuPG's scdaemon? gpgconf --kill scdaemon, or pcsc-shared in scdaemon.conf)")

// connectShared connects to the card in `reader`, waiting a little for a
// program that holds it for a moment.
func connectShared(client *pcscClient, reader string) (*pcscCard, error) {
	for attempt := 0; ; attempt++ {
		card, err := client.connect(reader)
		if err == nil || !errors.Is(err, pcscError(pcscSharingViolated)) || attempt == 4 {
			return card, err
		}
		time.Sleep(300 * time.Millisecond)
	}
}

// session runs `fn` on the identity's card in one transaction, the PIV
// application selected and the PIN verified.
func (s *pivStore) session(id *keyIdentity, pin string, fn func(*pivCard) error) error {
	handle, ok := id.handle.(*pivHandle)
	if !ok {
		return errors.New("hardware key: not a PIV identity")
	}
	client, err := pcscDial(s.socket)
	if err != nil {
		return err
	}
	defer client.close()
	card, err := connectShared(client, handle.reader)
	if errors.Is(err, pcscError(pcscSharingViolated)) {
		return errKeyBusy
	}
	if err != nil {
		return fmt.Errorf("hardware key: %s: %w", handle.reader, err)
	}
	defer card.disconnect()
	if err := card.begin(); err != nil {
		return fmt.Errorf("hardware key: %w", err)
	}
	defer card.end()
	piv := &pivCard{t: card}
	if err := piv.selectApp(); err != nil {
		return fmt.Errorf("hardware key: %w", err)
	}
	if err := piv.verify(pin); err != nil {
		return err
	}
	if fn == nil {
		return nil
	}
	return fn(piv)
}

func (s *pivStore) verifyPIN(id *keyIdentity, pin string) error {
	return s.session(id, pin, nil)
}

func (s *pivStore) sign(id *keyIdentity, req *signRequest, pin string) ([]byte, error) {
	handle, ok := id.handle.(*pivHandle)
	if !ok {
		return nil, errors.New("hardware key: not a PIV identity")
	}
	input, err := pivSignInput(req, handle.alg, handle.size)
	if err != nil {
		return nil, err
	}
	var signature []byte
	err = s.session(id, pin, func(piv *pivCard) error {
		var err error
		signature, err = piv.sign(handle.slot, handle.alg, input)
		return err
	})
	return signature, err
}
