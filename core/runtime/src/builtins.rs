//! Built-in native commands: host Rust that replaces a guest process at exec, so the
//! hot inner work never runs through the interpreter. These are serviced inside the
//! runtime itself (see `native.rs`), so they behave identically through the CLI and
//! both mobile embedders with no platform code. They read guest stdin and write guest
//! stdout/stderr through the inherited descriptors, keeping pipes, redirection and
//! exit status. Only streaming, non-interactive commands belong here.
use sha2::{Digest, Sha256, Sha512};

/// The guest paths at which the built-ins are installed. Kept off busybox's own names
/// so nothing a script already calls changes behaviour; the agent calls these directly.
pub(crate) const COMMANDS: &[&str] = &["/usr/local/bin/senko-hash"];

/// Which built-in a job runs, resolved once from the stub path at exec.
pub(crate) enum Builtin {
    Hash(HashRun),
}

impl Builtin {
    /// Resolve the built-in for a stub path and its argv. `Err` is the exit code to
    /// report with a usage message already written to stderr by the caller.
    pub(crate) fn new(path: &str, args: &[String]) -> Result<Self, (u8, String)> {
        match path {
            "/usr/local/bin/senko-hash" => HashRun::new(args).map(Builtin::Hash),
            _ => Err((127, format!("senko: unknown built-in {path}\n"))),
        }
    }

    /// Feed a chunk of standard input.
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        match self {
            Builtin::Hash(run) => run.update(bytes),
        }
    }

    /// Produce the command's standard output after end of input, consuming the state.
    pub(crate) fn finish(self) -> Vec<u8> {
        match self {
            Builtin::Hash(run) => run.finish(),
        }
    }
}

enum Algorithm {
    Sha256(Box<Sha256>),
    Sha512(Box<Sha512>),
}

/// A streaming hash over stdin. The digest state is updated per chunk, so input of any
/// size costs constant memory. Output matches coreutils `<hex>  -` so it diffs against
/// busybox `sha256sum`/`sha512sum`.
pub(crate) struct HashRun {
    algorithm: Algorithm,
}

impl HashRun {
    fn new(args: &[String]) -> Result<Self, (u8, String)> {
        // args[0] is the command name; args[1] optionally selects the algorithm.
        let name = args.get(1).map(String::as_str).unwrap_or("sha256");
        let algorithm = match name {
            "sha256" => Algorithm::Sha256(Box::new(Sha256::new())),
            "sha512" => Algorithm::Sha512(Box::new(Sha512::new())),
            other => {
                return Err((2, format!("senko-hash: unsupported algorithm '{other}'; use sha256 or sha512\n")));
            }
        };
        if args.len() > 2 {
            return Err((2, "senko-hash: reads standard input; pass at most one algorithm\n".into()));
        }
        Ok(Self { algorithm })
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        match &mut self.algorithm {
            Algorithm::Sha256(h) => h.update(bytes),
            Algorithm::Sha512(h) => h.update(bytes),
        }
    }

    /// The final line written to stdout, consuming the hash state.
    pub(crate) fn finish(self) -> Vec<u8> {
        let hex = match self.algorithm {
            Algorithm::Sha256(h) => encode_hex(&h.finalize()),
            Algorithm::Sha512(h) => encode_hex(&h.finalize()),
        };
        let mut line = hex.into_bytes();
        line.extend_from_slice(b"  -\n");
        line
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap());
        out.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str], chunks: &[&[u8]]) -> Vec<u8> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let Builtin::Hash(mut hash) = Builtin::new("/usr/local/bin/senko-hash", &owned).unwrap();
        for chunk in chunks {
            hash.update(chunk);
        }
        hash.finish()
    }

    #[test]
    fn sha256_matches_coreutils_including_empty_and_chunked_input() {
        // Known vectors; the trailing "  -" mirrors `sha256sum` reading stdin.
        assert_eq!(run(&["senko-hash"], &[b""]), b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  -\n");
        assert_eq!(run(&["senko-hash", "sha256"], &[b"abc"]), b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  -\n");
        // Chunk boundaries must not change the digest.
        assert_eq!(run(&["senko-hash"], &[b"ab", b"c"]), run(&["senko-hash"], &[b"abc"]));
    }

    #[test]
    fn sha512_matches_coreutils() {
        assert_eq!(
            run(&["senko-hash", "sha512"], &[b"abc"]),
            b"ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f  -\n"
                .to_vec()
        );
    }

    #[test]
    fn unknown_algorithm_and_extra_arguments_are_usage_errors() {
        let argv: Vec<String> = ["senko-hash", "md5"].iter().map(|s| s.to_string()).collect();
        assert!(matches!(Builtin::new("/usr/local/bin/senko-hash", &argv), Err((2, _))));
        let argv: Vec<String> = ["senko-hash", "sha256", "extra"].iter().map(|s| s.to_string()).collect();
        assert!(matches!(Builtin::new("/usr/local/bin/senko-hash", &argv), Err((2, _))));
    }
}
