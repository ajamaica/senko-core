//! The host's credential provider (`se_set_credential_provider`, `include/senko_code.h`): the one
//! way a credential reaches the engine. The engine asks at the moment of use, through
//! `HostCredentials`; the answer is copied into a `Zeroizing` buffer and the provider's `out`
//! buffer is zeroed at once, on every path. Nothing here logs, and no answer is ever put in an
//! `se_call` reply, job output or error text.

use senko_code_engine::git::{Credentials, Purpose};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use zeroize::{Zeroize, Zeroizing};

/// `SE_CRED_GITHUB_TOKEN`: the GitHub token, for an `https` remote on GitHub.
pub const SE_CRED_GITHUB_TOKEN: u32 = 1;
/// `SE_CRED_SSH_SEED`: the device's Ed25519 key seed (32 bytes).
pub const SE_CRED_SSH_SEED: u32 = 2;
/// The provider's `out` buffer: room for any token.
pub const CREDENTIAL_OUT_BYTES: usize = 4096;
/// Longest URL put in a request; a longer one is never sent.
const MAX_URL_BYTES: usize = 2048;

/// The host's callback. `request` is JSON (see the header); the provider writes at most
/// `out_cap` bytes to `out`, sets `*out_len`, and returns 0, or 1 for "none" (any other value
/// counts as "none" too).
pub type SeCredentialFn = unsafe extern "C" fn(
    kind: u32,
    request: *const u8,
    request_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32;

/// The registered callback as an address; 0 for none.
static PROVIDER: AtomicUsize = AtomicUsize::new(0);

/// Registers the host's credential provider (`NULL` removes it). It is called on an engine
/// job's thread with no bridge lock held, and for `SE_SSH_PUBLIC_KEY` on the caller's thread of
/// that `se_call`; it may block (a Keychain read) and must not call
/// `se_set_credential_provider` itself.
#[unsafe(no_mangle)]
pub extern "C" fn se_set_credential_provider(provider: Option<SeCredentialFn>) {
    PROVIDER.store(provider.map_or(0, |f| f as usize), Ordering::SeqCst);
}

fn provider() -> Option<SeCredentialFn> {
    match PROVIDER.load(Ordering::SeqCst) {
        0 => None,
        // SAFETY: a nonzero value was stored from a `SeCredentialFn` by the function above.
        address => Some(unsafe { std::mem::transmute::<usize, SeCredentialFn>(address) }),
    }
}

/// Asks the provider, with `out` as its buffer, and zeroes all of `out` before returning,
/// whatever the answer. Only the bytes the provider said it wrote, when it said "found" and
/// they fit, come back, in a buffer wiped when dropped. For tests: the engine goes through
/// `HostCredentials`, which passes a fresh buffer of `CREDENTIAL_OUT_BYTES`.
#[doc(hidden)]
pub fn __ask_into(kind: u32, request: &[u8], out: &mut [u8]) -> Option<Zeroizing<Vec<u8>>> {
    let provider = provider()?;
    let mut len = 0usize;
    // SAFETY: `request` and `out` are live for the call, `out` writable for `out.len()` bytes,
    // and `len` a valid place to write; the provider promises to stay inside `out_cap`.
    let status = unsafe {
        provider(
            kind,
            request.as_ptr(),
            request.len(),
            out.as_mut_ptr(),
            out.len(),
            &mut len,
        )
    };
    let answer = (status == 0 && len <= out.len()).then(|| {
        // Exactly `len` of capacity, so the copy never moves (and leaves no copy behind).
        let mut secret = Zeroizing::new(Vec::with_capacity(len));
        secret.extend_from_slice(&out[..len]);
        secret
    });
    out.zeroize();
    answer
}

fn ask(kind: u32, request: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(vec![0u8; CREDENTIAL_OUT_BYTES]);
    __ask_into(kind, request, &mut out)
}

/// The host's provider, for jobs of one project (0 for none, as a clone).
#[derive(Debug, Clone, Copy)]
pub struct HostCredentials {
    project: u64,
}

impl HostCredentials {
    pub fn new(project: u64) -> Self {
        Self { project }
    }
}

impl Credentials for HostCredentials {
    /// Asks only for a URL that is `https` (plain `http` to a loopback test server), names
    /// `host`, and has no user name, password, query, fragment, space or control character.
    /// The host's provider checks the host again and answers only for GitHub.
    fn github_token(&self, url: &str, host: &str, purpose: Purpose) -> Option<Zeroizing<String>> {
        if purpose == Purpose::Ssh {
            return None;
        }
        let host = token_host(url, host)?;
        let request = serde_json::to_vec(&json!({
            "kind": "githubToken",
            "url": url,
            "host": host,
            "purpose": purpose,
            "project": self.project,
        }))
        .ok()?;
        let mut bytes = ask(SE_CRED_GITHUB_TOKEN, &request)?;
        // A token is printable ASCII: no space, control character or other byte that could
        // end up somewhere it does not belong.
        if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_graphic) {
            return None;
        }
        // Moves the buffer (no copy); ASCII is UTF-8, so the error arm is never taken.
        match String::from_utf8(std::mem::take(&mut *bytes)) {
            Ok(token) => Some(Zeroizing::new(token)),
            Err(error) => {
                error.into_bytes().zeroize();
                None
            }
        }
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        let request = serde_json::to_vec(&json!({
            "kind": "sshSeed",
            "purpose": Purpose::Ssh,
            "project": self.project,
        }))
        .ok()?;
        let bytes = ask(SE_CRED_SSH_SEED, &request)?;
        let mut seed = Zeroizing::new([0u8; 32]);
        if bytes.len() != seed.len() {
            return None;
        }
        seed.copy_from_slice(&bytes);
        Some(seed)
    }
}

/// The lowercase host of `url` when it may carry a token for `host`: `https://` (or `http://` to
/// a loopback address, for test servers), an authority without `@`, a host equal to `host`
/// without regard to case, any port, and no query, fragment, space or control character.
fn token_host(url: &str, host: &str) -> Option<String> {
    if url.len() > MAX_URL_BYTES
        || host.is_empty()
        || url
            .bytes()
            .any(|b| b.is_ascii_control() || b == b' ' || b == b'?' || b == b'#' || b == b'\\')
    {
        return None;
    }
    let (plain, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (false, rest)
    } else {
        (true, url.strip_prefix("http://")?)
    };
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') {
        return None;
    }
    let name = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let name = name.to_ascii_lowercase();
    if name.is_empty() || name != host.to_ascii_lowercase() {
        return None;
    }
    if plain && !matches!(name.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return None;
    }
    Some(name)
}
