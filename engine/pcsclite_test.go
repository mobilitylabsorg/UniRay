//go:build linux && !android

package main

import (
	"crypto/ecdsa"
	"crypto/x509"
	"encoding/binary"
	"encoding/pem"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

// fakePCSCD speaks pcscd's side of the socket protocol for one reader with
// a fakePIV card in it.
type fakePCSCD struct {
	t *testing.T
	// The protocol minor version it speaks, and whether it takes an older
	// client (pcsc-lite 2.5 takes 4:4 and up).
	minor    uint32
	backward bool
	reader   string
	card     *fakePIV
	// Another program has the reader to itself.
	busy bool
	// The card is out of the reader.
	removed bool

	mu         sync.Mutex
	versions   []uint32
	inTx       bool
	connected  int
	transmits  int
	stateCalls []uint32
}

func (f *fakePCSCD) serve(listener net.Listener) {
	for {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		go f.session(conn)
	}
}

func (f *fakePCSCD) session(conn net.Conn) {
	defer conn.Close()
	order := binary.NativeEndian
	word := func(b []byte, i int) uint32 { return order.Uint32(b[4*i:]) }
	put := func(b []byte, i int, v uint32) { order.PutUint32(b[4*i:], v) }
	clientMinor := uint32(0)
	for {
		header := make([]byte, 8)
		if _, err := io.ReadFull(conn, header); err != nil {
			return
		}
		size, command := order.Uint32(header), order.Uint32(header[4:])
		body := make([]byte, size)
		if _, err := io.ReadFull(conn, body); err != nil {
			return
		}
		f.mu.Lock()
		switch command {
		case pcscCmdVersion:
			major, minor := word(body, 0), word(body, 1)
			f.versions = append(f.versions, minor)
			put(body, 2, 0)
			if major != pcscProtocolMajor || (minor != f.minor && !(f.backward && minor >= 4 && minor < f.minor)) {
				put(body, 2, pcscServiceStopped)
			} else {
				clientMinor = minor
			}
			put(body, 0, pcscProtocolMajor)
			put(body, 1, f.minor)
			conn.Write(body)
		case pcscCmdEstablishContext:
			put(body, 1, 0x1234)
			conn.Write(body)
		case pcscCmdReleaseContext:
			conn.Write(body)
		case pcscCmdGetReadersState, pcscCmdReadersStateArray:
			f.stateCalls = append(f.stateCalls, command)
			count := pcscMaxReaders
			if command == pcscCmdReadersStateArray {
				count = 3
			} else if clientMinor >= 6 {
				f.t.Error("the old reader list asked with protocol 4:6")
			}
			states := make([]byte, count*pcscReaderStateSize)
			copy(states, "Empty Reader 00 00")
			order.PutUint32(states[pcscMaxReaderName+4:], 0x0002) // absent
			second := states[pcscReaderStateSize:]
			copy(second, f.reader)
			if f.removed {
				order.PutUint32(second[pcscMaxReaderName+4:], 0x0002)
			} else {
				order.PutUint32(second[pcscMaxReaderName+4:], 0x0004|0x0010|0x0020)
			}
			conn.Write(states)
		case pcscCmdReadersStateSize:
			if clientMinor < 6 {
				f.t.Error("the reader count asked below protocol 4:6")
			}
			reply := make([]byte, 4)
			order.PutUint32(reply, 3)
			conn.Write(reply)
		case pcscCmdConnect:
			name := string(body[4 : 4+pcscMaxReaderName])
			at := 4 + pcscMaxReaderName
			if word(body, 0) != 0x1234 || name[:len(f.reader)] != f.reader || name[len(f.reader)] != 0 || order.Uint32(body[at:]) != pcscShareShared {
				order.PutUint32(body[at+16:], pcscReaderUnavail)
			} else if f.busy {
				order.PutUint32(body[at+16:], pcscSharingViolated)
			} else {
				f.connected++
				order.PutUint32(body[at+8:], 7)
				order.PutUint32(body[at+12:], pcscProtocolT1)
			}
			conn.Write(body)
		case pcscCmdBeginTransaction:
			f.inTx = true
			conn.Write(body)
		case pcscCmdEndTransaction, pcscCmdDisconnect:
			f.inTx = false
			conn.Write(body)
		case pcscCmdTransmit:
			apdu := make([]byte, word(body, 3))
			io.ReadFull(conn, apdu)
			if !f.inTx {
				f.t.Error("an APDU outside a transaction")
			}
			f.transmits++
			response, _ := f.card.transmit(apdu)
			put(body, 6, uint32(len(response)))
			conn.Write(append(body, response...))
		default:
			f.t.Errorf("unexpected pcscd command %#x", command)
			f.mu.Unlock()
			return
		}
		f.mu.Unlock()
	}
}

func startFakePCSCD(t *testing.T, minor uint32, backward bool) (*fakePCSCD, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "pcscd.comm")
	listener, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	server := &fakePCSCD{t: t, minor: minor, backward: backward, reader: "Yubico YubiKey OTP+FIDO+CCID 00 00", card: newFakePIV()}
	go server.serve(listener)
	return server, path
}

