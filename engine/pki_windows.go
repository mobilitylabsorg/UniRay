//go:build windows

package main

import (
	"crypto"
	"crypto/ecdsa"
	"crypto/x509"
	"errors"
	"fmt"
	"strings"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
)

// Windows: the certificates of smart cards that Certificate Propagation
// puts in the user's personal store (MY), and their keys through CNG: the
// built-in PIV minidriver behind the Smart Card Key Storage Provider. The
// PIN is given to the key as a property, so Windows shows no dialog.
func platformKeyStore() (keyStore, error) {
	return &cngStore{}, nil
}

var (
	crypt32                               = windows.NewLazySystemDLL("crypt32.dll")
	procCertGetCertificateContextProperty = crypt32.NewProc("CertGetCertificateContextProperty")
	ncrypt                                = windows.NewLazySystemDLL("ncrypt.dll")
	procNCryptSetProperty                 = ncrypt.NewProc("NCryptSetProperty")
	procNCryptSignHash                    = ncrypt.NewProc("NCryptSignHash")
	procNCryptFreeObject                  = ncrypt.NewProc("NCryptFreeObject")
)

const (
	certKeyProvInfoPropID = 2
	ncryptSilentFlag      = 0x40
	bcryptPadPKCS1        = 0x2
	bcryptPadPSS          = 0x8

	scardWrongCHV       = 0x8010006B
	scardCHVBlocked     = 0x8010006C
	scardNoSmartcard    = 0x8010000C
	scardRemovedCard    = 0x80100069
	scardCancelledUser  = 0x8010006E
	nteSilentContext    = 0x80090022
	nteNotSupported     = 0x80090029
	nteBadKeyset        = 0x80090016
	scardTimeout        = 0x8010000A
	scardNoReadersAvail = 0x8010002E
)

// cryptKeyProvInfo is CRYPT_KEY_PROV_INFO.
type cryptKeyProvInfo struct {
	containerName *uint16
	provName      *uint16
	provType      uint32
	flags         uint32
	provParams    uint32
	provParam     uintptr
	keySpec       uint32
}

type cngStore struct {
	mu    sync.Mutex
	store windows.Handle
}

// cngHandle is an identity's certificate in the open store.
type cngHandle struct {
	context *windows.CertContext
}

func (s *cngStore) open() (windows.Handle, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.store != 0 {
		return s.store, nil
	}
	name, _ := windows.UTF16PtrFromString("MY")
	store, err := windows.CertOpenStore(windows.CERT_STORE_PROV_SYSTEM, 0, 0,
		windows.CERT_SYSTEM_STORE_CURRENT_USER|windows.CERT_STORE_READONLY_FLAG, uintptr(unsafe.Pointer(name)))
	if err != nil {
		return 0, fmt.Errorf("hardware key: the personal certificate store: %w", err)
	}
	s.store = store
	return store, nil
}

func (s *cngStore) identities(slot byte) ([]*keyIdentity, error) {
	if slot != 0 {
		logf("Info", "%s: hardware key: the profile's pkcs11-id picks a slot on Linux only; here the certificate is chosen by the profile's CA", corpLabel)
	}
	store, err := s.open()
	if err != nil {
		return nil, err
	}
	var found []*keyIdentity
	var context *windows.CertContext
	for {
		context, err = windows.CertEnumCertificatesInStore(store, context)
		if err != nil || context == nil {
			break
		}
		provider, container, ok := keyProvider(context)
		if !ok || !strings.Contains(strings.ToLower(provider), "smart card") {
			continue
		}
		der := unsafe.Slice(context.EncodedCert, context.Length)
		cert, err := x509.ParseCertificate(append([]byte(nil), der...))
		if err != nil {
			continue
		}
		// Only a card that is in: the key opens without a dialog.
		key, free, err := acquireKey(context)
		if err != nil {
			continue
		}
		if free {
			procNCryptFreeObject.Call(uintptr(key))
		}
		found = append(found, &keyIdentity{
			cert:   cert,
			where:  fmt.Sprintf("smart card %s (%s)", container, provider),
			touch:  true,
			handle: &cngHandle{context: windows.CertDuplicateCertificateContext(context)},
		})
	}
	if len(found) == 0 {
		return nil, errors.New("hardware key: no smart card certificate in the personal store; plug the key in and wait for Windows to see it")
	}
	return found, nil
}

