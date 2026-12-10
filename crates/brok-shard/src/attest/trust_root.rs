//! The pinned trust: which certificate authorities and which transparency log keys are accepted, and for which period.
//! It is a file in the Sigstore `trusted_root.json` format. Nothing is ever fetched: a root is either the copy compiled
//! into this program (see [`TrustedRoot::sigstore_public_good`]) or one the caller hands over.

use serde::Deserialize;
use x509_cert::Certificate;
use x509_cert::der::Decode;

use super::error::{AttestError, Result};
use super::util::{PublicKey, b64, parse_rfc3339};

/// The public-good Sigstore root as of 2026-12-10, compiled in. It changes when Sigstore rotates keys: a verifier
/// built later may need a newer one (`--trusted-root`), and a key it does not know is a refusal, never a pass.
const PUBLIC_GOOD: &str = include_str!("trust/sigstore-public-good.json");

/// What this copy of the public-good root is dated.
pub const PUBLIC_GOOD_DATE: &str = "2026-12-10";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRoot {
    #[serde(default)]
    media_type: String,
    #[serde(default)]
    certificate_authorities: Vec<RawCa>,
    #[serde(default)]
    tlogs: Vec<RawTlog>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCa {
    cert_chain: RawChain,
    #[serde(default)]
    valid_for: Option<RawValidity>,
}

#[derive(Debug, Deserialize)]
struct RawChain {
    certificates: Vec<RawBytes>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBytes {
    raw_bytes: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawValidity {
    start: Option<String>,
    end: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTlog {
    public_key: RawLogKey,
    log_id: RawLogId,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLogKey {
    raw_bytes: String,
    #[serde(default)]
    key_details: String,
    #[serde(default)]
    valid_for: Option<RawValidity>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLogId {
    key_id: String,
}

/// A certificate authority and the period in which it may have issued certificates.
#[derive(Debug, Clone)]
pub(crate) struct CertificateAuthority {
    /// Intermediates first, the root last, as the file lists them.
    pub certs: Vec<Certificate>,
    pub from: i64,
    pub to: Option<i64>,
}

/// A transparency log key.
#[derive(Debug, Clone)]
pub(crate) struct LogKey {
    /// SHA-256 of the DER public key, as the log identifies itself.
    pub key_id: Vec<u8>,
    /// `None` when the key is of a kind this verifier does not handle (for example Ed25519).
    pub key: Option<PublicKey>,
    pub key_details: String,
    pub from: i64,
    pub to: Option<i64>,
}

/// The pinned trust anchors.
#[derive(Debug, Clone)]
pub struct TrustedRoot {
    pub(crate) cas: Vec<CertificateAuthority>,
    pub(crate) logs: Vec<LogKey>,
}

fn period(valid: Option<&RawValidity>) -> Result<(i64, Option<i64>)> {
    let Some(valid) = valid else { return Ok((i64::MIN, None)) };
    let parse = |text: &str| {
        parse_rfc3339(text).ok_or_else(|| AttestError::malformed("trusted root", format!("`{text}` is not a time")))
    };
    let from = valid.start.as_deref().map(parse).transpose()?.unwrap_or(i64::MIN);
    let to = valid.end.as_deref().map(parse).transpose()?;
    Ok((from, to))
}

impl TrustedRoot {
    /// The public-good Sigstore instance (the one GitHub's artifact attestations of public repositories use), as of
    /// [`PUBLIC_GOOD_DATE`].
    pub fn sigstore_public_good() -> Self {
        Self::from_json(PUBLIC_GOOD).expect("the compiled-in trusted root is valid (tested)")
    }

    /// Reads a `trusted_root.json`. Entries whose kind of key this verifier does not handle are kept but refuse to
    /// verify anything.
    pub fn from_json(json: &str) -> Result<Self> {
        let raw: RawRoot =
            serde_json::from_str(json).map_err(|e| AttestError::malformed("trusted root", e.to_string()))?;
        if !raw.media_type.starts_with("application/vnd.dev.sigstore.trustedroot+json") {
            return Err(AttestError::malformed("trusted root", "not a Sigstore trusted root (mediaType)"));
        }
        let mut cas = Vec::new();
        for ca in &raw.certificate_authorities {
            let certs = ca
                .cert_chain
                .certificates
                .iter()
                .map(|c| {
                    let der = b64(&c.raw_bytes, "trusted root")?;
                    Certificate::from_der(&der)
                        .map_err(|e| AttestError::malformed("trusted root", format!("certificate: {e}")))
                })
                .collect::<Result<Vec<_>>>()?;
            if certs.is_empty() {
                return Err(AttestError::malformed("trusted root", "a certificate authority without certificates"));
            }
            let (from, to) = period(ca.valid_for.as_ref())?;
            cas.push(CertificateAuthority { certs, from, to });
        }
        let mut logs = Vec::new();
        for log in &raw.tlogs {
            let der = b64(&log.public_key.raw_bytes, "trusted root")?;
            let key_id = b64(&log.log_id.key_id, "trusted root")?;
            let key = match log.public_key.key_details.as_str() {
                "PKIX_ECDSA_P256_SHA_256" | "PKIX_ECDSA_P384_SHA_384" | "" => PublicKey::from_spki_der(&der).ok(),
                _ => None,
            };
            let (from, to) = period(log.public_key.valid_for.as_ref())?;
            logs.push(LogKey { key_id, key, key_details: log.public_key.key_details.clone(), from, to });
        }
        if cas.is_empty() || logs.is_empty() {
            return Err(AttestError::malformed("trusted root", "needs at least one certificate authority and one log"));
        }
        Ok(Self { cas, logs })
    }

    pub(crate) fn log(&self, key_id: &[u8], at: i64) -> Option<&LogKey> {
        self.logs.iter().find(|l| l.key_id == key_id && l.from <= at && l.to.is_none_or(|to| at <= to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_in_root_reads() {
        let root = TrustedRoot::sigstore_public_good();
        assert!(root.cas.len() >= 2);
        assert!(root.logs.iter().any(|l| l.key.is_some()));
        // The Rekor v2 log uses an Ed25519 key: kept, but it cannot verify anything here.
        assert!(root.logs.iter().any(|l| l.key.is_none() && l.key_details == "PKIX_ED25519"));
    }

    #[test]
    fn a_file_that_is_not_a_root_is_refused() {
        assert!(TrustedRoot::from_json("{}").is_err());
        assert!(TrustedRoot::from_json("nope").is_err());
        let empty = r#"{"mediaType":"application/vnd.dev.sigstore.trustedroot+json;version=0.1"}"#;
        assert!(TrustedRoot::from_json(empty).is_err());
    }
}