// pcsc-lite 2.5 takes the 4:4 client as it is; 2.0-2.4 want 4:5 and say so;
// a newer one that wanted 4:6 lists its readers another way.
func TestPCSCAgreesOnTheProtocol(t *testing.T) {
	for _, c := range []struct {
		minor    uint32
		backward bool
		versions []uint32
		state    uint32
	}{
		{6, true, []uint32{4}, pcscCmdGetReadersState},
		{5, false, []uint32{4, 5}, pcscCmdGetReadersState},
		{4, false, []uint32{4}, pcscCmdGetReadersState},
		{6, false, []uint32{4, 6}, pcscCmdReadersStateArray},
	} {
		server, path := startFakePCSCD(t, c.minor, c.backward)
		client, err := pcscDial(path)
		if err != nil {
			t.Fatalf("server 4:%d: %v", c.minor, err)
		}
		readers, err := client.readers()
		client.close()
		if err != nil {
			t.Fatal(err)
		}
		if len(readers) != 2 || readers[0].present || !readers[1].present || readers[1].name != server.reader {
			t.Fatalf("server 4:%d: readers %+v", c.minor, readers)
		}
		server.mu.Lock()
		if len(server.versions) != len(c.versions) || server.versions[len(server.versions)-1] != c.versions[len(c.versions)-1] {
			t.Errorf("server 4:%d: versions asked %v, want %v", c.minor, server.versions, c.versions)
		}
		if server.stateCalls[0] != c.state {
			t.Errorf("server 4:%d: reader list by %#x, want %#x", c.minor, server.stateCalls[0], c.state)
		}
		server.mu.Unlock()
	}
	if _, err := pcscDial(filepath.Join(t.TempDir(), "none")); err == nil {
		t.Fatal("no pcscd, no error")
	}
}

// The Linux store end to end over pcscd: the certificate in slot 9a, the
// PIN checked before the handshake, an ECDSA signature that verifies; a
// wrong PIN says how many attempts are left.
func TestPIVStoreOverPCSC(t *testing.T) {
	server, path := startFakePCSCD(t, 6, true)
	key := ecKey(t)
	cert := testCert(t, "kirill", key, nil, nil, false)
	server.card.certs[0x9A], server.card.keys[0x9A] = cert.Raw, key
	server.card.touch[0x9A] = byte(pivTouchAlways)
	store := &pivStore{socket: path}

	ids, err := store.identities(0)
	if err != nil {
		t.Fatal(err)
	}
	if len(ids) != 1 || ids[0].cert.Subject.CommonName != "kirill" || !ids[0].touch {
		t.Fatalf("identities %+v", ids)
	}
	if ids[0].where != "PIV slot 9a on "+server.reader {
		t.Fatalf("where: %s", ids[0].where)
	}
	if ids, err := store.identities(0x9C); err == nil {
		t.Fatalf("slot 9c (empty) gave %d identities", len(ids))
	}

	var refused *pinError
	if err := store.verifyPIN(ids[0], "654321"); !errors.As(err, &refused) || refused.left != 2 {
		t.Fatalf("wrong PIN: %v", err)
	}
	if err := store.verifyPIN(ids[0], "123456"); err != nil {
		t.Fatalf("right PIN: %v", err)
	}
	req, _ := parseSignRequest("ECDSA", "SHA256", "", []byte("transcript"))
	signature, err := store.sign(ids[0], req, "123456")
	if err != nil {
		t.Fatal(err)
	}
	if !ecdsa.VerifyASN1(&key.PublicKey, req.digest, signature) {
		t.Fatal("the signature does not verify")
	}

	// GnuPG's scdaemon holding the YubiKey: said so, not "no key".
	server.mu.Lock()
	server.busy = true
	server.mu.Unlock()
	if _, err := store.identities(0); !errors.Is(err, errKeyBusy) {
		t.Fatalf("a busy reader: %v", err)
	}
	if _, err := store.sign(ids[0], req, "123456"); !errors.Is(err, errKeyBusy) {
		t.Fatalf("a busy reader at signing: %v", err)
	}
}

