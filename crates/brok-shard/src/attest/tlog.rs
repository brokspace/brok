//! The transparency log entry: the log's signed promise (SET), the Merkle inclusion proof with its signed checkpoint,
//! and that the entry is about this very envelope. The integrated time of a verified entry is the time the signing
//! certificate is judged at, since Fulcio certificates live for minutes.

use sha2::{Digest, Sha256};

use super::error::{AttestError, Result};
use super::trust_root::TrustedRoot;
use super::util::{b64, b64_encode};

/// What was read from a bundle's log entry.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub log_index: i64,
    pub key_id: Vec<u8>,
    pub kind: String,
    pub version: String,
    pub integrated_time: i64,
    pub set: Option<Vec<u8>>,
    pub proof: Option<Proof>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct Proof {
    pub log_index: i64,
    pub root_hash: Vec<u8>,
    pub tree_size: i64,
    pub hashes: Vec<Vec<u8>>,
    pub checkpoint: Option<String>,
}

/// What a verified entry establishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Verified {
    pub log_index: i64,
    pub integrated_time: i64,
    /// Whether the inclusion proof and checkpoint were also verified (the signed promise always is).
    pub inclusion_proof: bool,
}

fn tlog(detail: impl Into<String>) -> AttestError {
    AttestError::Tlog(detail.into())
}

/// RFC 6962 leaf and node hashes.
fn leaf_hash(data: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update([0u8]).chain_update(data).finalize().into()
}

fn node_hash(left: &[u8], right: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update([1u8]).chain_update(left).chain_update(right).finalize().into()
}

/// The root a proof leads to (RFC 9162, 2.1.3.2), or `None` when the proof does not fit the index and size.
pub(crate) fn root_from_inclusion(index: u64, size: u64, leaf: [u8; 32], proof: &[Vec<u8>]) -> Option<[u8; 32]> {
    if index >= size {
        return None;
    }
    let (mut f, mut s) = (index, size - 1);
    let mut r = leaf;
    for p in proof {
        if s == 0 {
            return None;
        }
        if f & 1 == 1 || f == s {
            r = node_hash(p, &r);
            if f & 1 == 0 {
                while f & 1 == 0 && f != 0 {
                    f >>= 1;
                    s >>= 1;
                }
            }
        } else {
            r = node_hash(&r, p);
        }
        f >>= 1;
        s >>= 1;
    }
    (s == 0).then_some(r)
}

/// The bytes the log signed for its promise: the canonical JSON (RFC 8785) of these four members, whose names are
/// already in sorted order and whose values need no escaping (base64 and hexadecimal).
fn set_payload(entry: &Entry) -> Vec<u8> {
    format!(
        r#"{{"body":"{}","integratedTime":{},"logID":"{}","logIndex":{}}}"#,
        b64_encode(&entry.body),
        entry.integrated_time,
        hex::encode(&entry.key_id),
        entry.log_index
    )
    .into_bytes()
}

fn verify_checkpoint(text: &str, proof: &Proof, key: &super::util::PublicKey, key_id: &[u8]) -> Result<()> {
    let (body, signatures) = text.split_once("\n\n").ok_or_else(|| tlog("the checkpoint has no signature block"))?;
    let signed = format!("{body}\n");
    let mut lines = body.lines();
    let (_origin, size, root) = (lines.next(), lines.next(), lines.next());
    let size: i64 = size.and_then(|s| s.parse().ok()).ok_or_else(|| tlog("the checkpoint has no tree size"))?;
    let root = b64(root.unwrap_or_default(), "bundle")?;
    if size != proof.tree_size || root != proof.root_hash {
        return Err(tlog("the checkpoint is not about the tree of the inclusion proof"));
    }
    // A note's signature line: an em dash, the signer's name, and base64(4 byte key hint, signature).
    let verified = signatures.lines().filter_map(|l| l.strip_prefix("\u{2014} ")).any(|line| {
        let Some((_name, sig)) = line.rsplit_once(' ') else { return false };
        let Ok(raw) = b64(sig, "bundle") else { return false };
        raw.len() > 4 && raw[..4] == key_id[..4.min(key_id.len())] && key.verify(signed.as_bytes(), &raw[4..], None)
    });
    if verified { Ok(()) } else { Err(tlog("no valid log signature on the checkpoint")) }
}

