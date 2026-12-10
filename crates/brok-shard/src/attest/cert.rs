//! The signing certificate: does it chain to the pinned root, was it valid when the log saw the signature, is it for
//! code signing, and who does it say signed (the GitHub Actions identity in the Fulcio extensions).

use serde::Serialize;
use x509_cert::Certificate;
use x509_cert::der::{Decode, Encode};
use x509_cert::ext::pkix::{ExtendedKeyUsage, KeyUsage, KeyUsages, SubjectAltName, name::GeneralName};

use super::error::{AttestError, Result};
use super::trust_root::{CertificateAuthority, TrustedRoot};
use super::util::PublicKey;

const OID_BASIC_CONSTRAINTS: &str = "2.5.29.19";
const OID_KEY_USAGE: &str = "2.5.29.15";
const OID_EXT_KEY_USAGE: &str = "2.5.29.37";
const OID_SAN: &str = "2.5.29.17";
const OID_AUTH_KEY_ID: &str = "2.5.29.35";
const OID_SUBJECT_KEY_ID: &str = "2.5.29.14";
const OID_CODE_SIGNING: &str = "1.3.6.1.5.5.7.3.3";
/// Fulcio's extensions live under this arc.
const FULCIO: &str = "1.3.6.1.4.1.57264.1.";
/// The "CT precertificate SCTs" extension, which a leaf may carry (not checked here, see the limits in the docs).
const OID_SCT: &str = "1.3.6.1.4.1.11129.2.4.2";

/// Who the certificate says signed: what Fulcio put into it from the OIDC token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    /// The subject alternative name: for GitHub Actions the workflow URL with its ref,
    /// `https://github.com/owner/repo/.github/workflows/release.yml@refs/tags/v1.0.0`.
    pub subject: String,
    /// The OIDC issuer, `https://token.actions.githubusercontent.com` for GitHub Actions.
    pub issuer: String,
    /// `owner/repo` of the source repository.
    pub repository: Option<String>,
    /// The commit the workflow ran at (40 hexadecimal characters).
    pub commit: Option<String>,
    /// The git ref, for example `refs/tags/v1.0.0`.
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    /// The workflow file, `.github/workflows/release.yml`, taken from the subject.
    pub workflow_path: Option<String>,
    /// `github-hosted` or `self-hosted`.
    pub runner: Option<String>,
    /// The event that triggered the run (`push`, `workflow_dispatch`, ...).
    pub trigger: Option<String>,
}

/// A verified signing certificate.
#[derive(Debug, Clone)]
pub(crate) struct Signer {
    pub identity: Identity,
    pub key: PublicKey,
}

fn secs(time: x509_cert::time::Time) -> i64 {
    i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX)
}

fn valid_at(cert: &Certificate, at: i64) -> bool {
    let validity = &cert.tbs_certificate().validity();
    secs(validity.not_before) <= at && at <= secs(validity.not_after)
}

fn signature_ok(child: &Certificate, parent: &Certificate) -> bool {
    let Ok(tbs) = child.tbs_certificate().to_der() else { return false };
    let Ok(key) = PublicKey::from_spki(parent.tbs_certificate().subject_public_key_info()) else { return false };
    let Some(signature) = child.signature().as_bytes() else { return false };
    let oid = child.signature_algorithm().oid.to_string();
    key.verify(&tbs, signature, Some(&oid))
}