// The CAs on the key: the intermediate in a retired slot is found, the
// other slots' end-entity certificates and the login slot are not CAs.
func TestPIVStoreFindsTheCAOnTheKey(t *testing.T) {
	server, path := startFakePCSCD(t, 6, true)
	rootKey, interKey, key := ecKey(t), ecKey(t), ecKey(t)
	root := testCert(t, "zb-root-ca", rootKey, nil, nil, true)
	inter := testCert(t, "zb-admin-dev-ca", interKey, root, rootKey, true)
	leaf := testCert(t, "kirill", key, inter, interKey, false)
	server.card.certs[0x9A], server.card.keys[0x9A] = leaf.Raw, key
	server.card.certs[0x9C] = testCert(t, "signing", ecKey(t), inter, interKey, false).Raw
	server.card.certs[0x82] = inter.Raw
	store := &pivStore{socket: path}
	ids, err := store.identities(0x9A)
	if err != nil || len(ids) != 1 {
		t.Fatalf("identities: %v", err)
	}
	cas, err := store.caCertificates(ids[0])
	if err != nil {
		t.Fatal(err)
	}
	if len(cas) != 1 || !cas[0].Equal(inter) {
		t.Fatalf("CAs on the key: %q", describeChain(cas))
	}
	if chain, _ := chainOf(leaf, append([]*x509.Certificate{root}, cas...)); describeChain(chain) != "zb-admin-dev-ca" {
		t.Fatalf("chain: %q", describeChain(chain))
	}
}

// A pcscd with a fake YubiKey for trying engine/e2e/ovpn_hardware_key.sh
// without a real key: it serves on UNIRAY_FAKE_PCSCD (a socket path) and
// writes the CAs that issued the card's certificate to UNIRAY_FAKE_PCSCD_CA,
// then serves until that file is removed (or five minutes). The PIN is
// 123456. With UNIRAY_FAKE_PCSCD_CA_ON_KEY=1 the card holds the
// intermediate CA too, in the retired slot 82 (for --chain key).
//
//	UNIRAY_FAKE_PCSCD=/tmp/fake.comm UNIRAY_FAKE_PCSCD_CA=/tmp/fake-ca.pem \
//	  go test -run ServeFakePCSCD -timeout 6m . &
//	PCSCLITE_CSOCK_NAME=/tmp/fake.comm CLIENT_CAS=/tmp/fake-ca.pem \
//	  bash e2e/ovpn_hardware_key.sh [--chain profile|key|server]
func TestServeFakePCSCD(t *testing.T) {
	path, caFile := os.Getenv("UNIRAY_FAKE_PCSCD"), os.Getenv("UNIRAY_FAKE_PCSCD_CA")
	if path == "" || caFile == "" {
		t.Skip("UNIRAY_FAKE_PCSCD and UNIRAY_FAKE_PCSCD_CA are not set")
	}
	os.Remove(path)
	listener, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	rootKey, interKey, key := ecKey(t), ecKey(t), ecKey(t)
	root := testCert(t, "fake-root-ca", rootKey, nil, nil, true)
	inter := testCert(t, "fake-admin-dev-ca", interKey, root, rootKey, true)
	user := testCert(t, "fake-user", key, inter, interKey, false)
	cas := append(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: root.Raw}), pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: inter.Raw})...)
	if err := os.WriteFile(caFile, cas, 0o644); err != nil {
		t.Fatal(err)
	}
	server := &fakePCSCD{t: t, minor: 6, backward: true, reader: "Yubico YubiKey OTP+FIDO+CCID 00 00", card: newFakePIV()}
	server.card.certs[0x9A], server.card.keys[0x9A] = user.Raw, key
	server.card.touch[0x9A] = byte(pivTouchAlways)
	if os.Getenv("UNIRAY_FAKE_PCSCD_CA_ON_KEY") == "1" {
		server.card.certs[0x82] = inter.Raw
	}
	go server.serve(listener)
	deadline := time.Now().Add(5 * time.Minute)
	for time.Now().Before(deadline) {
		if _, err := os.Stat(caFile); err != nil {
			break
		}
		time.Sleep(200 * time.Millisecond)
	}
	server.mu.Lock()
	t.Logf("served %d connections, %d APDUs; PIN tries left %d", server.connected, server.transmits, server.card.tries)
	server.mu.Unlock()
}
