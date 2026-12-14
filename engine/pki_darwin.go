//go:build darwin && cgo

package main

/*
#cgo CFLAGS: -x objective-c
#cgo LDFLAGS: -framework Foundation -framework Security -framework LocalAuthentication
#import <Foundation/Foundation.h>
#import <LocalAuthentication/LocalAuthentication.h>
#import <Security/Security.h>
#include <stdlib.h>
#include <string.h>

// A certificate with its key on a CryptoTokenKit token (the built-in PIV
// driver makes one of a YubiKey).
typedef struct {
	CFDataRef cert;
	SecKeyRef key;
} uniray_identity;

// uniray_context: an authentication context that carries the PIN, so that
// the token takes it without asking in a dialog; NULL without a PIN or
// where the system does not take one this way (then it asks itself).
static LAContext *uniray_context(const char *pin) {
	if (pin == NULL || pin[0] == 0) return nil;
	LAContext *context = [[LAContext alloc] init];
	NSData *data = [NSData dataWithBytes:pin length:strlen(pin)];
	// LACredentialTypeSmartCardPIN (kLACredentialTypeSmartCardPIN, -3), by
	// value: older SDKs lack the name.
	if (![context setCredential:data type:(LACredentialType)-3]) {
		[context release];
		return nil;
	}
	return context;
}

// uniray_identities lists the token identities: their count, or a negative
// OSStatus (errSecItemNotFound: none). The caller releases cert and key.
static int uniray_identities(const char *pin, uniray_identity *out, int max) {
	@autoreleasepool {
		NSMutableDictionary *query = [NSMutableDictionary dictionary];
		query[(id)kSecClass] = (id)kSecClassIdentity;
		query[(id)kSecAttrAccessGroup] = (id)kSecAttrAccessGroupToken;
		query[(id)kSecReturnRef] = @YES;
		query[(id)kSecMatchLimit] = (id)kSecMatchLimitAll;
		LAContext *context = uniray_context(pin);
		if (context != nil) query[(id)kSecUseAuthenticationContext] = context;
		CFTypeRef result = NULL;
		OSStatus status = SecItemCopyMatching((CFDictionaryRef)query, &result);
		if (context != nil) [context release];
		if (status != errSecSuccess) return status < 0 ? status : -status;
		NSArray *items = CFGetTypeID(result) == CFArrayGetTypeID() ? (NSArray *)result : @[ (id)result ];
		int count = 0;
		for (id item in items) {
			if (count >= max) break;
			SecIdentityRef identity = (SecIdentityRef)item;
			SecCertificateRef cert = NULL;
			SecKeyRef key = NULL;
			if (SecIdentityCopyCertificate(identity, &cert) != errSecSuccess) continue;
			if (SecIdentityCopyPrivateKey(identity, &key) != errSecSuccess) {
				CFRelease(cert);
				continue;
			}
			out[count].cert = SecCertificateCopyData(cert);
			out[count].key = key;
			CFRelease(cert);
			count++;
		}
		CFRelease(result);
		return count;
	}
}

// uniray_ca_certificates: the CAs that may have issued `der`: the chain
// macOS builds for it from the keychains (nothing fetched from the
// network) and the certificates on the tokens. Up to `max` of them in out,
// the caller releases them; returns how many.
static int uniray_ca_certificates(const void *der, long length, CFDataRef *out, int max) {
	@autoreleasepool {
		int count = 0;
		CFDataRef data = CFDataCreate(NULL, der, length);
		SecCertificateRef leaf = SecCertificateCreateWithData(NULL, data);
		CFRelease(data);
		if (leaf != NULL) {
			SecPolicyRef policy = SecPolicyCreateBasicX509();
			SecTrustRef trust = NULL;
			if (SecTrustCreateWithCertificates(leaf, policy, &trust) == errSecSuccess) {
				SecTrustSetNetworkFetchAllowed(trust, false);
				// Untrusted is fine: the chain is built all the same.
				SecTrustEvaluateWithError(trust, NULL);
				CFIndex total = SecTrustGetCertificateCount(trust);
				for (CFIndex i = 1; i < total && count < max; i++) {
					SecCertificateRef cert = SecTrustGetCertificateAtIndex(trust, i);
					if (cert != NULL) out[count++] = SecCertificateCopyData(cert);
				}
				CFRelease(trust);
			}
			CFRelease(policy);
			CFRelease(leaf);
		}
		NSMutableDictionary *query = [NSMutableDictionary dictionary];
		query[(id)kSecClass] = (id)kSecClassCertificate;
		query[(id)kSecAttrAccessGroup] = (id)kSecAttrAccessGroupToken;
		query[(id)kSecReturnData] = @YES;
		query[(id)kSecMatchLimit] = (id)kSecMatchLimitAll;
		CFTypeRef result = NULL;
		if (SecItemCopyMatching((CFDictionaryRef)query, &result) == errSecSuccess) {
			NSArray *items = CFGetTypeID(result) == CFArrayGetTypeID() ? (NSArray *)result : @[ (id)result ];
			for (id item in items) {
				if (count >= max) break;
				out[count++] = (CFDataRef)CFRetain((CFTypeRef)item);
			}
			CFRelease(result);
		}
		return count;
	}
}

// The algorithms Go asks for (pki_darwin.go).
enum {
	UNIRAY_ECDSA = 1,
	UNIRAY_PKCS1_RAW = 2,
	UNIRAY_PKCS1_SHA1 = 3, UNIRAY_PKCS1_SHA224, UNIRAY_PKCS1_SHA256, UNIRAY_PKCS1_SHA384, UNIRAY_PKCS1_SHA512,
	UNIRAY_PSS_SHA1 = 10, UNIRAY_PSS_SHA224, UNIRAY_PSS_SHA256, UNIRAY_PSS_SHA384, UNIRAY_PSS_SHA512,
};

static SecKeyAlgorithm uniray_algorithm(int code) {
	switch (code) {
	case UNIRAY_ECDSA: return kSecKeyAlgorithmECDSASignatureDigestX962;
	case UNIRAY_PKCS1_RAW: return kSecKeyAlgorithmRSASignatureDigestPKCS1v15Raw;
	case UNIRAY_PKCS1_SHA1: return kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA1;
	case UNIRAY_PKCS1_SHA224: return kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA224;
	case UNIRAY_PKCS1_SHA256: return kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA256;
	case UNIRAY_PKCS1_SHA384: return kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA384;
	case UNIRAY_PKCS1_SHA512: return kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA512;
	case UNIRAY_PSS_SHA1: return kSecKeyAlgorithmRSASignatureDigestPSSSHA1;
	case UNIRAY_PSS_SHA224: return kSecKeyAlgorithmRSASignatureDigestPSSSHA224;
	case UNIRAY_PSS_SHA256: return kSecKeyAlgorithmRSASignatureDigestPSSSHA256;
	case UNIRAY_PSS_SHA384: return kSecKeyAlgorithmRSASignatureDigestPSSSHA384;
	case UNIRAY_PSS_SHA512: return kSecKeyAlgorithmRSASignatureDigestPSSSHA512;
	}
	return NULL;
}

// uniray_sign signs with `key`: the signature, or NULL with the error's
// domain ("CryptoTokenKit", NSOSStatusErrorDomain...), code and text in
// the buffers given.
static CFDataRef uniray_sign(SecKeyRef key, int code, const void *data, long length,
		long *error_code, char *error_domain, char *error_text, int text_size) {
	SecKeyAlgorithm algorithm = uniray_algorithm(code);
	if (algorithm == NULL || !SecKeyIsAlgorithmSupported(key, kSecKeyOperationTypeSign, algorithm)) {
		*error_code = 0;
		strlcpy(error_text, "the key does not sign this way", text_size);
		return NULL;
	}
	CFDataRef input = CFDataCreate(NULL, data, length);
	CFErrorRef error = NULL;
	CFDataRef signature = SecKeyCreateSignature(key, algorithm, input, &error);
	CFRelease(input);
	if (signature == NULL) {
		*error_code = error ? CFErrorGetCode(error) : 0;
		error_domain[0] = 0;
		error_text[0] = 0;
		if (error) {
			CFStringGetCString(CFErrorGetDomain(error), error_domain, 64, kCFStringEncodingUTF8);
			CFStringRef text = CFErrorCopyDescription(error);
			if (text) {
				CFStringGetCString(text, error_text, text_size, kCFStringEncodingUTF8);
				CFRelease(text);
			}
			CFRelease(error);
		}
	}
	return signature;
}
*/
import "C"