fn same_name(a: &Certificate, b: &Certificate) -> bool {
    match (a.tbs_certificate().issuer().to_der(), b.tbs_certificate().subject().to_der()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn is_ca(cert: &Certificate) -> bool {
    cert.tbs_certificate()
        .extensions()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .find(|e| e.extn_id.to_string() == OID_BASIC_CONSTRAINTS)
        .and_then(|e| x509_cert::ext::pkix::BasicConstraints::from_der(e.extn_value.as_bytes()).ok())
        .is_some_and(|b| b.ca)
}

/// Walks from `leaf` up through the authority's certificates to its root, checking each signature and each period at
/// `at`. The only certificates trusted are the authority's own, never ones that come with the bundle.
fn chain_to(ca: &CertificateAuthority, leaf: &Certificate, at: i64) -> std::result::Result<(), String> {
    if at < ca.from || ca.to.is_some_and(|to| at > to) {
        return Err("the authority was not in use at that time".into());
    }
    let mut current = leaf;
    for _ in 0..=ca.certs.len() {
        let parent = ca
            .certs
            .iter()
            .find(|p| same_name(current, p) && signature_ok(current, p))
            .ok_or("no certificate of the authority signed it")?;
        if !valid_at(parent, at) {
            return Err("a certificate of the authority was not valid at that time".into());
        }
        if !is_ca(parent) {
            return Err("the issuer is not a certificate authority".into());
        }
        // The root signs itself: that is where the walk ends, at a pinned certificate.
        if same_name(parent, parent) && signature_ok(parent, parent) {
            return Ok(());
        }
        current = parent;
    }
    Err("the chain is too long".into())
}

/// Verifies the leaf certificate at `at` (the log's integrated time) against `root`, and reads its identity.
pub(crate) fn verify_leaf(der: &[u8], root: &TrustedRoot, at: i64) -> Result<Signer> {
    let cert = Certificate::from_der(der).map_err(|e| AttestError::malformed("certificate", e.to_string()))?;

    let mut why = Vec::new();
    let anchored = root.cas.iter().any(|ca| match chain_to(ca, &cert, at) {
        Ok(()) => true,
        Err(reason) => {
            why.push(reason);
            false
        }
    });
    if !anchored {
        why.sort();
        why.dedup();
        return Err(AttestError::UntrustedCertificate(why.join("; ")));
    }
    if !valid_at(&cert, at) {
        return Err(AttestError::CertificateNotValid(format!("recorded at {at}")));
    }

    let mut subject = None;
    let mut digital_signature = false;
    let mut code_signing = false;
    let mut fulcio: Vec<(String, Vec<u8>)> = Vec::new();
    for ext in cert.tbs_certificate().extensions().map(Vec::as_slice).unwrap_or_default() {
        let oid = ext.extn_id.to_string();
        let value = ext.extn_value.as_bytes();
        match oid.as_str() {
            OID_BASIC_CONSTRAINTS if is_ca(&cert) => {
                return Err(AttestError::CertificateUse("it is a certificate authority".into()));
            }
            OID_BASIC_CONSTRAINTS => {}
            OID_KEY_USAGE => {
                let usage =
                    KeyUsage::from_der(value).map_err(|e| AttestError::malformed("certificate", e.to_string()))?;
                digital_signature = usage.0.contains(KeyUsages::DigitalSignature);
            }
            OID_EXT_KEY_USAGE => {
                let usage = ExtendedKeyUsage::from_der(value)
                    .map_err(|e| AttestError::malformed("certificate", e.to_string()))?;
                code_signing = usage.0.iter().any(|o| o.to_string() == OID_CODE_SIGNING);
            }
            OID_SAN => {
                let names = SubjectAltName::from_der(value)
                    .map_err(|e| AttestError::malformed("certificate", e.to_string()))?;
                for name in names.0 {
                    match name {
                        GeneralName::UniformResourceIdentifier(uri) => subject = Some(uri.to_string()),
                        GeneralName::Rfc822Name(mail) if subject.is_none() => subject = Some(mail.to_string()),
                        _ => {}
                    }
                }
            }
            OID_AUTH_KEY_ID | OID_SUBJECT_KEY_ID | OID_SCT => {}
            other if other.starts_with(FULCIO) => fulcio.push((other[FULCIO.len()..].to_owned(), value.to_vec())),
            _ if ext.critical => {
                return Err(AttestError::Unsupported(format!("the certificate has a critical extension {oid}")));
            }
            _ => {}
        }
    }
    if !digital_signature {
        return Err(AttestError::CertificateUse("its key usage does not include digital signatures".into()));
    }
    if !code_signing {
        return Err(AttestError::CertificateUse("its extended key usage does not include code signing".into()));
    }
    let subject =
        subject.ok_or_else(|| AttestError::malformed("certificate", "no URI or e-mail subject alternative name"))?;

    // Fulcio's v2 extensions are DER UTF8Strings, the first ones (1.1 to 1.7) the raw text.
    let text = |arc: &str| -> Option<String> {
        let (_, raw) = fulcio.iter().find(|(a, _)| a == arc)?;
        let decoded = x509_cert::der::asn1::Utf8StringRef::from_der(raw).map(|s| s.as_str().to_owned()).ok();
        decoded.or_else(|| String::from_utf8(raw.clone()).ok())
    };
    // 1.8 is the issuer in DER, 1.1 the same value, deprecated.
    let issuer = text("8")
        .or_else(|| text("1"))
        .ok_or_else(|| AttestError::malformed("certificate", "no OIDC issuer extension (1.3.6.1.4.1.57264.1.8)"))?;
    let repository_uri = text("12");
    let repository = repository_uri
        .as_deref()
        .and_then(|u| u.strip_prefix("https://github.com/"))
        .map(str::to_owned)
        .or_else(|| text("5"));
    let commit = text("13").or_else(|| text("3"));
    let reference = text("14").or_else(|| text("6"));
    let workflow_path = workflow_of(&subject, repository.as_deref());

    let key = PublicKey::from_spki(cert.tbs_certificate().subject_public_key_info())?;
    Ok(Signer {
        identity: Identity {
            subject,
            issuer,
            repository,
            commit,
            reference,
            workflow_path,
            runner: text("11"),
            trigger: text("20").or_else(|| text("2")),
        },
        key,
    })
}

/// `https://github.com/o/r/.github/workflows/x.yml@refs/tags/v1` -> `.github/workflows/x.yml`, when the subject is of
/// the repository.
fn workflow_of(subject: &str, repository: Option<&str>) -> Option<String> {
    let rest = subject.strip_prefix("https://github.com/")?;
    let rest = rest.strip_prefix(repository?)?.strip_prefix('/')?;
    let (path, _) = rest.split_once('@')?;
    Some(path.to_owned())
}

/// Whether `a` and `b` name the same GitHub repository (GitHub names are case-insensitive).
pub(crate) fn same_repository(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_path_of_a_subject() {
        let s = "https://github.com/o/r/.github/workflows/x.yml@refs/tags/v1";
        assert_eq!(workflow_of(s, Some("o/r")).as_deref(), Some(".github/workflows/x.yml"));
        assert_eq!(workflow_of(s, Some("o/other")), None);
        assert_eq!(workflow_of(s, None), None);
        // `o/r` is not a prefix match of `o/rr`.
        let s = "https://github.com/o/rr/.github/workflows/x.yml@main";
        assert_eq!(workflow_of(s, Some("o/r")), None);
    }

    fn fixture_leaf() -> Vec<u8> {
        let bundle: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/brok-v0.26.0-linux-x86_64.sigstore.json")).unwrap();
        super::super::util::b64(bundle["verificationMaterial"]["certificate"]["rawBytes"].as_str().unwrap(), "t")
            .unwrap()
    }

    #[test]
    fn a_certificate_is_judged_at_the_time_of_signing() {
        let root = TrustedRoot::sigstore_public_good();
        let der = fixture_leaf();
        let at = 1_796_868_758; // the log's integrated time; the certificate lives from 02:12:38 for ten minutes
        assert!(verify_leaf(&der, &root, at).is_ok());
        assert!(verify_leaf(&der, &root, at + 590).is_ok());
        for outside in [at - 60, at + 601, at + 86_400] {
            let err = verify_leaf(&der, &root, outside).unwrap_err();
            assert_eq!(err.code(), "certificate_not_valid", "{outside}");
        }
    }

    #[test]
    fn a_certificate_that_is_not_the_authoritys_is_untrusted() {
        // The authority's own intermediate is a CA, not a code signing leaf, and is not signed by itself.
        let root = TrustedRoot::sigstore_public_good();
        let intermediate = &root.cas[1].certs[0];
        let der = x509_cert::der::Encode::to_der(intermediate).unwrap();
        assert!(verify_leaf(&der, &root, 1_796_868_758).is_err());
    }
}
