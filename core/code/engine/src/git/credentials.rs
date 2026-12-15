//! Credentials the host lends the engine at the moment of use: the GitHub token for an HTTPS
//! remote on GitHub, and the device's SSH key seed. The host keeps them (Keychain, Android
//! Keystore); the bridge's provider (`se_set_credential_provider`) fetches them for one use into
//! `Zeroizing` buffers, wiped when dropped. They never go into `se_call` output, job output,
//! error text, logs, project files or a runtime environment.

use serde::Serialize;
use zeroize::Zeroizing;

/// What a credential is for, as the host's provider sees it (`"purpose"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Clone,
    Fetch,
    Pull,
    Push,
    Ssh,
}

/// Where the engine gets credentials. `None` means "none": the operation goes on without (an
/// anonymous clone) or fails as an authentication failure.
pub trait Credentials: Send + Sync {
    /// The GitHub token for `url`, the remote URL the engine is about to use (never with a
    /// user name, password, query or fragment), whose host is `host` (lowercase, no port). The
    /// host's provider gives it only for `https` URLs on GitHub.
    fn github_token(&self, url: &str, host: &str, purpose: Purpose) -> Option<Zeroizing<String>>;

    /// The device's Ed25519 key seed.
    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>>;
}

/// No credentials at all (anonymous operations, and tests).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCredentials;

impl Credentials for NoCredentials {
    fn github_token(&self, _: &str, _: &str, _: Purpose) -> Option<Zeroizing<String>> {
        None
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        None
    }
}
