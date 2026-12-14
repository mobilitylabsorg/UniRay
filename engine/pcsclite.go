//go:build !windows

package main

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"
)

// A client of pcscd (pcsc-lite, the smart card service of Linux) that speaks
// its socket protocol itself, as libpcsclite does: the engine is a static
// binary without cgo, and loading the system's libpcsclite into it is not an
// option. Only what the hardware key needs: the readers and their cards,
// connecting in shared mode, transactions and APDUs.
//
// Every message to pcscd is a header (the size of what follows and the
// command, two 32-bit words in host order) and the command's struct; pcscd
// answers with the same struct filled in, and for a transmit with the
// card's response after it. The structs are pcsc-lite's winscard_msg.h.

const (
	pcscCmdEstablishContext  = 0x01
	pcscCmdReleaseContext    = 0x02
	pcscCmdConnect           = 0x04
	pcscCmdDisconnect        = 0x06
	pcscCmdBeginTransaction  = 0x07
	pcscCmdEndTransaction    = 0x08
	pcscCmdTransmit          = 0x09
	pcscCmdVersion           = 0x11
	pcscCmdGetReadersState   = 0x12
	pcscCmdReadersStateSize  = 0x16
	pcscCmdReadersStateArray = 0x17

	pcscProtocolMajor = 4
	// The oldest minor version pcscd still takes (pcsc-lite 1.8.24 and
	// later speak 4:4 or newer); a newer pcscd that wants more says so,
	// and the client answers with its version (see pcscDial).
	pcscProtocolMinor = 4

	pcscMaxReaderName = 128
	pcscMaxATR        = 33
	// Up to protocol 4:5 the reader list is a fixed array of this many.
	pcscMaxReaders = 16
	// readerName, eventCounter, readerState, readerSharing, cardAtr (33,
	// padded to 36), cardAtrLength, cardProtocol.
	pcscReaderStateSize = pcscMaxReaderName + 4 + 4 + 4 + 36 + 4 + 4

	pcscScopeSystem     = 2
	pcscShareShared     = 2
	pcscProtocolT0      = 1
	pcscProtocolT1      = 2
	pcscLeaveCard       = 0
	pcscStatePresent    = 0x0004
	pcscMaxResponse     = 65538
	pcscSuccess         = 0
	pcscServiceStopped  = 0x8010001E
	pcscNoSmartcard     = 0x8010000C
	pcscRemovedCard     = 0x80100069
	pcscReaderUnavail   = 0x80100017
	pcscSharingViolated = 0x8010000B
)

// pcscSocket is where pcscd listens: PCSCLITE_CSOCK_NAME, as libpcsclite
// reads it, or its default.
func pcscSocket() string {
	if path := os.Getenv("PCSCLITE_CSOCK_NAME"); path != "" {
		return path
	}
	return "/run/pcscd/pcscd.comm"
}

// pcscError is a PC/SC return code other than success.
type pcscError uint32

func (e pcscError) Error() string {
	switch uint32(e) {
	case pcscNoSmartcard, pcscRemovedCard:
		return "no card in the reader"
	case pcscReaderUnavail:
		return "the reader is gone"
	case pcscSharingViolated:
		return "another program holds the card"
	case pcscServiceStopped:
		return "pcscd refused this client"
	}
	return fmt.Sprintf("PC/SC error 0x%08X", uint32(e))
}

// pcscClient is one connection to pcscd, with one context on it.
type pcscClient struct {
	mu      sync.Mutex
	conn    net.Conn
	minor   int32
	context uint32
}

// pcscReader is a reader pcscd knows, and whether a card is in it.
type pcscReader struct {
	name    string
	present bool
}

// pcscDial connects to pcscd at `path`, agrees on the protocol version and
// establishes a context.
func pcscDial(path string) (*pcscClient, error) {
	conn, err := net.DialTimeout("unix", path, 5*time.Second)
	if err != nil {
		return nil, fmt.Errorf("cannot reach pcscd (%s): %w; is the pcscd service running?", path, err)
	}
	c := &pcscClient{conn: conn}
	minor := int32(pcscProtocolMinor)
	for attempt := 0; ; attempt++ {
		reply, err := c.call(pcscCmdVersion, pcscWords(uint32(pcscProtocolMajor), uint32(minor), 0), 12)
		if err != nil {
			conn.Close()
			return nil, fmt.Errorf("pcscd: %w", err)
		}
		major, theirs, rv := int32(binary.NativeEndian.Uint32(reply)), int32(binary.NativeEndian.Uint32(reply[4:])), binary.NativeEndian.Uint32(reply[8:])
		if rv == pcscSuccess {
			c.minor = minor
			break
		}
		// pcscd wants another version of the same protocol: as libpcsclite
		// does, ask again with that one, on the same connection.
		if rv == pcscServiceStopped && major == pcscProtocolMajor && theirs >= pcscProtocolMinor && theirs != minor && attempt == 0 {
			minor = theirs
			continue
		}
		conn.Close()
		return nil, fmt.Errorf("pcscd speaks protocol %d:%d, not %d:%d", major, theirs, pcscProtocolMajor, minor)
	}
	reply, err := c.call(pcscCmdEstablishContext, pcscWords(pcscScopeSystem, 0, 0), 12)
	if err != nil {
		conn.Close()
		return nil, fmt.Errorf("pcscd: %w", err)
	}
	if rv := binary.NativeEndian.Uint32(reply[8:]); rv != pcscSuccess {
		conn.Close()
		return nil, fmt.Errorf("pcscd: %w", pcscError(rv))
	}
	c.context = binary.NativeEndian.Uint32(reply[4:])
	return c, nil
}

func pcscWords(words ...uint32) []byte {
	out := make([]byte, 4*len(words))
	for i, word := range words {
		binary.NativeEndian.PutUint32(out[4*i:], word)
	}
	return out
}

