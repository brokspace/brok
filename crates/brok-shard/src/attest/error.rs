//! Why a bundle was not accepted. Every variant has a stable [`code`](AttestError::code), so a CI job, a policy and a
//! person can tell "the signature is wrong" from "this checker cannot verify that kind of bundle".

/// A bundle that was not verified, and why. A failure is never a partial success: no field of a result is available
/// unless every step passed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttestError {
    /// The bundle, the trusted root or the statement is not what its format says.
    #[error("malformed {what}: {detail}")]
    Malformed {
        /// `bundle`, `trusted root`, `certificate`, `statement`...
        what: &'static str,
        /// What is wrong.
        detail: String,
    },
    /// A valid input this verifier does not handle. It is never treated as a pass.
    #[error("not supported: {0}")]
    Unsupported(String),
    /// The certificate does not lead to a certificate authority of the trusted root.
    #[error("the signing certificate does not chain to the pinned trusted root: {0}")]
    UntrustedCertificate(String),
    /// The certificate was not valid when the transparency log saw the signature.
    #[error("the signing certificate was not valid at the time the log recorded the signature ({0})")]
    CertificateNotValid(String),
    /// The certificate is not one for code signing.
    #[error("the certificate is not meant for code signing: {0}")]
    CertificateUse(String),
    /// The transparency log entry cannot be trusted.
    #[error("transparency log entry not verified: {0}")]
    Tlog(String),
    /// The signature over the statement does not verify with the certificate's key.
    #[error("the signature over the statement is not valid")]
    BadSignature,
    /// The statement is about other artifacts.
    #[error("the statement is not about this artifact: {0}")]
    SubjectMismatch(String),
    /// The signer is not the one expected.
    #[error("unexpected signer: {field} is `{found}`, expected `{expected}`")]
    IdentityMismatch {
        /// Which property of the identity.
        field: &'static str,
        /// What the certificate says.
        found: String,
        /// What the caller expected.
        expected: String,
    },
    /// The provenance predicate and the certificate disagree.
    #[error("the provenance and the certificate disagree: {0}")]
    Inconsistent(String),
    /// The statement has another predicate type than the one required.
    #[error("the predicate type is `{found}`, expected `{expected}`")]
    PredicateType {
        /// In the statement.
        found: String,
        /// Required.
        expected: String,
    },
}

impl AttestError {
    /// A stable, machine readable code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Malformed { .. } => "malformed",
            Self::Unsupported(_) => "unsupported",
            Self::UntrustedCertificate(_) => "untrusted_certificate",
            Self::CertificateNotValid(_) => "certificate_not_valid",
            Self::CertificateUse(_) => "certificate_use",
            Self::Tlog(_) => "tlog_not_verified",
            Self::BadSignature => "bad_signature",
            Self::SubjectMismatch(_) => "subject_mismatch",
            Self::IdentityMismatch { .. } => "identity_mismatch",
            Self::Inconsistent(_) => "inconsistent_provenance",
            Self::PredicateType { .. } => "predicate_type",
        }
    }

    pub(crate) fn malformed(what: &'static str, detail: impl Into<String>) -> Self {
        Self::Malformed { what, detail: detail.into() }
    }
}

/// The result type of this module.
pub type Result<T> = std::result::Result<T, AttestError>;