import (
	"bytes"
	"crypto"
	"crypto/ecdsa"
	"crypto/x509"
	"errors"
	"fmt"
	"unsafe"
)

// macOS: the identities of CryptoTokenKit tokens (the built-in PIV token
// driver makes one of a YubiKey or a PIV smart card), through
// Security.framework. The PIN goes to the token in an authentication
// context, so macOS asks nothing; where it cannot, macOS asks itself.
func platformKeyStore() (keyStore, error) {
	return &tokenStore{}, nil
}

type tokenStore struct{}

const (
	errSecItemNotFound = -25300
	errSecAuthFailed   = -25293
	errSecUserCanceled = -128
	// CryptoTokenKit's TKErrorCode.
	tkAuthenticationFailed = -5
	tkCanceledByUser       = -4
	tkObjectNotFound       = -6
	tkTokenNotFound        = -7
)

// query lists the token identities, the keys retained (release them).
func (s *tokenStore) query(pin string) ([]C.uniray_identity, error) {
	var cpin *C.char
	if pin != "" {
		cpin = C.CString(pin)
		defer func() {
			C.memset(unsafe.Pointer(cpin), 0, C.size_t(len(pin)))
			C.free(unsafe.Pointer(cpin))
		}()
	}
	out := make([]C.uniray_identity, 32)
	count := C.uniray_identities(cpin, &out[0], C.int(len(out)))
	switch {
	case count == errSecItemNotFound:
		return nil, errors.New("hardware key: not found; plug it in (macOS sees no token certificate)")
	case count < 0:
		return nil, fmt.Errorf("hardware key: the keychain: OSStatus %d", int(count))
	}
	return out[:count], nil
}

