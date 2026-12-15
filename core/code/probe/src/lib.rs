//! Size probe: what a git client (clone and push over HTTPS with libgit2) and an SSH client
//! (password login and one exec with russh) add to a device binary. Never linked into the apps and
//! never run; scripts/tests/test_senko_core_size.sh links these entry points and measures them.
//!
//! - `senko_code_probe_git` and `senko_code_probe_ssh` are what Senko Code's later git phase would
//!   link. Their C callers keep them, and everything they reach, through `-dead_strip` and
//!   `--gc-sections`.
//! - `senko_code_probe_baseline` reaches only the Rust standard library (files, sockets, threads,
//!   formatting), which libsenko_core already links. The size script subtracts its link from the
//!   others, so the probe's own copy of std is not counted.

use std::ffi::{CStr, c_char};
use std::path::Path;
use std::sync::Arc;

/// Reads a C string, or "" for null or invalid UTF-8.
///
/// # Safety
/// `text` is null or a NUL-terminated string that outlives the call.
unsafe fn text<'a>(text: *const c_char) -> &'a str {
    if text.is_null() {
        return "";
    }
    // SAFETY: the caller passes a NUL-terminated string that outlives the call.
    unsafe { CStr::from_ptr(text) }.to_str().unwrap_or("")
}

fn callbacks<'a>(user: &'a str, password: &'a str) -> git2::RemoteCallbacks<'a> {
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.credentials(move |_, from_url, _| git2::Cred::userpass_plaintext(from_url.unwrap_or(user), password));
    callbacks
}

fn clone_and_push(url: &str, path: &str, refspec: &str, user: &str, password: &str) -> Result<(), git2::Error> {
    let mut fetch = git2::FetchOptions::new();
    fetch.remote_callbacks(callbacks(user, password));
    let repository = git2::build::RepoBuilder::new().fetch_options(fetch).clone(url, Path::new(path))?;
    let mut remote = repository.find_remote("origin")?;
    let mut push = git2::PushOptions::new();
    push.remote_callbacks(callbacks(user, password));
    remote.push(&[refspec], Some(&mut push))
}

/// Clones `url` into `path`, then pushes `refspec` back to it. 0 on success, 1 on failure.
///
/// # Safety
/// Each argument is null or a NUL-terminated string that outlives the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn senko_code_probe_git(
    url: *const c_char,
    path: *const c_char,
    refspec: *const c_char,
    user: *const c_char,
    password: *const c_char,
) -> i32 {
    // SAFETY: the caller's contract.
    let (url, path, refspec, user, password) = unsafe { (text(url), text(path), text(refspec), text(user), text(password)) };
    i32::from(clone_and_push(url, path, refspec, user, password).is_err())
}

/// Uses russh's default server-key check, which refuses every key; a real client checks known
/// hosts here. The probe is never run, so only the code size matters.
struct Client;

impl russh::client::Handler for Client {
    type Error = russh::Error;
}

async fn exec(address: &str, user: &str, password: &str, command: &str) -> Result<i32, russh::Error> {
    let config = Arc::new(russh::client::Config::default());
    let mut session = russh::client::connect(config, address, Client).await?;
    if !session.authenticate_password(user, password).await?.success() {
        return Ok(-1);
    }
    let mut channel = session.channel_open_session().await?;
    channel.exec(true, command).await?;
    let mut status = -1;
    while let Some(message) = channel.wait().await {
        if let russh::ChannelMsg::ExitStatus { exit_status } = message {
            status = i32::try_from(exit_status).unwrap_or(-1);
        }
    }
    Ok(status)
}

/// Logs in to `address` ("host:port") with a password and runs `command`. Its exit status, or -1.
///
/// # Safety
/// Each argument is null or a NUL-terminated string that outlives the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn senko_code_probe_ssh(
    address: *const c_char,
    user: *const c_char,
    password: *const c_char,
    command: *const c_char,
) -> i32 {
    // SAFETY: the caller's contract.
    let (address, user, password, command) = unsafe { (text(address), text(user), text(password), text(command)) };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return -1;
    };
    runtime.block_on(exec(address, user, password, command)).unwrap_or(-1)
}

/// The Rust standard library only: reads `path`, connects to `address` and joins a thread.
///
/// # Safety
/// Each argument is null or a NUL-terminated string that outlives the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn senko_code_probe_baseline(path: *const c_char, address: *const c_char) -> i32 {
    // SAFETY: the caller's contract.
    let (path, address) = unsafe { (text(path).to_owned(), text(address).to_owned()) };
    let worker = std::thread::spawn(move || {
        let read = std::fs::read(&path).map(|bytes| bytes.len()).unwrap_or(0);
        let connected = std::net::TcpStream::connect(&address).is_ok();
        format!("{read} {connected}").len()
    });
    worker.join().map_or(-1, |length| i32::try_from(length).unwrap_or(-1))
}
