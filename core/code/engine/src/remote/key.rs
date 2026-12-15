//! The device's SSH key: Ed25519, made from the 32-byte seed the host keeps and lends through
//! the credential provider. Only its public half ever leaves the engine.

use crate::git::Credentials;
use crate::workspace::{Code, Error};
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, PublicKey};

/// Longest comment on the public key line.
pub const MAX_COMMENT_BYTES: usize = 64;

/// The OpenSSH form of a key's SHA-256 fingerprint: `SHA256:` and 43 characters of base64
/// without padding, as `ssh-keygen -l` prints it.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

pub(crate) fn no_seed() -> Error {
    Error::refused(Code::Auth, "this device has no SSH key yet")
}

/// The device's private key, from the provider's seed. `auth` when there is no seed. The seed's
/// copy is wiped when this returns; the key wipes its own copy when dropped.
pub(crate) fn device_key(creds: &dyn Credentials) -> Result<PrivateKey, Error> {
    let seed = creds.ssh_seed().ok_or_else(no_seed)?;
    Ok(PrivateKey::from(Ed25519Keypair::from_seed(&seed)))
}

/// The device's public key as an `authorized_keys` line (`ssh-ed25519 AAAA… <comment>`) and its
/// fingerprint. `comment` is 1 to 64 of `[A-Za-z0-9._@-]` (`badRequest` otherwise); `auth`
/// when the provider has no seed.
pub fn public_key(creds: &dyn Credentials, comment: &str) -> Result<(String, String), Error> {
    let comment_ok = !comment.is_empty()
        && comment.len() <= MAX_COMMENT_BYTES
        && comment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'-'));
    if !comment_ok {
        return Err(Error::refused(
            Code::BadRequest,
            "the key comment must be 1 to 64 of A-Z a-z 0-9 . _ @ -",
        ));
    }
    let key = device_key(creds)?;
    let mut public = key.public_key().clone();
    drop(key);
    public.set_comment(comment);
    let line = public
        .to_openssh()
        .map_err(|_| Error::Invalid("the public key could not be written".into()))?;
    Ok((line, fingerprint(&public)))
}