// call sends a command and reads `size` bytes back.
func (c *pcscClient) call(command uint32, body []byte, size int) ([]byte, error) {
	if err := c.send(command, body); err != nil {
		return nil, err
	}
	return c.receive(size)
}

func (c *pcscClient) send(command uint32, body []byte, extra ...[]byte) error {
	message := append(pcscWords(uint32(len(body)), command), body...)
	for _, part := range extra {
		message = append(message, part...)
	}
	c.conn.SetDeadline(time.Now().Add(pcscTimeout))
	_, err := c.conn.Write(message)
	return err
}

func (c *pcscClient) receive(size int) ([]byte, error) {
	c.conn.SetDeadline(time.Now().Add(pcscTimeout))
	reply := make([]byte, size)
	if _, err := io.ReadFull(c.conn, reply); err != nil {
		return nil, err
	}
	return reply, nil
}

// How long one exchange with pcscd may take: a signature waits for the
// key's touch (YubiKey: 15 s) inside one transmit.
const pcscTimeout = 60 * time.Second

// readers lists the readers pcscd knows.
func (c *pcscClient) readers() ([]pcscReader, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	count := pcscMaxReaders
	command := uint32(pcscCmdGetReadersState)
	if c.minor >= 6 {
		reply, err := c.call(pcscCmdReadersStateSize, nil, 4)
		if err != nil {
			return nil, err
		}
		count = int(int32(binary.NativeEndian.Uint32(reply)))
		if count < 0 || count > 4096 {
			return nil, fmt.Errorf("pcscd reports %d readers", count)
		}
		command = pcscCmdReadersStateArray
	}
	reply, err := c.call(command, nil, count*pcscReaderStateSize)
	if err != nil {
		return nil, err
	}
	var readers []pcscReader
	for i := 0; i < count; i++ {
		state := reply[i*pcscReaderStateSize : (i+1)*pcscReaderStateSize]
		name := string(state[:pcscMaxReaderName])
		if end := strings.IndexByte(name, 0); end >= 0 {
			name = name[:end]
		}
		if name == "" {
			continue
		}
		flags := binary.NativeEndian.Uint32(state[pcscMaxReaderName+4:])
		readers = append(readers, pcscReader{name: name, present: flags&pcscStatePresent != 0})
	}
	return readers, nil
}

// pcscCard is a card connected in shared mode.
type pcscCard struct {
	client   *pcscClient
	handle   int32
	protocol uint32
}

func (c *pcscClient) connect(reader string) (*pcscCard, error) {
	if len(reader) >= pcscMaxReaderName {
		return nil, errors.New("the reader's name is too long")
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	body := pcscWords(c.context)
	name := make([]byte, pcscMaxReaderName)
	copy(name, reader)
	body = append(body, name...)
	body = append(body, pcscWords(pcscShareShared, pcscProtocolT0|pcscProtocolT1, 0, 0, 0)...)
	reply, err := c.call(pcscCmdConnect, body, len(body))
	if err != nil {
		return nil, err
	}
	at := 4 + pcscMaxReaderName + 8
	handle := int32(binary.NativeEndian.Uint32(reply[at:]))
	protocol := binary.NativeEndian.Uint32(reply[at+4:])
	if rv := binary.NativeEndian.Uint32(reply[at+8:]); rv != pcscSuccess {
		return nil, pcscError(rv)
	}
	return &pcscCard{client: c, handle: handle, protocol: protocol}, nil
}

// simple sends a command of the form {hCard, words..., rv} and checks rv.
func (card *pcscCard) simple(command uint32, words ...uint32) error {
	card.client.mu.Lock()
	defer card.client.mu.Unlock()
	body := pcscWords(append(append([]uint32{uint32(card.handle)}, words...), 0)...)
	reply, err := card.client.call(command, body, len(body))
	if err != nil {
		return err
	}
	if rv := binary.NativeEndian.Uint32(reply[len(reply)-4:]); rv != pcscSuccess {
		return pcscError(rv)
	}
	return nil
}

func (card *pcscCard) begin() error { return card.simple(pcscCmdBeginTransaction) }

func (card *pcscCard) end() error { return card.simple(pcscCmdEndTransaction, pcscLeaveCard) }

func (card *pcscCard) disconnect() error { return card.simple(pcscCmdDisconnect, pcscLeaveCard) }

// transmit sends one APDU and returns the card's response with its status.
func (card *pcscCard) transmit(apdu []byte) ([]byte, error) {
	card.client.mu.Lock()
	defer card.client.mu.Unlock()
	// SCARD_IO_REQUEST is two unsigned longs: its size is the platform's.
	pciLength := uint32(2 * (strconv.IntSize / 8))
	body := pcscWords(uint32(card.handle), card.protocol, pciLength, uint32(len(apdu)), card.protocol, pciLength, pcscMaxResponse, 0)
	if err := card.client.send(pcscCmdTransmit, body, apdu); err != nil {
		return nil, err
	}
	reply, err := card.client.receive(len(body))
	if err != nil {
		return nil, err
	}
	if rv := binary.NativeEndian.Uint32(reply[28:]); rv != pcscSuccess {
		return nil, pcscError(rv)
	}
	size := binary.NativeEndian.Uint32(reply[24:])
	if size > pcscMaxResponse {
		return nil, fmt.Errorf("pcscd returned %d bytes", size)
	}
	return card.client.receive(int(size))
}

func (c *pcscClient) close() {
	c.mu.Lock()
	defer c.mu.Unlock()
	if body := pcscWords(c.context, 0); c.send(pcscCmdReleaseContext, body) == nil {
		_, _ = c.receive(len(body))
	}
	c.conn.Close()
}
