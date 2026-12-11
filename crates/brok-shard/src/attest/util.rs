//! Small helpers: base64, RFC 3339 times, JSON numbers that protobuf JSON writes as strings, and ECDSA keys.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer};

use super::error::{AttestError, Result};

/// Decodes base64 in any of its usual spellings (standard or URL safe, with or without padding).
pub(crate) fn b64(text: &str, what: &'static str) -> Result<Vec<u8>> {
    let text = text.trim();
    [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(text).ok())
        .ok_or_else(|| AttestError::malformed(what, "not base64"))
}

pub(crate) fn b64_encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// An integer that protobuf JSON may write as a number or as a string.
pub(crate) fn int<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Int {
        N(i64),
        S(String),
    }
    match Int::deserialize(d)? {
        Int::N(n) => Ok(n),
        Int::S(s) => s.trim().parse().map_err(serde::de::Error::custom),
    }
}

/// Seconds since the Unix epoch of an RFC 3339 time (`2026-12-10T02:12:38Z`, with optional fraction and offset).
pub(crate) fn parse_rfc3339(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> { text.get(from..to)?.parse().ok() };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let hh: i64 = rest.get(1..3)?.parse().ok()?;
            let mm: i64 = rest.get(4..6)?.parse().ok()?;
            if rest.len() != 6 || rest.as_bytes()[3] != b':' {
                return None;
            }
            sign * (hh * 3600 + mm * 60)
        }
    };
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second.min(59) - offset)
}

/// A public key of a kind this verifier handles.
#[derive(Clone)]
pub(crate) enum PublicKey {
    P256(p256::ecdsa::VerifyingKey),
    P384(p384::ecdsa::VerifyingKey),
}

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::P256(_) => "PublicKey(P-256)",
            Self::P384(_) => "PublicKey(P-384)",
        })
    }
}

/// The ASN.1 object identifiers of the curves.
const OID_P256: &str = "1.2.840.10045.3.1.7";
const OID_P384: &str = "1.3.132.0.34";
/// `ecdsa-with-SHA256` and `ecdsa-with-SHA384`.
pub(crate) const SIG_SHA256: &str = "1.2.840.10045.4.3.2";
pub(crate) const SIG_SHA384: &str = "1.2.840.10045.4.3.3";

impl PublicKey {
    /// From a SubjectPublicKeyInfo: `id-ecPublicKey` on P-256 or P-384.
    pub(crate) fn from_spki(spki: &x509_cert::spki::SubjectPublicKeyInfoOwned) -> Result<Self> {
        if spki.algorithm.oid.to_string() != "1.2.840.10045.2.1" {
            return Err(AttestError::Unsupported(format!("public key algorithm {}", spki.algorithm.oid)));
        }
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|p| p.decode_as::<x509_cert::der::asn1::ObjectIdentifier>().ok())
            .map(|oid| oid.to_string())
            .ok_or_else(|| AttestError::malformed("certificate", "public key without a named curve"))?;
        let point = spki.subject_public_key.raw_bytes();
        match curve.as_str() {
            OID_P256 => p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map(Self::P256)
                .map_err(|_| AttestError::malformed("certificate", "invalid P-256 point")),
            OID_P384 => p384::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map(Self::P384)
                .map_err(|_| AttestError::malformed("certificate", "invalid P-384 point")),
            other => Err(AttestError::Unsupported(format!("elliptic curve {other}"))),
        }
    }

    /// From a DER SubjectPublicKeyInfo, as a trusted root writes its log keys.
    pub(crate) fn from_spki_der(der: &[u8]) -> Result<Self> {
        use x509_cert::der::Decode;
        let spki = x509_cert::spki::SubjectPublicKeyInfoOwned::from_der(der)
            .map_err(|e| AttestError::malformed("trusted root", format!("public key: {e}")))?;
        Self::from_spki(&spki)
    }

    /// Verifies an ASN.1 DER ECDSA signature over `message`. The hash is the curve's own (SHA-256 for P-256, SHA-384
    /// for P-384), which is what every Sigstore component uses; `sig_oid` must agree, or nothing is verified.
    pub(crate) fn verify(&self, message: &[u8], der_signature: &[u8], sig_oid: Option<&str>) -> bool {
        match (self, sig_oid) {
            (Self::P256(_), Some(oid)) if oid != SIG_SHA256 => return false,
            (Self::P384(_), Some(oid)) if oid != SIG_SHA384 => return false,
            _ => {}
        }
        match self {
            Self::P256(key) => {
                use p256::ecdsa::signature::Verifier;
                p256::ecdsa::Signature::from_der(der_signature).is_ok_and(|sig| key.verify(message, &sig).is_ok())
            }
            Self::P384(key) => {
                use p384::ecdsa::signature::Verifier;
                p384::ecdsa::Signature::from_der(der_signature).is_ok_and(|sig| key.verify(message, &sig).is_ok())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-12-10T02:12:38Z"), Some(1_796_868_758));
        assert_eq!(parse_rfc3339("2026-12-10T02:12:38.999Z"), Some(1_796_868_758));
        assert_eq!(parse_rfc3339("2026-12-10T03:12:38+01:00"), Some(1_796_868_758));
        assert_eq!(parse_rfc3339("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_rfc3339("yesterday"), None);
        assert_eq!(parse_rfc3339("2026-13-10T02:12:38Z"), None);
    }

    #[test]
    fn base64_spellings() {
        assert_eq!(b64("aGk=", "x").unwrap(), b"hi");
        assert_eq!(b64("aGk", "x").unwrap(), b"hi");
        assert!(b64("***", "x").is_err());
    }
}
