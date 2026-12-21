//! `X25519MLKEM768` (draft-ietf-tls-ecdhe-mlkem) as a rustls key-exchange
//! group: ML-KEM-768 client encapsulation key followed by an X25519 share,
//! and the shared secret is the concatenation of both secrets.

use alloc::boxed::Box;
use alloc::vec::Vec;

use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey};
use ring::rand::{SecureRandom, SystemRandom};

use super::{CIPHERTEXT_BYTES, PUBLIC_KEY_BYTES, SECRET_KEY_BYTES, decapsulate, keypair};
use crate::crypto::{ActiveKeyExchange, SharedSecret, SupportedKxGroup};
use crate::{Error, NamedGroup};

/// The ML-KEM-768 public key (encapsulation key) length.
const MLKEM_EK: usize = PUBLIC_KEY_BYTES;
/// X25519 public key length.
const X25519: usize = 32;
const CLIENT_SHARE: usize = MLKEM_EK + X25519;
const SERVER_SHARE: usize = CIPHERTEXT_BYTES + X25519;

/// The hybrid group singleton, registered first in the ring provider.
pub static X25519MLKEM768: &dyn SupportedKxGroup = &X25519MlKem768;

#[derive(Debug)]
struct X25519MlKem768;

struct Active {
    /// ML-KEM secret key (needed for decapsulation).
    decapsulation_key: [u8; SECRET_KEY_BYTES],
    /// Client share: ML-KEM encapsulation key || X25519 public key.
    share: Vec<u8>,
    x25519: EphemeralPrivateKey,
    x25519_public: [u8; X25519],
}

impl core::fmt::Debug for Active {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("X25519MlKem768Active").finish_non_exhaustive()
    }
}

impl SupportedKxGroup for X25519MlKem768 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let rng = SystemRandom::new();
        let mut coins = [0u8; 64];
        rng.fill(&mut coins)
            .map_err(|_| Error::General("ML-KEM randomness unavailable".into()))?;
        let (encapsulation_key, decapsulation_key) = keypair(&coins);

        let private = EphemeralPrivateKey::generate(&agreement::X25519, &rng)
            .map_err(|_| Error::General("X25519 key generation failed".into()))?;
        let public = private
            .compute_public_key()
            .map_err(|_| Error::General("X25519 public key failed".into()))?;
        let mut x25519_public = [0u8; X25519];
        x25519_public.copy_from_slice(public.as_ref());

        let mut share = Vec::with_capacity(CLIENT_SHARE);
        share.extend_from_slice(&encapsulation_key);
        share.extend_from_slice(&x25519_public);

        Ok(Box::new(Active {
            decapsulation_key,
            share,
            x25519: private,
            x25519_public,
        }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

impl ActiveKeyExchange for Active {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_pub_key.len() != SERVER_SHARE {
            return Err(Error::General(
                "X25519MLKEM768: wrong server share length".into(),
            ));
        }
        let mut ciphertext = [0u8; CIPHERTEXT_BYTES];
        ciphertext.copy_from_slice(&peer_pub_key[..CIPHERTEXT_BYTES]);
        let mlkem = decapsulate(&ciphertext, &self.decapsulation_key);
        let peer = UnparsedPublicKey::new(&agreement::X25519, &peer_pub_key[CIPHERTEXT_BYTES..]);
        agreement::agree_ephemeral(self.x25519, &peer, |x25519| {
            let mut secret = Vec::with_capacity(64);
            secret.extend_from_slice(&mlkem);
            secret.extend_from_slice(x25519);
            SharedSecret::from(&secret[..])
        })
        .map_err(|_| Error::General("X25519MLKEM768: X25519 agreement failed".into()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((NamedGroup::X25519, &self.x25519_public))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        let peer = UnparsedPublicKey::new(&agreement::X25519, peer_pub_key);
        agreement::agree_ephemeral(self.x25519, &peer, |x25519| {
            SharedSecret::from(x25519)
        })
        .map_err(|_| Error::General("X25519MLKEM768: X25519 agreement failed".into()))
    }
}
