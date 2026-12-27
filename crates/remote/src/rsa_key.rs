// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Signing in with an RSA key file (#1030).
//!
//! russh signs with RSA keys through the `rsa` crate, which had a timing leak until 0.10.0
//! (RUSTSEC-2023-0071). Arke has it check servers' signatures only, where there is no secret to
//! leak (#2465). ring, which russh already uses for everything else, signs with RSA safely, so the
//! user's key is handed to it here. SHA-2 signatures only, with keys of 2048 bits or more: what
//! OpenSSH servers have taken since 7.2, and all they take by default since 8.8.

use base64::Engine as _;
use num_bigint::BigUint;
use ring::rsa::{KeyPair, KeyPairComponents, PublicKeyComponents};
use ring::signature::{RSA_PKCS1_SHA256, RSA_PKCS1_SHA512, RsaEncoding};
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::private::{KeypairData, RsaKeypair};
use russh::keys::ssh_key::public::{KeyData, RsaPublicKey};
use russh::keys::ssh_key::{Mpint, PrivateKey, PublicKey};
use russh::keys::{Algorithm, HashAlg};

use crate::error::RemoteError;

/// An RSA private key, ready to sign.
pub(crate) struct RsaKey {
    key: KeyPair,
    public: PublicKey,
}

fn bad(reason: impl std::fmt::Display) -> RemoteError {
    RemoteError::BadKey(format!("RSA: {reason}"))
}

impl RsaKey {
    /// The RSA key in the text of a PEM file without a passphrase (`BEGIN RSA PRIVATE KEY`,
    /// `BEGIN PRIVATE KEY`); `None` when it is another kind of file, which russh reads.
    pub(crate) fn from_pem(text: &str) -> Option<Result<Self, RemoteError>> {
        let der = |kind: &str| {
            let (_, rest) = text.split_once(&format!("-----BEGIN {kind}-----"))?;
            let (body, _) = rest.split_once("-----END ")?;
            let body: String = body.split_whitespace().collect();
            // A passphrase leaves headers (`DEK-Info: ...`) in the body, which don't decode.
            base64::engine::general_purpose::STANDARD.decode(body).ok()
        };
        if let Some(der) = der("RSA PRIVATE KEY") {
            return Some(KeyPair::from_der(&der).map_err(bad).and_then(Self::new));
        }
        // Any kind of key may be in this one.
        let key = KeyPair::from_pkcs8(&der("PRIVATE KEY")?);
        match key {
            Err(err) if err.to_string() == "WrongAlgorithm" => None,
            key => Some(key.map_err(bad).and_then(Self::new)),
        }
    }

    /// The RSA key in a key file russh has read; `None` for another kind of key.
    pub(crate) fn from_openssh(key: &PrivateKey) -> Option<Result<Self, RemoteError>> {
        let KeypairData::Rsa(pair) = key.key_data() else {
            return None;
        };
        Some(Self::from_pair(pair))
    }

    fn from_pair(pair: &RsaKeypair) -> Result<Self, RemoteError> {
        let number = |n: &Mpint| BigUint::from_bytes_be(n.as_bytes());
        let private = pair.private();
        let (d, p, q) = (
            number(private.d()),
            number(private.p()),
            number(private.q()),
        );
        let one = BigUint::from(1u8);
        if p <= one || q <= one {
            return Err(bad("invalid key"));
        }
        let parts = KeyPairComponents {
            public_key: PublicKeyComponents {
                n: number(pair.public().n()).to_bytes_be(),
                e: number(pair.public().e()).to_bytes_be(),
            },
            dP: (&d % (&p - &one)).to_bytes_be(),
            dQ: (&d % (&q - &one)).to_bytes_be(),
            qInv: number(private.iqmp()).to_bytes_be(),
            d: d.to_bytes_be(),
            p: p.to_bytes_be(),
            q: q.to_bytes_be(),
        };
        KeyPair::from_components(&parts)
            .map_err(bad)
            .and_then(Self::new)
    }

    fn new(key: KeyPair) -> Result<Self, RemoteError> {
        let parts: PublicKeyComponents<Vec<u8>> = key.public().into();
        let number = |bytes: &[u8]| Mpint::from_positive_bytes(bytes);
        let public = RsaPublicKey::new(number(&parts.e), number(&parts.n)).map_err(bad)?;
        Ok(Self {
            key,
            public: PublicKey::from(KeyData::Rsa(public)),
        })
    }

    pub(crate) const fn public(&self) -> &PublicKey {
        &self.public
    }

    /// The signature of `data` and its name in SSH.
    fn sign(&self, hash: HashAlg, data: &[u8]) -> Result<(&'static str, Vec<u8>), RemoteError> {
        let (name, encoding): (_, &'static dyn RsaEncoding) = match hash {
            HashAlg::Sha256 => ("rsa-sha2-256", &RSA_PKCS1_SHA256),
            _ => ("rsa-sha2-512", &RSA_PKCS1_SHA512),
        };
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                encoding,
                &ring::rand::SystemRandom::new(),
                data,
                &mut signature,
            )
            .map_err(|_unspecified| bad("signing failed"))?;
        Ok((name, signature))
    }
}

/// The connection ended while signing in.
impl From<russh::SendError> for RemoteError {
    fn from(_: russh::SendError) -> Self {
        Self::Lost
    }
}

