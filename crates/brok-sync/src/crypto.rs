//! SHA-256 and HMAC-SHA-256 for request signing, from the RustCrypto crates
//! brok already uses. `object_store` would otherwise bring `aws-lc-rs` or
//! `ring`, which need a C toolchain to build; signing S3 requests needs
//! nothing but these two functions.

use object_store::client::{CryptoProvider, DigestAlgorithm, DigestContext, HmacContext, Signer, SigningAlgorithm};
use sha2::{Digest, Sha256};

const BLOCK: usize = 64;

/// The provider handed to the S3 client.
#[derive(Debug, Default)]
pub(crate) struct RustCrypto;

impl CryptoProvider for RustCrypto {
    fn digest(&self, algorithm: DigestAlgorithm) -> object_store::Result<Box<dyn DigestContext>> {
        match algorithm {
            DigestAlgorithm::Sha256 => Ok(Box::new(Sha256Context { hasher: Some(Sha256::new()), out: [0; 32] })),
            _ => Err(unsupported()),
        }
    }

    fn hmac(&self, algorithm: DigestAlgorithm, secret: &[u8]) -> object_store::Result<Box<dyn HmacContext>> {
        match algorithm {
            DigestAlgorithm::Sha256 => Ok(Box::new(HmacSha256::new(secret))),
            _ => Err(unsupported()),
        }
    }

    fn sign(&self, _algorithm: SigningAlgorithm, _pem: &[u8]) -> object_store::Result<Box<dyn Signer>> {
        // RSA signing is for Google Cloud and Azure; brok syncs through S3 only.
        Err(object_store::Error::NotSupported { source: "RSA signing is not needed for S3".into() })
    }
}

fn unsupported() -> object_store::Error {
    object_store::Error::NotSupported { source: "only SHA-256 is needed for S3".into() }
}

struct Sha256Context {
    hasher: Option<Sha256>,
    out: [u8; 32],
}

impl DigestContext for Sha256Context {
    fn update(&mut self, data: &[u8]) {
        if let Some(hasher) = &mut self.hasher {
            hasher.update(data);
        }
    }

    fn finish(&mut self) -> object_store::Result<&[u8]> {
        if let Some(hasher) = self.hasher.take() {
            self.out.copy_from_slice(&hasher.finalize());
        }
        Ok(&self.out)
    }
}

/// HMAC as RFC 2104 defines it, over SHA-256.
struct HmacSha256 {
    inner: Option<Sha256>,
    outer_key: [u8; BLOCK],
    out: [u8; 32],
}

impl HmacSha256 {
    fn new(secret: &[u8]) -> Self {
        let mut key = [0u8; BLOCK];
        if secret.len() > BLOCK {
            key[..32].copy_from_slice(&Sha256::digest(secret));
        } else {
            key[..secret.len()].copy_from_slice(secret);
        }
        let inner_key = key.map(|byte| byte ^ 0x36);
        let outer_key = key.map(|byte| byte ^ 0x5c);
        let mut inner = Sha256::new();
        inner.update(inner_key);
        Self { inner: Some(inner), outer_key, out: [0; 32] }
    }
}

impl HmacContext for HmacSha256 {
    fn update(&mut self, data: &[u8]) {
        if let Some(inner) = &mut self.inner {
            inner.update(data);
        }
    }

    fn finish(&mut self) -> object_store::Result<&[u8]> {
        if let Some(inner) = self.inner.take() {
            let mut outer = Sha256::new();
            outer.update(self.outer_key);
            outer.update(inner.finalize());
            self.out.copy_from_slice(&outer.finalize());
        }
        Ok(&self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hmac(key: &[u8], data: &[u8]) -> String {
        let mut context = RustCrypto.hmac(DigestAlgorithm::Sha256, key).unwrap();
        context.update(data);
        hex::encode(context.finish().unwrap())
    }

    /// RFC 4231 test cases 1 and 6 (a key longer than the block).
    #[test]
    fn hmac_sha256_matches_the_rfc_vectors() {
        assert_eq!(hmac(&[0x0b; 20], b"Hi There"), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(
            hmac(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First"),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn sha256_matches_the_known_digest_of_abc() {
        let mut context = RustCrypto.digest(DigestAlgorithm::Sha256).unwrap();
        context.update(b"abc");
        assert_eq!(
            hex::encode(context.finish().unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