/// Verifies one entry against the trusted root. `envelope_payload_hash` is the SHA-256 of the DSSE payload, and
/// `signature` the DER signature of the envelope, `cert_der` the leaf: the entry must be about exactly them.
pub(crate) fn verify_entry(
    entry: &Entry,
    root: &TrustedRoot,
    payload_sha256: &[u8],
    signature: &[u8],
    cert_der: &[u8],
) -> Result<Verified> {
    let log = root
        .log(&entry.key_id, entry.integrated_time)
        .ok_or_else(|| tlog("the log is not in the trusted root (or its key was not valid at that time)"))?;
    let key = log
        .key
        .as_ref()
        .ok_or_else(|| AttestError::Unsupported(format!("transparency log key of kind {}", log.key_details)))?;

    // 1. The promise: the log signed that it integrated this body at this time.
    let set = entry.set.as_ref().ok_or_else(|| {
        AttestError::Unsupported(
            "a log entry without a signed entry timestamp (the signing time cannot be established)".into(),
        )
    })?;
    if !key.verify(&set_payload(entry), set, None) {
        return Err(tlog("the signed entry timestamp is not valid"));
    }

    // 2. The entry is about this envelope.
    if entry.kind != "dsse" || entry.version != "0.0.1" {
        return Err(AttestError::Unsupported(format!("log entry kind {} {}", entry.kind, entry.version)));
    }
    let body: serde_json::Value =
        serde_json::from_slice(&entry.body).map_err(|_| tlog("the log entry body is not JSON"))?;
    if body["kind"] != "dsse" || body["apiVersion"] != "0.0.1" {
        return Err(tlog("the log entry body is of another kind than the bundle says"));
    }
    let spec = &body["spec"];
    if spec["payloadHash"]["algorithm"] != "sha256" || spec["payloadHash"]["value"] != hex::encode(payload_sha256) {
        return Err(tlog("the log recorded another payload"));
    }
    let signatures = spec["signatures"].as_array().ok_or_else(|| tlog("the log entry has no signatures"))?;
    let same = signatures.iter().any(|s| {
        let sig = s["signature"].as_str().and_then(|t| b64(t, "bundle").ok());
        let verifier = s["verifier"].as_str().and_then(|t| b64(t, "bundle").ok()).and_then(|pem| pem_to_der(&pem));
        sig.as_deref() == Some(signature) && verifier.as_deref() == Some(cert_der)
    });
    if !same {
        return Err(tlog("the log recorded another signature or certificate"));
    }

    // 3. The inclusion proof, when there is one, must lead to a root the log signed.
    let mut inclusion = false;
    if let Some(proof) = &entry.proof {
        let (Ok(index), Ok(size)) = (u64::try_from(proof.log_index), u64::try_from(proof.tree_size)) else {
            return Err(tlog("the inclusion proof has a negative index or size"));
        };
        if proof.hashes.len() > 64 {
            return Err(tlog("the inclusion proof is too long"));
        }
        let computed = root_from_inclusion(index, size, leaf_hash(&entry.body), &proof.hashes)
            .ok_or_else(|| tlog("the inclusion proof does not fit the tree"))?;
        if computed.as_slice() != proof.root_hash.as_slice() {
            return Err(tlog("the inclusion proof does not lead to the tree root"));
        }
        let checkpoint =
            proof.checkpoint.as_deref().ok_or_else(|| tlog("the inclusion proof has no signed checkpoint"))?;
        verify_checkpoint(checkpoint, proof, key, &entry.key_id)?;
        inclusion = true;
    }
    Ok(Verified { log_index: entry.log_index, integrated_time: entry.integrated_time, inclusion_proof: inclusion })
}

/// The DER of the first certificate in a PEM text.
fn pem_to_der(pem: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(pem).ok()?;
    let start = text.find("-----BEGIN CERTIFICATE-----")? + "-----BEGIN CERTIFICATE-----".len();
    let end = text.find("-----END CERTIFICATE-----")?;
    let body: String = text.get(start..end)?.split_whitespace().collect();
    b64(&body, "bundle").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the tree of `n` leaves the plain way and the proof of one, to compare with the verifier.
    fn tree_root(leaves: &[[u8; 32]]) -> [u8; 32] {
        match leaves.len() {
            1 => leaves[0],
            n => {
                let k = n.next_power_of_two() / 2;
                node_hash(&tree_root(&leaves[..k]), &tree_root(&leaves[k..]))
            }
        }
    }

    fn proof(leaves: &[[u8; 32]], index: usize) -> Vec<Vec<u8>> {
        let n = leaves.len();
        if n == 1 {
            return vec![];
        }
        let k = n.next_power_of_two() / 2;
        if index < k {
            let mut p = proof(&leaves[..k], index);
            p.push(tree_root(&leaves[k..]).to_vec());
            p
        } else {
            let mut p = proof(&leaves[k..], index - k);
            p.push(tree_root(&leaves[..k]).to_vec());
            p
        }
    }

    #[test]
    fn inclusion_proofs_match_a_reference_tree() {
        for n in 1..=17usize {
            let leaves: Vec<[u8; 32]> = (0..n).map(|i| leaf_hash(&[i as u8])).collect();
            let root = tree_root(&leaves);
            for i in 0..n {
                let p = proof(&leaves, i);
                assert_eq!(root_from_inclusion(i as u64, n as u64, leaves[i], &p), Some(root), "n={n} i={i}");
                // Another leaf, another index or a bigger tree must not give the same root.
                assert_ne!(root_from_inclusion(i as u64, n as u64, leaf_hash(b"x"), &p), Some(root));
                if n > 1 {
                    assert_ne!(root_from_inclusion(((i + 1) % n) as u64, n as u64, leaves[i], &p), Some(root));
                }
            }
        }
        assert_eq!(root_from_inclusion(3, 3, leaf_hash(b"a"), &[]), None);
    }

    #[test]
    fn pem_is_read() {
        let pem = b"-----BEGIN CERTIFICATE-----\naGk=\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_to_der(pem), Some(b"hi".to_vec()));
        assert_eq!(pem_to_der(b"nothing"), None);
    }
}
