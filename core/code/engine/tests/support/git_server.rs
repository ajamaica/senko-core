//! Remotes for the git tests, all on this machine: a bare repository in the test's own
//! temporary folder reached by a `file://` URL, an HTTP server on `127.0.0.1` that runs the
//! machine's `git http-backend` behind Basic auth, and a TCP proxy in front of it that drops or
//! slows the connection. With the engine's `test-remote` feature, `http://127.0.0.1:<port>`
//! stands for GitHub and `http://localhost:<port>` for any other host.
#![allow(dead_code)]

use base64::Engine as _;
use git2::{Repository, RepositoryInitOptions, Signature};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

/// A bare repository at `path` whose HEAD names `main`.
pub fn bare(path: &Path) -> Repository {
    let mut opts = RepositoryInitOptions::new();
    opts.bare(true).initial_head("main");
    Repository::init_opts(path, &opts).unwrap()
}

/// The `file://` URL of a local repository.
pub fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Writes `count` commits on `branch` of the bare repository `repo` (each changing `file.txt`,
/// plus `extra` bytes of incompressible data in `blob.bin` on the first), straight into its
/// object store. Returns the last commit.
pub fn commits(repo: &Repository, branch: &str, count: usize, extra: usize) -> git2::Oid {
    let sig = Signature::now("Test", "test@example.com").unwrap();
    let refname = format!("refs/heads/{branch}");
    let mut parent = repo
        .find_reference(&refname)
        .ok()
        .and_then(|r| r.peel_to_commit().ok());
    let mut last = git2::Oid::ZERO_SHA1;
    let data = noise(extra, count as u64);
    for n in 0..count {
        let mut tree = repo
            .treebuilder(parent.as_ref().map(|p| p.tree().unwrap()).as_ref())
            .unwrap();
        let text = repo
            .blob(format!("commit {n} of {branch} {}\n", last).as_bytes())
            .unwrap();
        tree.insert("file.txt", text, 0o100644).unwrap();
        if n == 0 && extra > 0 {
            let blob = repo.blob(&data).unwrap();
            tree.insert("blob.bin", blob, 0o100644).unwrap();
        }
        let tree = repo.find_tree(tree.write().unwrap()).unwrap();
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        last = repo
            .commit(
                Some(&refname),
                &sig,
                &sig,
                &format!("commit {n}"),
                &tree,
                &parents,
            )
            .unwrap();
        parent = Some(repo.find_commit(last).unwrap());
    }
    last
}

/// Incompressible bytes, for packs of a known size.
pub fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut s = seed | 1;
    for byte in out.iter_mut() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        *byte = s as u8;
    }
    out
}

/// How the HTTP server answers.
#[derive(Clone, Default)]
pub struct Options {
    /// Every request must carry `Authorization: Basic x-access-token:<token>`; else 401.
    pub token: Option<String>,
    /// A 401 answer's body repeats the request: its URL and every header.
    pub echo: bool,
    /// After a request passes the auth check, answer 302 to this base URL + the request path.
    pub redirect_to: Option<String>,
}

/// What the HTTP server saw.
#[derive(Default, Debug)]
pub struct Seen {
    /// Every request: `METHOD url`.
    pub requests: Vec<String>,
    /// Every Authorization header, as sent.
    pub authorizations: Vec<String>,
    /// The user names of the Basic credentials that were accepted.
    pub users: Vec<String>,
    /// Every request that passed the auth check (all of them without a token): `METHOD url`.
    pub accepted: Vec<String>,
}

/// `git http-backend` served on `127.0.0.1:<port>` for the bare repositories under `root`
/// (`/<name>.git` is `<root>/<name>.git`). Stops when dropped.
pub struct HttpServer {
    pub port: u16,
    pub seen: Arc<Mutex<Seen>>,
    server: Arc<tiny_http::Server>,
    thread: Option<thread::JoinHandle<()>>,
}

impl HttpServer {
    pub fn start(root: &Path, options: Options) -> HttpServer {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let port = server.server_addr().to_ip().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (accept, record, root) = (server.clone(), seen.clone(), root.to_path_buf());
        let thread = thread::spawn(move || {
            for request in accept.incoming_requests() {
                let (record, root, options) = (record.clone(), root.clone(), options.clone());
                thread::spawn(move || serve(request, &root, &options, &record));
            }
        });
        HttpServer {
            port,
            seen,
            server,
            thread: Some(thread),
        }
    }