func releaseIdentities(items []C.uniray_identity) {
	for _, item := range items {
		C.CFRelease(C.CFTypeRef(item.cert))
		C.CFRelease(C.CFTypeRef(item.key))
	}
}

func certBytes(item C.uniray_identity) []byte {
	return C.GoBytes(unsafe.Pointer(C.CFDataGetBytePtr(item.cert)), C.int(C.CFDataGetLength(item.cert)))
}

func (s *tokenStore) identities(slot byte) ([]*keyIdentity, error) {
	if slot != 0 {
		logf("Info", "%s: hardware key: the profile's pkcs11-id picks a slot on Linux only; here the certificate is chosen by the profile's CA", corpLabel)
	}
	items, err := s.query("")
	if err != nil {
		return nil, err
	}
	defer releaseIdentities(items)
	var found []*keyIdentity
	for _, item := range items {
		cert, err := x509.ParseCertificate(certBytes(item))
		if err != nil {
			continue
		}
		found = append(found, &keyIdentity{cert: cert, where: "macOS token", touch: true})
	}
	if len(found) == 0 {
		return nil, errors.New("hardware key: not found; plug it in (macOS sees no token certificate)")
	}
	return found, nil
}

// caCertificates: the CAs macOS finds for the certificate (the chain from
// its keychains, the tokens' certificates), for the intermediate CA a
// server may not hold.
func (s *tokenStore) caCertificates(id *keyIdentity) ([]*x509.Certificate, error) {
	raw := id.cert.Raw
	out := make([]C.CFDataRef, 64)
	count := C.uniray_ca_certificates(unsafe.Pointer(&raw[0]), C.long(len(raw)), &out[0], C.int(len(out)))
	var cas []*x509.Certificate
	for _, data := range out[:count] {
		der := C.GoBytes(unsafe.Pointer(C.CFDataGetBytePtr(data)), C.int(C.CFDataGetLength(data)))
		C.CFRelease(C.CFTypeRef(data))
		if cert, err := x509.ParseCertificate(der); err == nil && cert.IsCA {
			cas = append(cas, cert)
		}
	}
	return cas, nil
}

