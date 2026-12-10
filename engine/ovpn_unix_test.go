//go:build darwin

package main

import (
	"net"
	"syscall"
	"testing"
)

// The packet socket holds a burst, not macOS's two-packet default.
func TestPacketSocketBuffers(t *testing.T) {
	channel, err := openPackets()
	if err != nil {
		t.Fatal(err)
	}
	defer channel.conn.Close()
	defer channel.release()
	for name, fd := range map[string]int{"ours": fdOf(t, channel), "theirs": int(channel.theirs.Fd())} {
		for _, option := range []int{syscall.SO_RCVBUF, syscall.SO_SNDBUF} {
			size, err := syscall.GetsockoptInt(fd, syscall.SOL_SOCKET, option)
			if err != nil {
				t.Fatal(err)
			}
			if size < ovpnPacketBuffer {
				t.Errorf("%s: option %d is %d bytes, want %d", name, option, size, ovpnPacketBuffer)
			}
		}
	}
}

func fdOf(t *testing.T, channel *ovpnChannel) int {
	raw, err := channel.conn.(*net.UnixConn).SyscallConn()
	if err != nil {
		t.Fatal(err)
	}
	var fd int
	if err := raw.Control(func(f uintptr) { fd = int(f) }); err != nil {
		t.Fatal(err)
	}
	return fd
}