    /// `http://127.0.0.1:<port>/<name>`: the GitHub host under `test-remote`.
    pub fn github_url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }

    /// `http://localhost:<port>/<name>`: a host that is not GitHub.
    pub fn other_url(&self, name: &str) -> String {
        format!("http://localhost:{}/{name}", self.port)
    }

    pub fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn header(request: &tiny_http::Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn respond(request: tiny_http::Request, status: u16, headers: &[(&str, &str)], body: Vec<u8>) {
    let mut response = tiny_http::Response::from_data(body).with_status_code(status);
    for (name, value) in headers {
        response
            .add_header(tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap());
    }
    let _ = request.respond(response);
}

fn serve(mut request: tiny_http::Request, root: &Path, options: &Options, seen: &Mutex<Seen>) {
    let url = request.url().to_string();
    let authorization = header(&request, "Authorization");
    {
        let mut seen = seen.lock().unwrap();
        seen.requests.push(format!("{} {url}", request.method()));
        if let Some(a) = &authorization {
            seen.authorizations.push(a.clone());
        }
    }
    let mut user = "anonymous".to_string();
    if let Some(token) = &options.token {
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"))
        );
        if authorization.as_deref() != Some(expected.as_str()) {
            let body = if options.echo {
                let mut body = format!("401 for {} {url}\n", request.method());
                for h in request.headers() {
                    body.push_str(&format!("{}: {}\n", h.field, h.value));
                }
                body.into_bytes()
            } else {
                b"401".to_vec()
            };
            respond(
                request,
                401,
                &[
                    ("WWW-Authenticate", "Basic realm=\"test\""),
                    ("Content-Type", "text/plain"),
                ],
                body,
            );
            return;
        }
        user = "x-access-token".to_string();
        seen.lock().unwrap().users.push(user.clone());
    }
    seen.lock()
        .unwrap()
        .accepted
        .push(format!("{} {url}", request.method()));
    if let Some(base) = &options.redirect_to {
        let location = format!("{base}{url}");
        respond(request, 302, &[("Location", &location)], Vec::new());
        return;
    }
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let mut body = Vec::new();
    let _ = request.as_reader().read_to_end(&mut body);
    let mut command = Command::new("git");
    command
        .arg("http-backend")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", root)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("REQUEST_METHOD", request.method().as_str())
        .env("REMOTE_USER", &user)
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(kind) = header(&request, "Content-Type") {
        command.env("CONTENT_TYPE", kind);
    }
    if let Some(protocol) = header(&request, "Git-Protocol") {
        command.env("HTTP_GIT_PROTOCOL", protocol);
    }
    let mut child = command.spawn().expect("git http-backend runs");
    let mut stdin = child.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&body);
    });
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    let _ = writer.join();
    let _ = child.wait();
    // CGI: headers, a blank line, the body.
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| out.windows(2).position(|w| w == b"\n\n").map(|at| (at, 2)));
    let Some((at, gap)) = split else {
        respond(request, 500, &[], Vec::new());
        return;
    };
    let head = String::from_utf8_lossy(&out[..at]).to_string();
    let body = out[at + gap..].to_vec();
    let mut status = 200;
    let mut headers = Vec::new();
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("Status") {
            status = value
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(500);
        } else {
            headers.push((name.to_string(), value.to_string()));
        }
    }
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    respond(request, status, &headers, body);
}

/// How the proxy treats the bytes it forwards.
#[derive(Clone, Copy, Default)]
pub struct Flaky {
    /// Close every connection once this many bytes have gone from the server to the client.
    pub down_limit: Option<usize>,
    /// Close every connection once this many bytes have gone from the client to the server.
    pub up_limit: Option<usize>,
    /// Forward the server's bytes this many at a time, waiting `delay` between chunks.
    pub throttle: Option<(usize, Duration)>,
}

/// A TCP proxy on `127.0.0.1:<port>` in front of `127.0.0.1:<target>`. Byte counts are
/// totals over all its connections. Stops when dropped.
pub struct FlakyProxy {
    pub port: u16,
    pub down: Arc<AtomicUsize>,
    pub up: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl FlakyProxy {
    pub fn start(target: u16, flaky: Flaky) -> FlakyProxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (down, up) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let stop = Arc::new(AtomicBool::new(false));
        let (d, u, s) = (down.clone(), up.clone(), stop.clone());
        listener.set_nonblocking(true).unwrap();
        thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((client, _)) => {
                        client.set_nonblocking(false).unwrap();
                        let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else {
                            continue;
                        };
                        let (c2, s2) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                        let (d, u) = (d.clone(), u.clone());
                        thread::spawn(move || {
                            pipe(server, client, &d, flaky.down_limit, flaky.throttle)
                        });
                        thread::spawn(move || pipe(c2, s2, &u, flaky.up_limit, None));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        FlakyProxy {
            port,
            down,
            up,
            stop,
        }
    }

    pub fn github_url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }
}

impl Drop for FlakyProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn pipe(
    mut from: TcpStream,
    mut to: TcpStream,
    count: &AtomicUsize,
    limit: Option<usize>,
    throttle: Option<(usize, Duration)>,
) {
    let chunk = throttle.map_or(16 << 10, |(n, _)| n);
    let mut buf = vec![0u8; chunk];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let before = count.fetch_add(n, Ordering::SeqCst);
        let mut send = n;
        let over = limit.is_some_and(|limit| before + n > limit);
        if let Some(limit) = limit
            && over
        {
            send = limit.saturating_sub(before);
        }
        if to.write_all(&buf[..send]).is_err() {
            break;
        }
        if over {
            break;
        }
        if let Some((_, delay)) = throttle {
            thread::sleep(delay);
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}

/// A TCP listener that only counts the connections it gets (a proxy that must never be used).
pub struct Counter {
    pub port: u16,
    pub connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Counter {
    pub fn start() -> Counter {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (c, s) = (connections.clone(), stop.clone());
        thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok(_) => {
                        c.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Counter {
            port,
            connections,
            stop,
        }
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The folder for a test's bare repositories (the server's root and the `file://` root).
pub fn remotes(dir: &Path) -> PathBuf {
    let root = dir.join("remotes");
    std::fs::create_dir_all(&root).unwrap();
    root.canonicalize().unwrap()
}
