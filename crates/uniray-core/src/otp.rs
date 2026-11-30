//! Time-based one-time passwords (TOTP, RFC 6238) for a corporate network's
//! login: the key as authenticator apps give it, a base32 secret or an
//! `otpauth://` link. The engine computes the code at each login itself
//! (engine/otp.go); here the key is checked when saved, and the current code
//! shown, to compare with the authenticator.

use hmac::{Hmac, Mac};
use percent_encoding::percent_decode_str;

use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Algorithm {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Totp {
    key: Vec<u8>,
    digits: u32,
    period: u64,
    algorithm: Algorithm,
}

impl Totp {
    pub fn parse(secret: &str) -> Result<Self> {
        let secret = secret.trim();
        let mut totp = Self { key: Vec::new(), digits: 6, period: 30, algorithm: Algorithm::Sha1 };
        let mut key = secret.to_owned();
        if secret.to_ascii_lowercase().starts_with("otpauth://") {
            let query = secret.split_once('?').map(|(_, query)| query).unwrap_or_default();
            key.clear();
            for pair in query.split('&') {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                let value = percent_decode_str(value).decode_utf8_lossy();
                match name.to_ascii_lowercase().as_str() {
                    "secret" => key = value.into_owned(),
                    "digits" => {
                        totp.digits = value.parse().ok().filter(|digits| (6..=10).contains(digits)).ok_or_else(|| bad("digits"))?;
                    }
                    "period" => totp.period = value.parse().ok().filter(|period| *period > 0).ok_or_else(|| bad("period"))?,
                    "algorithm" => {
                        totp.algorithm = match value.to_ascii_uppercase().as_str() {
                            "SHA1" => Algorithm::Sha1,
                            "SHA256" => Algorithm::Sha256,
                            "SHA512" => Algorithm::Sha512,
                            _ => return Err(bad("algorithm")),
                        }
                    }
                    _ => {}
                }
            }
        }
        totp.key = base32(&key).filter(|key| !key.is_empty()).ok_or_else(|| {
            Error::InvalidConfig("the one-time password key is not base32 (or an otpauth:// link)".into())
        })?;
        Ok(totp)
    }

    /// The code for Unix time `now`, and the seconds it stays valid.
    pub fn code(&self, now: u64) -> (String, u64) {
        let step = now / self.period;
        let counter = step.to_be_bytes();
        macro_rules! mac {
            ($digest:ty) => {{
                let mut mac = <Hmac<$digest> as Mac>::new_from_slice(&self.key).expect("HMAC takes any key");
                mac.update(&counter);
                mac.finalize().into_bytes().to_vec()
            }};
        }
        let sum = match self.algorithm {
            Algorithm::Sha1 => mac!(sha1::Sha1),
            Algorithm::Sha256 => mac!(sha2::Sha256),
            Algorithm::Sha512 => mac!(sha2::Sha512),
        };
        let offset = usize::from(sum[sum.len() - 1] & 0x0f);
        let value = u32::from_be_bytes([sum[offset], sum[offset + 1], sum[offset + 2], sum[offset + 3]]) & 0x7fff_ffff;
        let code = u64::from(value) % 10u64.pow(self.digits);
        (format!("{code:0width$}", width = self.digits as usize), self.period - now % self.period)
    }
}

fn bad(what: &str) -> Error {
    Error::InvalidConfig(format!("the otpauth:// link has a bad {what}"))
}

/// RFC 4648 base32, case, spaces, dashes and padding ignored.
fn base32(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for c in text.chars().filter(|c| !matches!(c, ' ' | '-' | '=')) {
        let value = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238's test vectors: SHA-1, its 20-byte ASCII key, 8 digits.
    #[test]
    fn rfc_vectors() {
        let totp = Totp::parse("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8").unwrap();
        for (time, code) in [(59, "94287082"), (1111111109, "07081804"), (1234567890, "89005924"), (2000000000, "69279037")] {
            assert_eq!(totp.code(time).0, code, "at {time}");
        }
        assert_eq!(totp.code(59).1, 1);
    }

    #[test]
    fn key_forms() {
        let plain = Totp::parse("JBSWY3DPEHPK3PXP").unwrap();
        assert_eq!(Totp::parse("jbsw y3dp ehpk 3pxp").unwrap(), plain);
        assert_eq!(Totp::parse("otpauth://totp/Corp:alice?secret=JBSWY3DPEHPK3PXP&issuer=Corp").unwrap(), plain);
        let sha256 = Totp::parse("otpauth://totp/x?secret=JBSWY3DPEHPK3PXP&algorithm=SHA256&period=60").unwrap();
        assert_eq!((sha256.algorithm, sha256.period), (Algorithm::Sha256, 60));
        assert!(Totp::parse("not base32!").is_err());
        assert!(Totp::parse("").is_err());
        assert!(Totp::parse("otpauth://totp/x?secret=JBSWY3DPEHPK3PXP&digits=3").is_err());
    }
}