impl russh::Signer for &RsaKey {
    type Error = RemoteError;

    /// `to_sign` with the signature after it, as an agent's answer is.
    fn auth_sign(
        &mut self,
        _: &AgentIdentity,
        hash: Option<HashAlg>,
        mut to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let text = |out: &mut Vec<u8>, bytes: &[u8]| {
            out.extend(u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
            out.extend(bytes);
        };
        let signed = self.sign(hash.unwrap_or(HashAlg::Sha512), &to_sign);
        std::future::ready(signed.map(|(name, signature)| {
            let mut blob = Vec::new();
            text(&mut blob, name.as_bytes());
            text(&mut blob, &signature);
            text(&mut to_sign, &blob);
            to_sign
        }))
    }
}

/// The hashes to sign an RSA key with, in order. `told`: what the server said it takes
/// (`server-sig-algs`), `None` when it didn't say, or not in time: then each is tried, SHA-2
/// first, as servers since OpenSSH 8.8 refuse SHA-1 (`None`).
#[expect(
    clippy::option_option,
    reason = "russh's own answer: not told, or told that only SHA-1 is taken"
)]
pub(crate) const fn hashes(told: Option<Option<HashAlg>>) -> &'static [Option<HashAlg>] {
    match told {
        Some(Some(HashAlg::Sha256)) => &[Some(HashAlg::Sha256)],
        Some(Some(_)) => &[Some(HashAlg::Sha512)],
        Some(None) => &[None],
        None => &[Some(HashAlg::Sha512), Some(HashAlg::Sha256), None],
    }
}

pub(crate) fn is_rsa(key: &PublicKey) -> bool {
    matches!(key.algorithm(), Algorithm::Rsa { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes a key file with OpenSSH's own tool; `None` where it isn't installed.
    fn make(dir: &std::path::Path, name: &str, more: &[&str]) -> Option<std::path::PathBuf> {
        let file = dir.join(name);
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-f"])
            .arg(&file)
            .args(if more.contains(&"ecdsa") {
                &[][..]
            } else {
                &["-t", "rsa", "-b", "2048"]
            })
            .args(more)
            .status()
            .ok()?;
        assert!(status.success(), "ssh-keygen made {name}");
        Some(file)
    }

    fn check(key: &RsaKey, file: &std::path::Path) {
        let public = std::fs::read_to_string(file.with_extension("pub")).unwrap();
        let public = PublicKey::from_openssh(&public).unwrap();
        assert_eq!(key.public().key_data(), public.key_data(), "{file:?}");
        for (hash, verify) in [
            (
                HashAlg::Sha256,
                &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            ),
            (
                HashAlg::Sha512,
                &ring::signature::RSA_PKCS1_2048_8192_SHA512,
            ),
        ] {
            let (_, signature) = key.sign(hash, b"data").unwrap();
            let parts: PublicKeyComponents<Vec<u8>> = key.key.public().into();
            parts.verify(verify, b"data", &signature).unwrap();
        }
    }

    /// The formats ssh-keygen writes, with and without a passphrase.
    #[test]
    fn rsa_key_files_sign() {
        let dir = tempfile::tempdir().unwrap();
        let Some(plain) = make(dir.path(), "plain", &["-N", ""]) else {
            return;
        };
        let locked = make(dir.path(), "locked", &["-N", "open sesame"]).unwrap();
        for (file, pass) in [(&plain, None), (&locked, Some("open sesame"))] {
            let text = std::fs::read_to_string(file).unwrap();
            assert!(RsaKey::from_pem(&text).is_none(), "russh reads this one");
            let key = russh::keys::load_secret_key(file, pass).unwrap();
            check(&RsaKey::from_openssh(&key).unwrap().unwrap(), file);
        }
        for (name, format) in [("pkcs1", "PEM"), ("pkcs8", "PKCS8")] {
            let file = make(dir.path(), name, &["-N", "", "-m", format]).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            check(&RsaKey::from_pem(&text).unwrap().unwrap(), &file);
        }
        // With a passphrase russh reads the first, and the key is still ring's to sign with. (The
        // second it can't: ssh-keygen locks it with HMAC-SHA1, which its reader doesn't take.)
        let file = make(
            dir.path(),
            "locked-pem",
            &["-N", "open sesame", "-m", "PEM"],
        );
        let file = file.unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(RsaKey::from_pem(&text).is_none(), "it is encrypted");
        let key = russh::keys::load_secret_key(&file, Some("open sesame")).unwrap();
        check(&RsaKey::from_openssh(&key).unwrap().unwrap(), &file);
        let other = ["-N", "", "-m", "PKCS8", "-t", "ecdsa"];
        let other = make(dir.path(), "ecdsa", &other).unwrap();
        let text = std::fs::read_to_string(other).unwrap();
        assert!(RsaKey::from_pem(&text).is_none(), "not an RSA key");
    }

    #[test]
    fn sha2_comes_first_when_the_server_did_not_say() {
        assert_eq!(hashes(None)[0], Some(HashAlg::Sha512));
        assert_eq!(hashes(None).last(), Some(&None));
        assert_eq!(hashes(Some(Some(HashAlg::Sha256))), [Some(HashAlg::Sha256)]);
        assert_eq!(hashes(Some(None)), [None], "an old server");
    }
}