// keyProvider reads the provider and container of the certificate's key.
func keyProvider(context *windows.CertContext) (provider, container string, ok bool) {
	var size uint32
	r, _, _ := procCertGetCertificateContextProperty.Call(uintptr(unsafe.Pointer(context)), certKeyProvInfoPropID, 0, uintptr(unsafe.Pointer(&size)))
	if r == 0 || size < uint32(unsafe.Sizeof(cryptKeyProvInfo{})) {
		return "", "", false
	}
	buf := make([]byte, size)
	r, _, _ = procCertGetCertificateContextProperty.Call(uintptr(unsafe.Pointer(context)), certKeyProvInfoPropID, uintptr(unsafe.Pointer(&buf[0])), uintptr(unsafe.Pointer(&size)))
	if r == 0 {
		return "", "", false
	}
	info := (*cryptKeyProvInfo)(unsafe.Pointer(&buf[0]))
	return windows.UTF16PtrToString(info.provName), windows.UTF16PtrToString(info.containerName), true
}

// acquireKey opens the certificate's CNG key, silently.
func acquireKey(context *windows.CertContext) (windows.Handle, bool, error) {
	var key windows.Handle
	var spec uint32
	var free bool
	err := windows.CryptAcquireCertificatePrivateKey(context, windows.CRYPT_ACQUIRE_ONLY_NCRYPT_KEY_FLAG|windows.CRYPT_ACQUIRE_SILENT_FLAG, nil, &key, &spec, &free)
	if err != nil {
		return 0, false, err
	}
	if spec != windows.CERT_NCRYPT_KEY_SPEC {
		if free {
			procNCryptFreeObject.Call(uintptr(key))
		}
		return 0, false, errors.New("not a CNG key")
	}
	return key, free, nil
}

// Chain building without the network: AIA and URL fetches off.
const (
	certChainCacheOnlyURLRetrieval = 0x80000000
	certChainDisableAIA            = 0x00002000
)

// caCertificates asks Windows for the certificate's chain from its stores
// (the user's and the machine's intermediate and root stores, the smart
// card's propagated certificates): the intermediate CA, if someone
// imported it, without fetching anything.
func (s *cngStore) caCertificates(id *keyIdentity) ([]*x509.Certificate, error) {
	handle, ok := id.handle.(*cngHandle)
	if !ok {
		return nil, nil
	}
	para := windows.CertChainPara{Size: uint32(unsafe.Sizeof(windows.CertChainPara{}))}
	var chain *windows.CertChainContext
	if err := windows.CertGetCertificateChain(0, handle.context, nil, 0, &para,
		certChainCacheOnlyURLRetrieval|certChainDisableAIA, 0, &chain); err != nil {
		return nil, fmt.Errorf("the certificate's chain: %w", err)
	}
	defer windows.CertFreeCertificateChain(chain)
	if chain.ChainCount == 0 {
		return nil, nil
	}
	simple := unsafe.Slice(chain.Chains, chain.ChainCount)[0]
	var cas []*x509.Certificate
	for i, element := range unsafe.Slice(simple.Elements, simple.NumElements) {
		if i == 0 {
			continue // the certificate itself
		}
		context := element.CertContext
		der := unsafe.Slice(context.EncodedCert, context.Length)
		if cert, err := x509.ParseCertificate(append([]byte(nil), der...)); err == nil && cert.IsCA {
			cas = append(cas, cert)
		}
	}
	return cas, nil
}

// The PIN goes with the signature on Windows.
func (s *cngStore) verifyPIN(*keyIdentity, string) error { return nil }

