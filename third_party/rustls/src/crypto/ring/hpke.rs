//! Minimal HPKE plumbing for Chrome's GREASE ECH extension.
//!
//! Chrome sends an ECH GREASE extension (0xfe0d) on every ClientHello. rustls
//! supports this via `EchMode::Grease`, but with the `ring` provider it has no
//! HPKE suites, so this module provides the one suite GREASE needs
//! (DHKEM(P-256, HKDF-SHA256) + HKDF-SHA256 + AES-128-GCM). GREASE never
//! actually seals data, so only `setup_sealer` is implemented; the sealer stub
//! and the opener paths report an error if they are ever used for real ECH.

use alloc::boxed::Box;
use alloc::vec::Vec;

use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey};
use ring::rand::SystemRandom;

use crate::client::{EchGreaseConfig, EchMode};
use crate::crypto::hpke::{
    EncapsulatedSecret, Hpke, HpkeOpener, HpkePrivateKey, HpkePublicKey, HpkeSealer, HpkeSuite,
};
use crate::msgs::enums::{HpkeAead, HpkeKdf, HpkeKem};
use crate::msgs::handshake::HpkeSymmetricCipherSuite;
use crate::Error;

#[derive(Debug)]
struct P256Sha256Aes128Gcm;

static SUITE: P256Sha256Aes128Gcm = P256Sha256Aes128Gcm;

#[derive(Debug)]
struct NoopSealer;

impl HpkeSealer for NoopSealer {
    fn seal(&mut self, _aad: &[u8], _plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::General(
            "HPKE sealing is only stubbed for ECH GREASE".into(),
        ))
    }
}

#[derive(Debug)]
struct NoopOpener;

impl HpkeOpener for NoopOpener {
    fn open(&mut self, _aad: &[u8], _ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::General(
            "HPKE opening is only stubbed for ECH GREASE".into(),
        ))
    }
}

fn unsupported() -> Error {
    Error::General("HPKE is only stubbed for ECH GREASE".into())
}

impl Hpke for P256Sha256Aes128Gcm {
    fn seal(
        &self,
        _info: &[u8],
        _aad: &[u8],
        _plaintext: &[u8],
        _pub_key: &HpkePublicKey,
    ) -> Result<(EncapsulatedSecret, Vec<u8>), Error> {
        Err(unsupported())
    }

    fn setup_sealer(
        &self,
        _info: &[u8],
        pub_key: &HpkePublicKey,
    ) -> Result<(EncapsulatedSecret, Box<dyn HpkeSealer + 'static>), Error> {
        // ECH GREASE needs a well-formed `enc` (an ephemeral P-256 public
        // key). Validate the recipient key with a real agreement so a bad
        // placeholder key cannot produce a malformed extension.
        if pub_key.0.len() != 65 {
            return Err(Error::General("bad HPKE P-256 public key".into()));
        }
        let rng = SystemRandom::new();
        let private = EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
            .map_err(|_| Error::General("HPKE P-256 key generation failed".into()))?;
        let public = private
            .compute_public_key()
            .map_err(|_| Error::General("HPKE P-256 public key failed".into()))?;
        let peer = UnparsedPublicKey::new(&agreement::ECDH_P256, &pub_key.0);
        agreement::agree_ephemeral(private, &peer, |_| ())
            .map_err(|_| Error::General("HPKE P-256 agreement failed".into()))?;
        Ok((
            EncapsulatedSecret(public.as_ref().to_vec()),
            Box::new(NoopSealer),
        ))
    }

    fn open(
        &self,
        _enc: &EncapsulatedSecret,
        _info: &[u8],
        _aad: &[u8],
        _ciphertext: &[u8],
        _secret_key: &HpkePrivateKey,
    ) -> Result<Vec<u8>, Error> {
        Err(unsupported())
    }

    fn setup_opener(
        &self,
        _enc: &EncapsulatedSecret,
        _info: &[u8],
        _secret_key: &HpkePrivateKey,
    ) -> Result<Box<dyn HpkeOpener + 'static>, Error> {
        Err(unsupported())
    }

    fn generate_key_pair(&self) -> Result<(HpkePublicKey, HpkePrivateKey), Error> {
        Err(unsupported())
    }

    fn suite(&self) -> HpkeSuite {
        HpkeSuite {
            kem: HpkeKem::DHKEM_P256_HKDF_SHA256,
            sym: HpkeSymmetricCipherSuite {
                kdf_id: HpkeKdf::HKDF_SHA256,
                aead_id: HpkeAead::AES_128_GCM,
            },
        }
    }
}

/// The `EchMode::Grease` configuration for Chrome-compatible ClientHellos,
/// with a fresh valid placeholder P-256 key.
pub fn grease_mode() -> EchMode {
    let rng = SystemRandom::new();
    let private = EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .expect("P-256 key generation");
    let public = private.compute_public_key().expect("P-256 public key");
    EchMode::Grease(EchGreaseConfig::new(
        &SUITE,
        HpkePublicKey(public.as_ref().to_vec()),
    ))
}
