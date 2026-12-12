//go:build !windows

package main

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// A dynamic challenge ends the first OpenVPN 3 client. Only the second one
// requests a TOTP. Exercise the same pipes and process lifetime as the app.
func TestOVPNDynamicChallengeStartsNewClient(t *testing.T) {
	dir := t.TempDir()
	sidecar := filepath.Join(dir, "test-ovpn")
	script := `#!/bin/sh
read -r user
read -r password
read -r cookie
if [ "$user" != test ] || [ "$password" != ldap ]; then
    echo "error unexpected credentials"
elif [ -z "$cookie" ]; then
    echo "challenge CRV1:R:state:dGVzdA==:Code"
elif [ "$cookie" = "CRV1:R:state:dGVzdA==:Code" ]; then
    echo otp
    read -r code
    case "$code" in
        [0-9][0-9][0-9][0-9][0-9][0-9]) echo "error fixture received OTP" ;;
        *) echo "error unexpected OTP" ;;
    esac
else
    echo "error unexpected cookie"
fi
`
	if err := os.WriteFile(sidecar, []byte(script), 0700); err != nil {
		t.Fatal(err)
	}
	upstream, err := startOVPN(&OVPNConfig{
		Binary: sidecar, Profile: "client", Username: "test", Password: "ldap",
		OTPSecret: "JBSWY3DPEHPK3PXP", OTPMode: "challenge",
	}, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer upstream.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, err = upstream.DialTCP(ctx, "127.0.0.1", 80)
	if err == nil || !strings.Contains(err.Error(), "fixture received OTP") {
		t.Fatalf("challenge result: %v", err)
	}
}

// A session the server refused stays down until Reconnect, which starts a
// new one at once with the code typed for it.
func TestOVPNReconnectAfterRefusalTakesTheNewCode(t *testing.T) {
	dir := t.TempDir()
	sidecar := filepath.Join(dir, "test-ovpn")
	script := `#!/bin/sh
read -r user
read -r password
read -r cookie
echo otp
read -r code
echo "error refused $code"
`
	if err := os.WriteFile(sidecar, []byte(script), 0700); err != nil {
		t.Fatal(err)
	}
	upstream, err := startOVPN(&OVPNConfig{
		Binary: sidecar, Profile: "client", Username: "u", Password: "p", OTPCode: "111111", OTPMode: "code",
	}, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer upstream.Close()
	dial := func(want string) {
		t.Helper()
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		for {
			_, err := upstream.DialTCP(ctx, "127.0.0.1", 80)
			if err != nil && strings.Contains(err.Error(), want) {
				return
			}
			if ctx.Err() != nil {
				t.Fatalf("want %q, got %v", want, err)
			}
			time.Sleep(50 * time.Millisecond)
		}
	}
	dial("refused 111111")
	upstream.(reconnecter).Reconnect("222222")
	dial("refused 222222")
}