func (s *cngStore) sign(id *keyIdentity, req *signRequest, pin string) ([]byte, error) {
	handle, ok := id.handle.(*cngHandle)
	if !ok {
		return nil, errors.New("hardware key: not a CNG identity")
	}
	key, free, err := acquireKey(handle.context)
	if err != nil {
		return nil, cngError("opening the key", err)
	}
	if free {
		defer procNCryptFreeObject.Call(uintptr(key))
	}

	input := req.digest
	var padding unsafe.Pointer
	var flags uintptr
	var algorithm *uint16
	if req.hash != 0 {
		name, ok := map[crypto.Hash]string{crypto.SHA1: "SHA1", crypto.SHA256: "SHA256", crypto.SHA384: "SHA384", crypto.SHA512: "SHA512"}[req.hash]
		if !ok && req.kind != sigECDSA {
			return nil, fmt.Errorf("hardware key: Windows cannot sign with %s", hashName(req.hash))
		}
		algorithm, _ = windows.UTF16PtrFromString(name)
	}
	switch req.kind {
	case sigECDSA:
		if public, ok := id.cert.PublicKey.(*ecdsa.PublicKey); ok {
			input = fitDigest(input, (public.Curve.Params().BitSize+7)/8)
		}
	case sigPKCS1:
		// Without a hash the data is the DigestInfo, signed as it is.
		info := struct{ algorithm *uint16 }{algorithm}
		padding, flags = unsafe.Pointer(&info), bcryptPadPKCS1
	case sigPSS:
		salt := req.saltLength
		if salt < 0 {
			return nil, errors.New("hardware key: Windows needs a fixed PSS salt length")
		}
		info := struct {
			algorithm *uint16
			salt      uint32
		}{algorithm, uint32(salt)}
		padding, flags = unsafe.Pointer(&info), bcryptPadPSS
	default:
		return nil, fmt.Errorf("hardware key: Windows cannot sign %s", req.algorithm)
	}

	silent := uintptr(ncryptSilentFlag)
	if pin != "" {
		property, _ := windows.UTF16PtrFromString("SmartCardPin")
		value, _ := windows.UTF16FromString(pin)
		r, _, _ := procNCryptSetProperty.Call(uintptr(key), uintptr(unsafe.Pointer(property)), uintptr(unsafe.Pointer(&value[0])), uintptr(len(value)*2), 0)
		clear(value)
		if status := uint32(r); status == nteNotSupported {
			// This key's provider takes no PIN this way: Windows asks.
			silent = 0
		} else if status != 0 {
			return nil, cngError("the PIN", windows.Errno(status))
		}
	}
	var size uint32
	r, _, _ := procNCryptSignHash.Call(uintptr(key), uintptr(padding), uintptr(unsafe.Pointer(&input[0])), uintptr(len(input)), 0, 0, uintptr(unsafe.Pointer(&size)), flags|silent)
	if status := uint32(r); status != 0 {
		return nil, cngError("signing", windows.Errno(status))
	}
	signature := make([]byte, size)
	r, _, _ = procNCryptSignHash.Call(uintptr(key), uintptr(padding), uintptr(unsafe.Pointer(&input[0])), uintptr(len(input)), uintptr(unsafe.Pointer(&signature[0])), uintptr(size), uintptr(unsafe.Pointer(&size)), flags|silent)
	if status := uint32(r); status != 0 {
		return nil, cngError("signing", windows.Errno(status))
	}
	signature = signature[:size]
	if req.kind == sigECDSA {
		// CNG gives r and s side by side; TLS carries them in DER.
		return ecdsaDER(signature)
	}
	return signature, nil
}

// cngError says what a CNG or smart card error means for the user.
func cngError(step string, err error) error {
	var code windows.Errno
	if !errors.As(err, &code) {
		return fmt.Errorf("hardware key: %s: %w", step, err)
	}
	switch uint32(code) {
	case scardWrongCHV:
		return &pinError{left: -1}
	case scardCHVBlocked:
		return &pinError{left: 0, blocked: true}
	case scardNoSmartcard, scardRemovedCard, nteBadKeyset, scardNoReadersAvail:
		return errors.New("hardware key: not found; plug it in")
	case scardCancelledUser:
		return errors.New("hardware key: cancelled")
	case scardTimeout:
		return errors.New("hardware key: no touch in time")
	case nteSilentContext:
		return errors.New("hardware key: Windows wanted to ask for something (the PIN?) in a dialog")
	}
	return fmt.Errorf("hardware key: %s: %w (0x%08X)", step, err, uint32(code))
}
