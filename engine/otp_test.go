package main

import "testing"

// RFC 6238's test vectors (SHA-1, 8 digits), with its 20-byte ASCII key in base32.
func TestTOTPVectors(t *testing.T) {
	otp, err := parseTOTP("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8")
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range []struct {
		time int64
		code string
	}{{59, "94287082"}, {1111111109, "07081804"}, {1234567890, "89005924"}, {2000000000, "69279037"}} {
		if got := otp.at(c.time / 30); got != c.code {
			t.Errorf("at %d: %s, want %s", c.time, got, c.code)
		}
	}
}

func TestTOTPKeyForms(t *testing.T) {
	for _, secret := range []string{"gezd gnbv gy3t qojq", "GEZDGNBVGY3TQOJQ", "GEZDGNBVGY3TQOJQ===="} {
		otp, err := parseTOTP(secret)
		if err != nil || otp.digits != 6 || otp.period != 30 {
			t.Errorf("%q: %v", secret, err)
		}
	}
	if _, err := parseTOTP("not base32!"); err == nil {
		t.Error("a bad key was taken")
	}
}
