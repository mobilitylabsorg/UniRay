package main

import (
	"crypto/hmac"
	"crypto/sha1"
	"crypto/sha256"
	"crypto/sha512"
	"encoding/base32"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"hash"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
)

// otpSource gives the one-time code for each login: "" when stop closed
// first, an error when there is no code to give.
type otpSource interface {
	login(stop <-chan struct{}) (string, error)
}

// typedCode is the one code the user typed for this run: a server takes
// each code once, so a second login has none.
type typedCode struct {
	mu   sync.Mutex
	code string
}

// set gives it a new code, typed for a reconnect.
func (c *typedCode) set(code string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.code = code
}

func (c *typedCode) login(<-chan struct{}) (string, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	code := c.code
	if code == "" {
		return "", errors.New("the server asks for a new one-time code: connect again and enter it")
	}
	c.code = ""
	return code, nil
}

func (t *totp) login(stop <-chan struct{}) (string, error) {
	return t.next(stop), nil
}

// totp is a time-based one-time password generator (RFC 6238), from a
// base32 key or an otpauth:// URI as authenticator apps export them.
type totp struct {
	key    []byte
	digits int
	period int64
	hash   func() hash.Hash

	mu       sync.Mutex
	lastStep int64
	// Where the last period used is kept between engine runs: connecting
	// again (another network switched, the VPN turned on) starts a new engine
	// within the same period, and a server takes each code once.
	stateFile string
}

// remember keeps the periods used in dir, under a name derived from the key.
func (t *totp) remember(dir string) {
	sum := sha256.Sum256(t.key)
	t.stateFile = filepath.Join(dir, "otp-"+hex.EncodeToString(sum[:8])+".step")
}

func parseTOTP(secret string) (*totp, error) {
	t := &totp{digits: 6, period: 30, hash: sha1.New}
	key := secret
	if strings.HasPrefix(strings.ToLower(strings.TrimSpace(secret)), "otpauth://") {
		uri, err := url.Parse(strings.TrimSpace(secret))
		if err != nil {
			return nil, fmt.Errorf("the OTP link: %w", err)
		}
		query := uri.Query()
		key = query.Get("secret")
		if digits := query.Get("digits"); digits != "" {
			if t.digits, err = strconv.Atoi(digits); err != nil || t.digits < 6 || t.digits > 10 {
				return nil, errors.New("the OTP link has bad digits")
			}
		}
		if period := query.Get("period"); period != "" {
			if t.period, err = strconv.ParseInt(period, 10, 64); err != nil || t.period < 1 {
				return nil, errors.New("the OTP link has a bad period")
			}
		}
		switch strings.ToUpper(query.Get("algorithm")) {
		case "", "SHA1":
		case "SHA256":
			t.hash = sha256.New
		case "SHA512":
			t.hash = sha512.New
		default:
			return nil, errors.New("the OTP link has an unknown algorithm")
		}
	}
	clean := strings.ToUpper(strings.NewReplacer(" ", "", "-", "", "=", "").Replace(key))
	decoded, err := base32.StdEncoding.WithPadding(base32.NoPadding).DecodeString(clean)
	if err != nil || len(decoded) == 0 {
		return nil, errors.New("the OTP key is not base32")
	}
	t.key = decoded
	return t, nil
}

func (t *totp) at(step int64) string {
	mac := hmac.New(t.hash, t.key)
	var counter [8]byte
	binary.BigEndian.PutUint64(counter[:], uint64(step))
	mac.Write(counter[:])
	sum := mac.Sum(nil)
	offset := sum[len(sum)-1] & 0x0f
	value := int64(binary.BigEndian.Uint32(sum[offset:offset+4]) & 0x7fffffff)
	mod := int64(1)
	for i := 0; i < t.digits; i++ {
		mod *= 10
	}
	return fmt.Sprintf("%0*d", t.digits, value%mod)
}

// next is the code for a new login. A server takes each code once, so a
// login in the same period as the last one waits for the next code.
func (t *totp) next(stop <-chan struct{}) string {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.stateFile != "" {
		if data, err := os.ReadFile(t.stateFile); err == nil {
			if last, err := strconv.ParseInt(strings.TrimSpace(string(data)), 10, 64); err == nil && last > t.lastStep {
				t.lastStep = last
			}
		}
	}
	step := time.Now().Unix() / t.period
	if step <= t.lastStep {
		wait := time.Until(time.Unix((step+1)*t.period, 0))
		logf("Info", "%s: waiting %v for a new one-time code", corpLabel, wait.Round(time.Second))
		select {
		case <-stop:
			return ""
		case <-time.After(wait):
		}
		step = time.Now().Unix() / t.period
	}
	t.lastStep = step
	if t.stateFile != "" {
		_ = os.WriteFile(t.stateFile, []byte(strconv.FormatInt(step, 10)), 0o600)
	}
	return t.at(step)
}
