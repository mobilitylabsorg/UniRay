//go:build !linux && !windows && !(darwin && cgo)

package main

import "errors"

// No way to a hardware key on this platform (or a macOS build without cgo,
// which Security.framework needs).
func platformKeyStore() (keyStore, error) {
	return nil, errors.New("hardware key: not supported in this build")
}
