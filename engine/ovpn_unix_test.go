//go:build !windows

package main

import (
	"errors"
	"net"
	"runtime"
	"syscall"
	"testing"
	"time"
)

func socketBuffers(t *testing.T, fd int) (rcv, snd int) {
	t.Helper()
	rcv, err := syscall.GetsockoptInt(fd, syscall.SOL_SOCKET, syscall.SO_RCVBUF)
	if err != nil {
		t.Fatal(err)
	}
	snd, err = syscall.GetsockoptInt(fd, syscall.SOL_SOCKET, syscall.SO_SNDBUF)
	if err != nil {
		t.Fatal(err)
	}
	return rcv, snd
}

// Both ends of the packet socket get packetSocketBuffer, not the system's
// default (4 KiB on macOS: two packets).
func TestPacketSocketBuffers(t *testing.T) {
	channel, err := openPackets()
	if err != nil {
		t.Fatal(err)
	}
	defer channel.conn.Close()
	defer channel.release()

	raw, err := channel.conn.(*net.UnixConn).SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var oursRcv, oursSnd int
	if err := raw.Control(func(fd uintptr) { oursRcv, oursSnd = socketBuffers(t, int(fd)) }); err != nil {
		t.Fatal(err)
	}
	theirsRcv, theirsSnd := socketBuffers(t, int(channel.theirs.Fd()))
	t.Logf("ours rcv=%d snd=%d, theirs rcv=%d snd=%d", oursRcv, oursSnd, theirsRcv, theirsSnd)
	// Linux caps the value at net.core.rmem_max/wmem_max for a process
	// without CAP_NET_ADMIN; macOS sets it as asked.
	if runtime.GOOS == "darwin" {
		for _, got := range []int{oursRcv, oursSnd, theirsRcv, theirsSnd} {
			if got < packetSocketBuffer {
				t.Errorf("buffer %d, want at least %d", got, packetSocketBuffer)
			}
		}
	}
}

// fillPacketSocket writes to the engine's end until the child's end has no
// room left.
func fillPacketSocket(t *testing.T, conn ovpnPackets, packet []byte) int {
	t.Helper()
	for n := 0; ; n++ {
		if _, err := conn.Write(packet); err != nil {
			if !socketFull(err) {
				t.Fatalf("after %d packets: %v", n, err)
			}
			return n
		}
		if n > 1<<20 {
			t.Fatal("the socket never filled")
		}
	}
}

// A full socket (ENOBUFS on macOS) makes writePacket wait for room instead of
// dropping the packet.
func TestWritePacketWaitsForRoom(t *testing.T) {
	if runtime.GOOS != "darwin" {
		t.Skip("elsewhere a full datagram socket blocks the write (EAGAIN, Go's poller)")
	}
	channel, err := openPackets()
	if err != nil {
		t.Fatal(err)
	}
	defer channel.conn.Close()
	defer channel.release()

	packet := make([]byte, 1400)
	filled := fillPacketSocket(t, channel.conn, packet)
	if filled < 1000 {
		t.Errorf("the socket took only %d packets of %d bytes", filled, len(packet))
	}

	// The child reads one packet a little later.
	go func() {
		time.Sleep(2 * time.Millisecond)
		buf := make([]byte, 2048)
		_, _ = syscall.Read(int(channel.theirs.Fd()), buf)
	}()
	if err := writePacket(channel.conn, packet); err != nil {
		t.Fatalf("writePacket: %v", err)
	}
}

// A child that does not read cannot hold writePacket up for longer than
// packetWriteWait.
func TestWritePacketGivesUp(t *testing.T) {
	if runtime.GOOS != "darwin" {
		t.Skip("elsewhere a full datagram socket blocks the write (EAGAIN, Go's poller)")
	}
	channel, err := openPackets()
	if err != nil {
		t.Fatal(err)
	}
	defer channel.conn.Close()
	defer channel.release()

	packet := make([]byte, 1400)
	fillPacketSocket(t, channel.conn, packet)
	started := time.Now()
	err = writePacket(channel.conn, packet)
	took := time.Since(started)
	if !socketFull(err) {
		t.Fatalf("writePacket = %v, want a full socket", err)
	}
	if took < packetWriteWait || took > packetWriteWait+50*time.Millisecond {
		t.Errorf("gave up after %v, want about %v", took, packetWriteWait)
	}
}

// A closed socket ends writePacket at once.
func TestWritePacketClosed(t *testing.T) {
	channel, err := openPackets()
	if err != nil {
		t.Fatal(err)
	}
	channel.release()
	channel.conn.Close()
	if err := writePacket(channel.conn, make([]byte, 100)); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("writePacket = %v, want net.ErrClosed", err)
	}
}