// The PIN goes with the signature on macOS.
func (s *tokenStore) verifyPIN(*keyIdentity, string) error { return nil }

func (s *tokenStore) sign(id *keyIdentity, req *signRequest, pin string) ([]byte, error) {
	code, input, err := tokenAlgorithm(id.cert, req)
	if err != nil {
		return nil, err
	}
	// A fresh query, the PIN in its context: the key it returns carries it.
	items, err := s.query(pin)
	if err != nil {
		return nil, err
	}
	defer releaseIdentities(items)
	for _, item := range items {
		if !bytes.Equal(certBytes(item), id.cert.Raw) {
			continue
		}
		var errorCode C.long
		domain := make([]byte, 64)
		text := make([]byte, 512)
		signature := C.uniray_sign(item.key, C.int(code), unsafe.Pointer(&input[0]), C.long(len(input)),
			&errorCode, (*C.char)(unsafe.Pointer(&domain[0])), (*C.char)(unsafe.Pointer(&text[0])), C.int(len(text)))
		if signature == 0 {
			return nil, tokenError(int(errorCode), C.GoString((*C.char)(unsafe.Pointer(&domain[0]))), C.GoString((*C.char)(unsafe.Pointer(&text[0]))))
		}
		defer C.CFRelease(C.CFTypeRef(signature))
		return C.GoBytes(unsafe.Pointer(C.CFDataGetBytePtr(signature)), C.int(C.CFDataGetLength(signature))), nil
	}
	return nil, errors.New("hardware key: the certificate is no longer there; is the key plugged in?")
}

// tokenAlgorithm is the Security.framework algorithm for `req` and what to
// sign with it. ECDSA gives DER (X9.62), as TLS carries it.
func tokenAlgorithm(cert *x509.Certificate, req *signRequest) (int, []byte, error) {
	offset := map[crypto.Hash]int{crypto.SHA1: 0, crypto.SHA224: 1, crypto.SHA256: 2, crypto.SHA384: 3, crypto.SHA512: 4}
	switch req.kind {
	case sigECDSA:
		input := req.digest
		if public, ok := cert.PublicKey.(*ecdsa.PublicKey); ok {
			input = fitDigest(input, (public.Curve.Params().BitSize+7)/8)
		}
		return int(C.UNIRAY_ECDSA), input, nil
	case sigPKCS1:
		if req.hash == 0 {
			return int(C.UNIRAY_PKCS1_RAW), req.digest, nil
		}
		if at, ok := offset[req.hash]; ok {
			return int(C.UNIRAY_PKCS1_SHA1) + at, req.digest, nil
		}
	case sigPSS:
		if req.saltLength != req.hash.Size() {
			return 0, nil, errors.New("hardware key: macOS signs PSS with a salt as long as the digest only")
		}
		if at, ok := offset[req.hash]; ok {
			return int(C.UNIRAY_PSS_SHA1) + at, req.digest, nil
		}
	}
	return 0, nil, fmt.Errorf("hardware key: macOS cannot sign %s with %s", req.algorithm, hashName(req.hash))
}

// tokenError says what a token's error means for the user.
func tokenError(code int, domain, text string) error {
	switch {
	case code == errSecAuthFailed, domain == "CryptoTokenKit" && code == tkAuthenticationFailed:
		return &pinError{left: -1}
	case code == errSecUserCanceled, domain == "CryptoTokenKit" && code == tkCanceledByUser:
		return errors.New("hardware key: cancelled")
	case domain == "CryptoTokenKit" && (code == tkObjectNotFound || code == tkTokenNotFound):
		return errors.New("hardware key: not found; plug it in")
	}
	if text == "" {
		text = fmt.Sprintf("%s %d", domain, code)
	}
	return fmt.Errorf("hardware key: %s", text)
}
