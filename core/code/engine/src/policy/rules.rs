//! The per-command rules: what each command name risks, given its arguments.

use super::parse::{Parsed, Pipe, Word};
use super::{Classifier, Ctx, Risk, Run, Stdin};

use Risk::*;

/// Shells whose `-c` strings and scripts are read as POSIX shell.
const SH_FAMILY: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "ash",
    "zsh",
    "ksh",
    "mksh",
    "pdksh",
    "yash",
    "posh",
    "lksh",
    "hush",
    "rbash",
    "ksh93",
    "bash-static",
];
/// Shells with another syntax: never followed.
const OTHER_SHELLS: &[&str] = &[
    "fish",
    "csh",
    "tcsh",
    "nu",
    "nush",
    "elvish",
    "xonsh",
    "pwsh",
    "powershell",
    "rc",
    "es",
    "osh",
    "ysh",
    "oil",
];
const DELETE: &[&str] = &[
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "truncate",
    "srm",
    "wipe",
    "trash",
    "trash-put",
];
/// Wrappers that run the rest of their arguments as a command.
const WRAPPERS: &[&str] = &[
    "sudo",
    "doas",
    "env",
    "command",
    "builtin",
    "exec",
    "nohup",
    "time",
    "nice",
    "ionice",
    "timeout",
    "stdbuf",
    "xargs",
    "setsid",
    "chronic",
    "unbuffer",
    "caffeinate",
    "fakeroot",
    "flock",
    "chroot",
    "strace",
    "ltrace",
    "noglob",
    "nocorrect",
    "-",
    "busybox",
    "toybox",
    "coproc",
    "watch",
    "su",
    "runuser",
    "script",
    "sg",
    "hyperfine",
    "parallel",
    "tini",
    "dumb-init",
    "catchsegv",
    "valgrind",
    "eval",
    "source",
    ".",
    "trap",
];
const INTERPRETERS: &[&str] = &[
    "python",
    "python2",
    "python3",
    "pypy",
    "pypy3",
    "node",
    "nodejs",
    "perl",
    "ruby",
    "php",
    "lua",
    "luajit",
    "rscript",
    "r",
    "julia",
    "osascript",
    "tclsh",
    "wish",
    "expect",
    "groovy",
    "scala",
    "jshell",
    "irb",
    "ts-node",
    "tsx",
    "bun",
    "deno",
    "swift",
];
const PACKAGE_MANAGERS: &[&str] = &[
    "apk",
    "apt",
    "apt-get",
    "aptitude",
    "dpkg",
    "pip",
    "pip3",
    "pipx",
    "uv",
    "uvx",
    "npm",
    "npx",
    "pnpm",
    "pnpx",
    "yarn",
    "bunx",
    "gem",
    "cargo",
    "go",
    "brew",
    "conda",
    "mamba",
    "micromamba",
    "composer",
    "poetry",
    "pipenv",
    "pdm",
    "bundle",
    "bundler",
    "dotnet",
    "pod",
    "luarocks",
    "cpan",
    "cpanm",
    "opam",
    "cabal",
    "stack",
    "mix",
    "nix-env",
    "nix",
    "dnf",
    "yum",
    "microdnf",
    "zypper",
    "pacman",
    "yay",
    "paru",
    "snap",
    "flatpak",
    "port",
    "pkg",
    "opkg",
    "rpm",
    "rustup",
    "corepack",
    "nvm",
    "pyenv",
    "rbenv",
    "asdf",
    "mise",
    "rtx",
    "volta",
    "sdk",
];
/// Builtins that take variable names, which may carry a subscript that is evaluated.
const VAR_BUILTINS: &[&str] = &[
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "read",
    "unset",
    "getopts",
    "wait",
    "mapfile",
    "readarray",
    "printf",
];
/// The allowlist of tools that read, search, print or copy and never run their arguments:
/// free with any arguments, except the options `free_tool` checks. Writes are recorded.
pub(super) const FREE: &[&str] = &[
    "echo",
    "cat",
    "tac",
    "ls",
    "dir",
    "vdir",
    "pwd",
    "true",
    "false",
    ":",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "ack",
    "head",
    "tail",
    "wc",
    "sort",
    "uniq",
    "cut",
    "tr",
    "diff",
    "cmp",
    "comm",
    "paste",
    "join",
    "fold",
    "fmt",
    "nl",
    "od",
    "hexdump",
    "xxd",
    "base64",
    "base32",
    "md5",
    "md5sum",
    "sha1sum",
    "sha224sum",
    "sha256sum",
    "sha384sum",
    "sha512sum",
    "shasum",
    "cksum",
    "b2sum",
    "file",
    "stat",
    "du",
    "df",
    "mkdir",
    "touch",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "date",
    "cal",
    "uname",
    "hostname",
    "whoami",
    "id",
    "groups",
    "man",
    "which",
    "whereis",
    "type",
    "jobs",
    "kill",
    "pkill",
    "killall",
    "pgrep",
    "ps",
    "sleep",
    "seq",
    "yes",
    "expr",
    "jq",
    "less",
    "more",
    "tree",
    "column",
    "rev",
    "strings",
    "iconv",
    "printenv",
    "locale",
    "tput",
    "clear",
    "stty",
    "tty",
    "nproc",
    "uptime",
    "free",
    "mktemp",
    "chmod",
    "sync",
    "shift",
    "set",
    "shopt",
    "exit",
    "return",
    "break",
    "continue",
    "umask",
    "ulimit",
    "times",
    "dirs",
    "disown",
    "history",
    "tee",
    "cp",
    "mv",
    "ln",
    "install",
    "dd",
    "patch",
    "unzip",
    "gzip",
    "gunzip",
    "zcat",
    "bzip2",
    "bunzip2",
    "xz",
    "unxz",
    "zstd",
    "test",
    "[",
    "ping",
    "dig",
    "nslookup",
    "host",
    "split",
    "csplit",
    "shuf",
    "numfmt",
];

/// Variables that change what a later command runs or loads.
pub(super) fn dangerous_variable(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "PATH",
        "BASH_ENV",
        "ENV",
        "HOME",
        "IFS",
        "SHELLOPTS",
        "BASHOPTS",
        "PS1",
        "PS2",
        "PS3",
        "PS4",
        "PROMPT_COMMAND",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "MANPAGER",
        "LESSOPEN",
        "LESSCLOSE",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PYTHONSTARTUP",
        "PYTHONPATH",
        "PYTHONHOME",
        "PERL5OPT",
        "PERL5LIB",
        "PERLLIB",
        "RUBYOPT",
        "RUBYLIB",
        "ZDOTDIR",
        "SHELL",
        "FPATH",
        "CDPATH",
        "SSH_ASKPASS",
        "SUDO_ASKPASS",
        "BROWSER",
        "TMPDIR",
        "MAKEFLAGS",
        "MFLAGS",
        "EXECIGNORE",
        "GLOBIGNORE",
        "HISTFILE",
    ];
    const PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_", "XDG_", "BASH_FUNC_", "NPM_CONFIG_"];
    EXACT.contains(&name)
        || PREFIXES.iter().any(|p| name.starts_with(p))
        || name.to_ascii_lowercase().starts_with("npm_config_")
}

/// The command name of an absolute path in a system folder (`/usr/bin/git` → `git`); `None`
/// for any other absolute path, which may be a file in the project.
pub(super) fn system_binary(path: &str) -> Option<&str> {
    const DIRS: &[&str] = &[
        "/bin",
        "/usr/bin",
        "/usr/local/bin",
        "/sbin",
        "/usr/sbin",
        "/usr/local/sbin",
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/usr/libexec/git-core",
        "/usr/lib/git-core",
    ];
    let (dir, base) = path.rsplit_once('/')?;
    let dir = if dir.is_empty() { "/" } else { dir };
    (DIRS.contains(&dir) && !base.is_empty()).then_some(base)
}

/// A tool in `node_modules/.bin` that runs by its own rule (`eslint`, `tsc`, …).
pub(super) fn project_bin(name: &str) -> bool {
    matches!(
        name,
        "tsc"
            | "eslint"
            | "prettier"
            | "jest"
            | "vitest"
            | "mocha"
            | "vite"
            | "next"
            | "webpack"
            | "rollup"
            | "esbuild"
            | "turbo"
            | "nx"
            | "biome"
            | "stylelint"
    )
}

/// A name in a virtualenv's `bin` folder that would shadow an allowlisted command once the
/// folder is first on PATH.
pub(super) fn shadows_allowlisted(name: &str) -> bool {
    FREE.contains(&name)
        || SH_FAMILY.contains(&name)
        || WRAPPERS.contains(&name)
        || DELETE.contains(&name)
        || VAR_BUILTINS.contains(&name)
        || matches!(
            name,
            "git"
                | "gh"
                | "hub"
                | "find"
                | "sed"
                | "awk"
                | "tar"
                | "zip"
                | "rsync"
                | "curl"
                | "wget"
                | "make"
                | "cargo"
                | "go"
                | "npm"
                | "pnpm"
                | "yarn"
                | "node"
                | "gio"
                | "[["
        )
}

/// Names whose risk depends on arguments `xargs` or `find -exec` add.
pub(super) fn sensitive(name: &str) -> bool {
    !DELETE.contains(&name) && known(name)
}

fn known(name: &str) -> bool {
    let base = unversioned(name);
    [
        SH_FAMILY,
        OTHER_SHELLS,
        WRAPPERS,
        INTERPRETERS,
        PACKAGE_MANAGERS,
    ]
    .iter()
    .any(|list| list.contains(&name) || list.contains(&base))
        || DELETE.contains(&name)
        || matches!(
            name,
            "git" | "hub" | "gh" | "find" | "rsync" | "tar" | "zip" | "gio"
        )
        || name.starts_with("git-")
}

/// `python3.12` → `python`, `pip3` → `pip`.
pub(super) fn unversioned(name: &str) -> &str {
    name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
}

/// A script's `#!` line names a POSIX shell, or there is none (the kernel hands it to `sh`).
pub(super) fn shell_shebang(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("#!") else {
        return true;
    };
    let line = rest.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let Some(mut interp) = parts.next().map(base) else {
        return false;
    };
    if interp == "env" {
        match parts.next() {
            Some(p) if !p.starts_with('-') => interp = base(p),
            _ => return false,
        }
    }
    SH_FAMILY.contains(&interp)
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether this command downloads (`curl`, `wget`, …).
pub(super) fn fetches(words: &[Word]) -> bool {
    const FETCH: &[&str] = &[
        "curl", "wget", "fetch", "aria2c", "http", "https", "xh", "lynx",
    ];
    words
        .iter()
        .any(|w| FETCH.contains(&base(&w.text).to_ascii_lowercase().as_str()))
}

/// Whether a download feeds this pipeline stage, directly or through earlier stages.
pub(super) fn pipeline_fetches(p: &Parsed, mut j: usize) -> bool {
    for _ in 0..p.cmds.len() {
        let cmd = &p.cmds[j];
        if fetches(&cmd.words) {
            return true;
        }
        match cmd.pipe {
            Pipe::From(k) if k < j => j = k,
            _ => return false,
        }
    }
    false
}

/// `cat FILE` with one file and no options: the file, for `cat x | sh`.
pub(super) fn cat_one_file(words: &[Word]) -> Option<&Word> {
    match words {
        [cat, file] if cat.lit() == Some("cat") && !file.text.starts_with('-') => Some(file),
        _ => None,
    }
}

pub(super) fn lit_args(args: &[Word]) -> Vec<&str> {
    args.iter().map(|a| a.text.as_str()).collect()
}

pub(super) fn any_dynamic(args: &[Word]) -> bool {
    args.iter().any(|a| a.lit().is_none())
}

/// A short-option cluster (`-xfd`, not `--x`).
pub(super) fn cluster(t: &str) -> Option<&str> {
    (t.len() > 1 && t.starts_with('-') && !t.starts_with("--")).then(|| &t[1..])
}

/// Whether a short cluster sets `flag` before any option in `valued` (which takes the rest).
pub(super) fn cluster_has(t: &str, flag: char, valued: &str) -> bool {
    let Some(c) = cluster(t) else { return false };
    for ch in c.chars() {
        if ch == flag {
            return true;
        }
        if valued.contains(ch) {
            return false;
        }
    }
    false
}

/// The index of the first argument after the options. `valued`: short options that take a
/// value; `long_valued`: long ones that take the next word when written without `=`.
fn after_options(args: &[Word], valued: &str, long_valued: &[&str]) -> usize {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.dynamic {
            return i;
        }
        let t = a.text.as_str();
        if t == "--" {
            return i + 1;
        }
        if t.starts_with("--") && t.len() > 2 {
            i += if !t.contains('=') && long_valued.contains(&t) {
                2
            } else {
                1
            };
            continue;
        }
        if let Some(c) = cluster(t) {
            let mut takes = false;
            for (k, ch) in c.char_indices() {
                if valued.contains(ch) {
                    takes = k + ch.len_utf8() == c.len();
                    break;
                }
            }
            i += if takes { 2 } else { 1 };
            continue;
        }
        return i;
    }
    args.len()
}

pub(super) fn has_any(args: &[&str], options: &[&str]) -> bool {
    args.iter().any(|a| {
        options
            .iter()
            .any(|o| a == o || (o.starts_with("--") && a.starts_with(&format!("{o}="))))
    })
}

/// `/tmp/<name>`: one name right under /tmp, so no link inside /tmp leads elsewhere.
fn tmp_name(w: &Word) -> bool {
    w.lit().is_some_and(tmp_path)
}

pub(super) fn tmp_path(t: &str) -> bool {
    t.strip_prefix("/tmp/")
        .is_some_and(|n| !n.is_empty() && !n.contains('/') && n != "." && n != "..")
}

/// Environment variables that change nothing about what a command runs, free anywhere
/// (before any command, in `export`, `env`, `declare -x`). `GIT_PAGER`/`PAGER` only as `cat` or
/// empty, `GIT_TERMINAL_PROMPT` only as `0`.
pub(super) fn env_allowed(name: &str, value: Option<&str>) -> bool {
    const FREE: &[&str] = &[
        "LANG",
        "LANGUAGE",
        "TZ",
        "TERM",
        "COLUMNS",
        "LINES",
        "NO_COLOR",
        "FORCE_COLOR",
        "CLICOLOR",
        "CLICOLOR_FORCE",
        "CI",
        "DEBUG",
        "NODE_ENV",
        "RUST_LOG",
        "RUST_BACKTRACE",
        "RUST_LIB_BACKTRACE",
        "CARGO_TERM_COLOR",
        "PYTHONUNBUFFERED",
        "PYTHONDONTWRITEBYTECODE",
        "PYTHONHASHSEED",
        "PYTHONIOENCODING",
        "GOOS",
        "GOARCH",
        "CGO_ENABLED",
        "PORT",
        "HOST",
        "VERBOSE",
        "LOG_LEVEL",
        "NODE_NO_WARNINGS",
        "TF_CPP_MIN_LOG_LEVEL",
    ];
    if FREE.contains(&name) || name.starts_with("LC_") {
        return true;
    }
    match name {
        "GIT_PAGER" | "PAGER" => matches!(value, Some("cat" | "")),
        "GIT_TERMINAL_PROMPT" => value == Some("0"),
        _ => false,
    }
}

/// A shell variable, not exported, that no program reads from its environment: lower case,
/// and not a proxy or package-manager setting.
pub(super) fn plain_shell_var(name: &str) -> bool {
    !matches!(
        name,
        "path" | "fpath" | "cdpath" | "manpath" | "module_path" | "mailpath" | "fignore" | "psvar"
    ) && name.bytes().any(|b| b.is_ascii_lowercase())
        && !name.bytes().any(|b| b.is_ascii_uppercase())
        && !name.contains("proxy")
        && !["npm_config_", "yarn_", "pnpm_", "bun_", "pip_", "uv_"]
            .iter()
            .any(|p| name.starts_with(p))
}

/// The command name a word names, for the variable rule (`./gradlew` → `gradlew`).
pub(super) fn head_name(raw: &str) -> String {
    let raw = raw.strip_prefix('=').unwrap_or(raw);
    raw.rsplit('/').next().unwrap_or(raw).to_string()
}

/// Commands that run the project's own code (builds, tests, scripts), with the subcommand
/// that does: any variable may come before them, since that code can do anything anyway. Not
/// their fetch, read or config subcommands (`go mod download`, `npm ls`, `cargo doc --open`),
/// and not compilers (their variables pick programs to run).
pub(super) fn project_runner(name: &str, args: &[Word]) -> bool {
    let texts: Vec<&str> = args.iter().map(|a| a.text.as_str()).collect();
    if texts.len() == 1
        && matches!(
            texts[0],
            "--version" | "-v" | "-V" | "--help" | "-h" | "help" | "version"
        )
    {
        return false;
    }
    let sub = texts
        .iter()
        .find(|t| !t.starts_with('-') && !t.starts_with('+'))
        .copied();
    const WHOLE: &[&str] = &[
        "make",
        "gmake",
        "gradle",
        "gradlew",
        "xcodebuild",
        "ninja",
        "pytest",
        "py.test",
        "tsc",
        "eslint",
        "prettier",
        "jest",
        "vitest",
        "mocha",
        "rspec",
        "tox",
        "nox",
        "rake",
    ];
    if WHOLE.contains(&name) {
        return true;
    }
    match unversioned(name) {
        "cargo" => matches!(
            sub,
            Some(
                "build"
                    | "b"
                    | "test"
                    | "t"
                    | "check"
                    | "c"
                    | "run"
                    | "r"
                    | "bench"
                    | "clippy"
                    | "nextest"
            )
        ),
        "go" => matches!(sub, Some("build" | "test" | "run" | "vet")),
        "npm" => matches!(
            sub,
            Some("run" | "run-script" | "test" | "t" | "tst" | "start" | "stop" | "restart")
        ),
        "pnpm" | "yarn" | "bun" => sub.is_some_and(|s| {
            matches!(s, "run" | "run-script" | "test" | "t" | "start")
                || [
                    "build",
                    "dev",
                    "lint",
                    "format",
                    "typecheck",
                    "check",
                    "serve",
                    "preview",
                    "watch",
                    "compile",
                    "e2e",
                    "coverage",
                ]
                .contains(&s)
        }),
        "deno" => matches!(sub, Some("run" | "test" | "task")),
        "swift" | "dotnet" => matches!(sub, Some("build" | "test" | "run")),
        "mix" => matches!(sub, Some("test" | "compile" | "run")),
        "mvn" => sub.is_some_and(|s| !s.starts_with("dependency:")),
        "cmake" => texts.contains(&"--build"),
        // An interpreter running a script file.
        "python" | "pypy" | "node" | "nodejs" | "ruby" | "perl" | "php" => sub.is_some(),
        _ => false,
    }
}

/// `git -c` and `git config` keys that change nothing about what git runs.
pub(super) fn benign_git_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    const EXACT: &[&str] = &[
        "user.name",
        "user.email",
        "init.defaultbranch",
        "core.autocrlf",
        "core.filemode",
        "core.ignorecase",
        "core.quotepath",
        "core.safecrlf",
        "push.autosetupremote",
        "merge.conflictstyle",
        "fetch.prune",
        "commit.gpgsign",
        "tag.gpgsign",
        "log.date",
        "diff.renames",
        "column.ui",
    ];
    EXACT.contains(&key.as_str()) || key.starts_with("color.") || key.starts_with("advice.")
}

impl Classifier {
    /// Default-deny: a command is free only when its name is on one of these lists and the rule
    /// for it understands every option it was given. Anything else is `Unparsed`, plus what a
    /// loose look at its arguments finds, so the card can name it.
    pub(super) fn dispatch(&mut self, ctx: Ctx<'_>, name: &str, args: &[Word]) {
        if let Some(sub) = name.strip_prefix("git-") {
            return self.git_subcommand(ctx, sub, args);
        }
        match name {
            "!" | "{" | "}" | "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "fi"
            | "done" | "esac" => self.run(ctx, args),
            "git" => self.git(ctx, args),
            "hub" => self.hub(ctx, args),
            "gh" => self.gh(args),
            "find" => self.find(ctx, args),
            "rsync" => self.rsync(args),
            "tar" => self.tar(args),
            "zip" => self.zip(args),
            "gio"
                if args
                    .first()
                    .and_then(Word::lit)
                    .is_some_and(|t| t == "trash" || t == "remove") =>
            {
                self.add(DeleteFiles)
            }
            "awk" | "gawk" | "mawk" | "nawk" => self.awk(args),
            "sed" | "gsed" => self.sed(args),
            "cd" | "pushd" => {
                let arg = args
                    .iter()
                    .find(|a| !(a.lit().is_some_and(|t| t.starts_with('-') && t != "-")));
                self.change_dir(arg);
            }
            "popd" => self.change_dir(None),
            "alias" if !args.is_empty() => self.unparsed(),
            "alias" | "unalias" => {}
            "hash" if args.iter().any(|a| a.text.starts_with("-p")) => self.unparsed(),
            "hash" => {}
            "let" => {
                if args.iter().any(|a| {
                    a.dynamic
                        || !a
                            .text
                            .bytes()
                            .all(|b| b"0123456789 +-*/%<>=!&|^~?:,()".contains(&b))
                }) {
                    self.unparsed();
                }
            }
            "test" | "[" if args.iter().any(|a| a.text == "-v" || a.text == "-R") => {
                self.unparsed()
            }
            // `[[` is a command to dash, so `||`/`&&` inside it were already split into the
            // commands they are; what is left is a test, free unless it evaluates names.
            "[[" => self.dbracket(args),
            _ if VAR_BUILTINS.contains(&name) => self.var_builtin(name, args),
            _ if DELETE.contains(&name) => self.delete(name, args, ctx.extra),
            _ if SH_FAMILY.contains(&name) => self.shell(ctx, args),
            _ if WRAPPERS.contains(&name) => self.wrapper(ctx, name, args),
            _ if FREE.contains(&name) => self.free_tool(name, args),
            _ if self.tool(ctx, name, args) => {}
            _ => {
                // Unknown names, other shells, editors, ssh, dc, unknown wrappers.
                self.unparsed();
                self.unknown(ctx, args);
            }
        }
    }

    /// `[[ … ]]` in bash: arithmetic comparisons evaluate their operands (whose subscripts run
    /// substitutions), and `-v` evaluates a subscript.
    fn dbracket(&mut self, words: &[Word]) {
        const ARITH: &[&str] = &["-eq", "-ne", "-lt", "-le", "-gt", "-ge"];
        let number = |w: Option<&Word>| {
            w.is_some_and(|w| {
                w.safe_number
                    || w.lit().is_some_and(|t| {
                        let t = t.strip_prefix('-').unwrap_or(t);
                        !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
                    })
            })
        };
        for (k, w) in words.iter().enumerate() {
            if w.quoted || w.dynamic {
                continue;
            }
            let t = w.text.as_str();
            if t == "-v" || t == "-R" {
                self.unparsed();
            }
            if ARITH.contains(&t)
                && !(k > 0 && number(words.get(k - 1)) && number(words.get(k + 1)))
            {
                self.unparsed();
            }
        }
    }

    /// Free tools; a few have options that run a program or write a file.
    fn free_tool(&mut self, name: &str, args: &[Word]) {
        let texts = lit_args(args);
        let any = |f: &dyn Fn(&str) -> bool| texts.iter().any(|t| f(t));
        match name {
            "rg" if any(&|t| t.starts_with("--pre")) => self.unparsed(),
            "ag" | "ack" if any(&|t| t.starts_with("--pager")) => self.unparsed(),
            "sort" => {
                if any(&|t| t.starts_with("--compress-program")) {
                    self.unparsed();
                }
                self.writer(name, args);
            }
            // `set -a` exports every later assignment.
            "set" if any(&|t| t == "allexport" || cluster_has(t, 'a', "o")) => self.unparsed(),
            "less" | "more" | "man" if any(&|t| t.starts_with('-') || t.starts_with('+')) => {
                self.unparsed()
            }
            "uniq" | "xxd" | "iconv" | "base64" | "base32" | "od" | "hexdump" => {
                let operands: Vec<&Word> =
                    args.iter().filter(|a| !a.text.starts_with('-')).collect();
                if matches!(name, "uniq" | "xxd") && operands.len() >= 2 {
                    self.write_to(operands.get(1).copied());
                } else if operands.len() >= 2 || any(&|t| t == "-o" || t.starts_with("--output")) {
                    self.write_unknown();
                }
                if let Some(k) = args.iter().position(|a| a.text == "-o") {
                    self.write_to(args.get(k + 1));
                }
            }
            "split" | "csplit" => {
                // The output prefix: `split FILE PREFIX`, `csplit -f PREFIX`.
                let mut prefix = None;
                let mut operands = Vec::new();
                let mut k = 0;
                while k < args.len() {
                    let t = args[k].text.as_str();
                    if t == "-f" || t == "--prefix" {
                        prefix = args.get(k + 1);
                        k += 2;
                        continue;
                    }
                    if matches!(
                        t,
                        "-b" | "-l"
                            | "-n"
                            | "-a"
                            | "-C"
                            | "-d"
                            | "-t"
                            | "-e"
                            | "--suffix-length"
                            | "--bytes"
                            | "--lines"
                            | "--number"
                            | "--additional-suffix"
                            | "--separator"
                            | "--suffix-format"
                            | "-x"
                    ) {
                        k += 2;
                        continue;
                    }
                    if !t.starts_with('-') {
                        operands.push(&args[k]);
                    }
                    k += 1;
                }
                if name == "split" && operands.len() >= 2 {
                    prefix = operands.get(1).copied();
                }
                match prefix {
                    Some(p) => self.write_to(Some(p)),
                    None => self.write_unknown(),
                }
            }
            _ => self.writer(name, args),
        }
    }

    /// An unknown tool may run some of its arguments (`cmake -E rm`, `bundle exec git push`,
    /// `nodemon -x 'git push'`): any argument that names a known risky command, or holds
    /// shell-looking text, is looked at loosely.
    fn unknown(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        const SCAN: usize = 256;
        self.loosely(|c| {
            for k in 0..args.len().min(SCAN) {
                let Some(t) = args[k].lit() else { continue };
                if !t.starts_with('-') && known(&base(t).to_ascii_lowercase()) {
                    c.run(
                        Ctx {
                            extra: false,
                            ..ctx
                        },
                        &args[k..],
                    );
                } else if t.contains(' ') || t.contains('\n') {
                    c.text(t, ctx.depth + 1);
                }
            }
        });
    }

    /// Commands that don't run anything but write files: each target is checked
    /// (`write_to`), and moving or compressing project files away deletes them.
    fn writer(&mut self, name: &str, args: &[Word]) {
        let texts = lit_args(args);
        let operands: Vec<&Word> = {
            let mut out = Vec::new();
            let mut done = false;
            for a in args {
                if !done && a.text == "--" {
                    done = true;
                } else if done || !a.text.starts_with('-') || a.text == "-" {
                    out.push(a);
                }
            }
            out
        };
        match name {
            "cp" | "mv" | "ln" | "install" => {
                let target_dir = args
                    .windows(2)
                    .find(|w| matches!(w[0].text.as_str(), "-t" | "--target-directory"))
                    .map(|w| &w[1]);
                let dirs_only = name == "install"
                    && texts
                        .iter()
                        .any(|t| *t == "-d" || cluster_has(t, 'd', "mogtS"));
                let dests: Vec<&Word> = if let Some(d) = target_dir {
                    vec![d]
                } else if dirs_only {
                    operands.clone()
                } else if operands.len() >= 2 {
                    operands.last().copied().into_iter().collect()
                } else {
                    // `ln -s /x`: a link named after it in the current folder.
                    self.write_unknown();
                    Vec::new()
                };
                if name == "ln" {
                    let symbolic = texts
                        .iter()
                        .any(|t| *t == "--symbolic" || cluster_has(t, 's', "tS"));
                    match (operands.len(), target_dir) {
                        (1, None) => {
                            // `ln -s /x`: a link named after the target, in the current folder.
                            let t = operands[0].text.as_str();
                            let w = Word {
                                text: t.rsplit('/').next().unwrap_or(t).to_string(),
                                ..Word::default()
                            };
                            self.link(Some(operands[0]), &w, symbolic);
                        }
                        (n, None) if n >= 2 => {
                            let last = operands[n - 1];
                            for t in &operands[..n - 1] {
                                self.link(Some(t), last, symbolic);
                            }
                        }
                        (_, Some(dir)) => {
                            for t in &operands {
                                self.link(Some(t), dir, symbolic);
                            }
                        }
                        _ => {}
                    }
                }
                for d in &dests {
                    if name == "mv"
                        && d.lit().is_none_or(|t| {
                            t.starts_with('/') || t.starts_with('~') || t.contains("..")
                        })
                    {
                        // Moving project files out of the project deletes them from it.
                        self.add(DeleteFiles);
                    }
                    self.write_to(Some(d));
                }
                if name == "mv" {
                    for src in operands
                        .iter()
                        .filter(|o| !dests.iter().any(|d| std::ptr::eq(**o, *d)))
                    {
                        if let Some(t) = src.lit()
                            && !t.starts_with('/')
                        {
                            self.write_to(Some(src));
                        }
                    }
                }
            }
            "tee" => {
                for a in operands {
                    self.write_to(Some(a));
                }
            }
            "dd" => {
                for a in args {
                    if let Some(t) = a.text.strip_prefix("of=") {
                        let w = Word {
                            text: t.to_string(),
                            dynamic: a.dynamic,
                            ..Word::default()
                        };
                        self.write_to(Some(&w));
                    }
                }
            }
            "gzip" | "bzip2" | "xz" | "lzma" | "zstd" | "lz4" => {
                let keeps = texts.iter().any(|t| {
                    matches!(
                        *t,
                        "-c" | "--stdout"
                            | "--to-stdout"
                            | "-k"
                            | "--keep"
                            | "-l"
                            | "--list"
                            | "-t"
                            | "--test"
                    ) || cluster_has(t, 'c', "SbT")
                        || cluster_has(t, 'k', "SbT")
                });
                let decompress = texts
                    .iter()
                    .any(|t| matches!(*t, "-d" | "--decompress") || cluster_has(t, 'd', "SbT"));
                let removes = if matches!(name, "zstd" | "lz4") {
                    texts.contains(&"--rm")
                } else {
                    !keeps && !decompress
                };
                if removes && !operands.is_empty() {
                    self.add(DeleteFiles);
                }
                self.write_unknown();
            }
            "patch" => {
                if texts
                    .iter()
                    .any(|t| *t == "--remove-empty-files" || cluster_has(t, 'E', "pdiorBFDVYzgx"))
                {
                    self.add(DeleteFiles);
                }
                self.write_unknown();
                for (k, a) in args.iter().enumerate() {
                    if a.text == "-o" || a.text == "--output" {
                        self.write_to(args.get(k + 1));
                    } else if let Some(v) = a.text.strip_prefix("--output=") {
                        let w = Word {
                            text: v.to_string(),
                            dynamic: a.dynamic,
                            ..Word::default()
                        };
                        self.write_to(Some(&w));
                    }
                }
            }
            "unzip" => match args.windows(2).find(|w| w[0].text == "-d").map(|w| &w[1]) {
                Some(d) => self.write_to(Some(d)),
                None => self.write_unknown(),
            },
            "gunzip" | "bunzip2" | "unxz" | "zcat" => self.write_unknown(),
            "sort" | "shuf" | "tree" => {
                for (k, a) in args.iter().enumerate() {
                    let t = a.text.as_str();
                    if t == "-o" || t == "--output" {
                        self.write_to(args.get(k + 1));
                    } else if let Some(v) = t
                        .strip_prefix("--output=")
                        .or_else(|| t.strip_prefix("-o").filter(|v| !v.is_empty()))
                    {
                        let w = Word {
                            text: v.to_string(),
                            dynamic: a.dynamic,
                            ..Word::default()
                        };
                        self.write_to(Some(&w));
                    }
                }
            }
            _ => {}
        }
    }

    fn var_builtin(&mut self, name: &str, args: &[Word]) {
        if matches!(
            name,
            "declare" | "typeset" | "local" | "export" | "readonly"
        ) && args
            .iter()
            .any(|a| cluster(&a.text).is_some_and(|c| c.contains('i') || c.contains('n')))
        {
            self.unparsed();
        }
        if matches!(name, "mapfile" | "readarray") && args.iter().any(|a| a.text.starts_with("-C"))
        {
            self.unparsed();
        }
        // printf's arguments are text, except the variable after -v.
        let names: Vec<&Word> = if name == "printf" {
            args.windows(2)
                .filter(|w| w[0].text == "-v")
                .map(|w| &w[1])
                .collect()
        } else {
            args.iter().filter(|a| !a.text.starts_with('-')).collect()
        };
        // export, declare -x and typeset -x put the variable in every later program's
        // environment: the allowlist. Others make shell variables.
        let exports = name == "export"
            || (matches!(name, "declare" | "typeset" | "local" | "readonly")
                && args
                    .iter()
                    .any(|a| cluster(&a.text).is_some_and(|c| c.contains('x'))));
        for a in names {
            let (var, value) = match a.text.split_once('=') {
                Some((v, value)) => (v, (!a.dynamic).then_some(value)),
                None => (a.text.as_str(), None),
            };
            let var = var.strip_suffix('+').unwrap_or(var);
            let free = if exports {
                env_allowed(var, value)
            } else {
                env_allowed(var, value) || plain_shell_var(var)
            };
            if var.contains('[') || !free || (a.dynamic && !a.text.contains('=')) {
                self.unparsed();
            }
        }
    }

    fn delete(&mut self, name: &str, args: &[Word], extra: bool) {
        if !extra && args.len() == 1 && matches!(args[0].lit(), Some("--help" | "--version")) {
            return;
        }
        let mut operands = Vec::new();
        let mut i = 0;
        let mut options_done = false;
        while i < args.len() {
            let a = &args[i];
            let t = a.text.as_str();
            if !options_done && !a.dynamic && t.starts_with('-') && t.len() > 1 {
                if t == "--" {
                    options_done = true;
                } else if matches!(name, "truncate" | "shred")
                    && matches!(
                        t,
                        "-s" | "-r"
                            | "-n"
                            | "--size"
                            | "--reference"
                            | "--iterations"
                            | "--random-source"
                    )
                {
                    i += 1;
                }
                i += 1;
                continue;
            }
            operands.push(a);
            i += 1;
        }
        let tmp_ok = matches!(name, "rm" | "rmdir" | "unlink")
            && !extra
            && !operands.is_empty()
            && operands.iter().all(|w| tmp_name(w));
        if !tmp_ok {
            self.add(DeleteFiles);
        }
    }

    fn find(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let mut i = 0;
        let mut follow = false;
        while i < args.len() && matches!(args[i].text.as_str(), "-H" | "-L" | "-P" | "-D")
            || (i < args.len() && args[i].text.starts_with("-O"))
        {
            match args[i].text.as_str() {
                "-L" | "-H" => follow = true,
                "-D" => i += 1,
                _ => {}
            }
            i += 1;
        }
        let start = i;
        while i < args.len()
            && !args[i].text.starts_with('-')
            && args[i].text != "("
            && args[i].text != "!"
        {
            i += 1;
        }
        let starts = &args[start..i];
        let i_expr = i;
        let mut delete = false;
        while i < args.len() {
            let t = args[i].text.as_str();
            match t {
                "-delete" => delete = true,
                "-follow" => follow = true,
                "-exec" | "-execdir" | "-ok" | "-okdir" => {
                    let from = i + 1;
                    let mut end = from;
                    while end < args.len()
                        && !(args[end].lit() == Some(";") || args[end].lit() == Some("+"))
                    {
                        end += 1;
                    }
                    if end == from {
                        self.unparsed();
                    } else {
                        self.run(
                            Ctx {
                                extra: true,
                                stdin: Stdin::None,
                                ..ctx
                            },
                            &args[from..end],
                        );
                    }
                    i = end;
                }
                "-fprint" | "-fprint0" | "-fprintf" | "-fls" => self.write_unknown(),
                _ => {}
            }
            i += 1;
        }
        if delete && (follow || starts.is_empty() || !starts.iter().all(tmp_name)) {
            self.add(DeleteFiles);
        }
        // A variable where an action could stand may be -delete or -exec; one right after a
        // test or option that takes a value (`-name "$x"`) is only that value.
        const ACTIONS: &[&str] = &[
            "-delete", "-print", "-print0", "-ls", "-prune", "-quit", "-exec", "-execdir", "-ok",
            "-okdir", "-a", "-o", "-and", "-or", "-not", "!", "(", ")", ",",
        ];
        for k in i_expr..args.len() {
            if args[k].dynamic {
                let after_value_option = k > 0
                    && args[k - 1]
                        .lit()
                        .is_some_and(|t| t.starts_with('-') && !ACTIONS.contains(&t));
                if !after_value_option {
                    self.unparsed();
                }
            }
        }
    }

    fn rsync(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        if has_any(&texts, &["-e", "--rsh", "--rsync-path"])
            || texts.iter().any(|t| cluster_has(t, 'e', ""))
        {
            self.unparsed();
        }
        if texts
            .iter()
            .any(|t| t.starts_with("--delete") || *t == "--remove-source-files")
        {
            self.add(DeleteFiles);
        }
        self.write_unknown();
        // The destination: the last operand, unless it is on another host.
        if let Some(dest) = args.iter().rev().find(|a| !a.text.starts_with('-'))
            && args.iter().filter(|a| !a.text.starts_with('-')).count() >= 2
            && !dest.text.contains(':')
        {
            self.write_to(Some(dest));
        }
    }

    fn tar(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        const RUNS: &[&str] = &[
            "--to-command",
            "--checkpoint-action",
            "--use-compress-program",
            "--info-script",
            "--new-volume-script",
            "--rsh-command",
            "--rmt-command",
            "-I",
            "-F",
        ];
        if texts.iter().any(|t| RUNS.iter().any(|r| t.starts_with(r))) || any_dynamic(args) {
            self.unparsed();
        }
        if texts.contains(&"--remove-files") {
            self.add(DeleteFiles);
        }
        let first = texts.first().copied().unwrap_or("");
        if texts
            .iter()
            .any(|t| *t == "--extract" || *t == "--get" || cluster_has(t, 'x', "fbCTXg"))
            || (!first.starts_with('-') && first.contains('x'))
        {
            self.write_unknown();
        }
        // Absolute member names write anywhere.
        if texts
            .iter()
            .any(|t| *t == "--absolute-names" || cluster_has(t, 'P', "fbCTXgN"))
            || (!first.starts_with('-') && first.contains('P'))
        {
            self.unparsed();
        }
        // Where it extracts: -C DIR, -CDIR, a cluster ending in C (`-xzC DIR`), --directory,
        // --one-top-level=DIR. Old-style first word (`tar xzCf DIR a`) counts its C too.
        for (k, a) in args.iter().enumerate() {
            let t = a.text.as_str();
            let dir = if t == "-C" || t == "--directory" {
                args.get(k + 1).cloned()
            } else if let Some(v) = t
                .strip_prefix("--directory=")
                .or_else(|| t.strip_prefix("--one-top-level="))
            {
                Some(Word {
                    text: v.to_string(),
                    dynamic: a.dynamic,
                    ..Word::default()
                })
            } else if let Some(c) = cluster(t) {
                match c.find('C') {
                    Some(at) if at + 1 == c.len() => args.get(k + 1).cloned(),
                    Some(at) if !c[..at].contains('f') => Some(Word {
                        text: c[at + 1..].to_string(),
                        dynamic: a.dynamic,
                        ..Word::default()
                    }),
                    _ => None,
                }
            } else if k == 0 && !t.starts_with('-') && t.contains('C') {
                // Old style: the letters' values follow in order; C's is the nth extra word.
                let valued: Vec<char> = t.chars().filter(|c| "fCbTX".contains(*c)).collect();
                valued
                    .iter()
                    .position(|c| *c == 'C')
                    .and_then(|n| args.get(1 + n))
                    .cloned()
            } else {
                None
            };
            if let Some(d) = dir {
                self.write_to(Some(&d));
            }
        }
    }

    fn zip(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        if texts
            .iter()
            .any(|t| t.starts_with("-TT") || t.starts_with("--unzip-command"))
        {
            self.unparsed();
        }
        if texts
            .iter()
            .any(|t| *t == "--move" || cluster_has(t, 'm', "bnPtx"))
        {
            self.add(DeleteFiles);
        }
    }

    fn awk(&mut self, args: &[Word]) {
        let mut program: Option<&Word> = None;
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            let t = a.text.as_str();
            if a.dynamic && program.is_none() && !t.starts_with('-') {
                return self.unparsed();
            }
            match t {
                "--" => {
                    i += 1;
                    break;
                }
                "-f" | "--file" | "-E" | "--exec" | "-i" | "--include" | "-l" | "--load" => {
                    return self.unparsed();
                }
                "-v" | "-F" | "--assign" | "--field-separator" => i += 2,
                "-e" | "--source" => {
                    program = args.get(i + 1);
                    i += 2;
                }
                _ if t.starts_with("-f")
                    || t.starts_with("--file=")
                    || t.starts_with("--source=") =>
                {
                    return self.unparsed();
                }
                _ if t.starts_with('-') && t.len() > 1 => i += 1,
                _ => break,
            }
        }
        let program = program.or_else(|| args.get(i));
        let Some(text) = program.and_then(Word::lit) else {
            return self.unparsed();
        };
        if text.contains("system")
            || text.contains('|')
            || text.contains("@load")
            || text.contains("@include")
        {
            self.unparsed();
        }
        if text.contains('>') {
            self.write_unknown();
        }
    }

    fn sed(&mut self, args: &[Word]) {
        let mut scripts: Vec<&Word> = Vec::new();
        let mut files: Vec<&Word> = Vec::new();
        let mut in_place = false;
        let mut sandbox = false;
        let mut i = 0;
        let mut options_done = false;
        while i < args.len() {
            let a = &args[i];
            let t = a.text.as_str();
            i += 1;
            if options_done || !t.starts_with('-') || t == "-" || a.dynamic {
                files.push(a);
                continue;
            }
            if t == "--" {
                options_done = true;
            } else if let Some(v) = t.strip_prefix("--expression=") {
                let _ = v;
                scripts.push(a);
            } else if t == "--expression" {
                scripts.extend(args.get(i));
                i += 1;
            } else if t.starts_with("--file") {
                return self.unparsed();
            } else if t.starts_with("--in-place") {
                in_place = true;
            } else if t == "--sandbox" {
                sandbox = true;
            } else if t == "--line-length" {
                i += 1;
            } else if let Some(c) = cluster(t) {
                for (k, ch) in c.char_indices() {
                    match ch {
                        'e' => {
                            if k + 1 == c.len() {
                                scripts.extend(args.get(i));
                                i += 1;
                            } else {
                                scripts.push(a); // the rest of the cluster; checked whole below
                            }
                            break;
                        }
                        'f' => return self.unparsed(),
                        'i' => {
                            in_place = true;
                            break;
                        }
                        'l' => {
                            if k + 1 == c.len() {
                                i += 1;
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        if scripts.is_empty() && !files.is_empty() {
            scripts.push(files.remove(0));
        }
        for s in scripts {
            let Some(text) = s.lit() else {
                return self.unparsed();
            };
            let text = text.strip_prefix("--expression=").unwrap_or(text);
            let text = if text.starts_with('-') {
                // `-ne 's/…/'` keeps the script after the e.
                text.split_once('e').map_or("", |(_, r)| r)
            } else {
                text
            };
            match sed_scan(text) {
                Some((exec, write)) => {
                    if exec && !sandbox {
                        self.unparsed();
                    }
                    if write && !sandbox {
                        self.write_unknown();
                    }
                }
                None => self.unparsed(),
            }
        }
        if in_place {
            for f in files {
                self.write_to(Some(f));
            }
        }
    }

    /// `sh`, `bash`, …: `-c STRING`, a script file, or a program on stdin.
    fn shell(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let mut c_flag = false;
        let mut s_flag = false;
        let mut j = 0;
        while j < args.len() {
            let a = &args[j];
            if a.dynamic {
                break; // an operand: the -c string or the script, handled below
            }
            let t = a.text.as_str();
            if t == "--" || t == "-" {
                j += 1;
                break;
            }
            if let Some(long) = t.strip_prefix("--") {
                match long {
                    "norc" | "noprofile" | "posix" | "login" | "restricted" | "verbose"
                    | "noediting" | "version" | "help" | "pretty-print" => {}
                    _ => return self.unparsed(),
                }
                if long == "version" || long == "help" {
                    return;
                }
                j += 1;
                continue;
            }
            if (t.starts_with('-') || t.starts_with('+')) && t.len() > 1 {
                for ch in t[1..].chars() {
                    match ch {
                        'c' => c_flag = true,
                        's' => s_flag = true,
                        'o' | 'O' => j += 1,
                        _ => {}
                    }
                }
                j += 1;
                continue;
            }
            break;
        }
        if c_flag {
            match args.get(j) {
                Some(w) => self.script_word(ctx, w),
                None => self.unparsed(),
            }
            return;
        }
        if !s_flag && let Some(file) = args.get(j) {
            return self.script(ctx, file, Run::Shell);
        }
        self.stdin_program(ctx, true);
    }

    fn wrapper(&mut self, ctx: Ctx<'_>, name: &str, args: &[Word]) {
        let rest = |i: usize| &args[i.min(args.len())..];
        match name {
            "sudo" | "doas" => {
                let texts = lit_args(args);
                let end = if name == "sudo" {
                    after_options(
                        args,
                        "ugpCDrtTUh",
                        &[
                            "--user",
                            "--group",
                            "--prompt",
                            "--close-from",
                            "--chdir",
                            "--role",
                            "--type",
                            "--command-timeout",
                            "--other-user",
                            "--host",
                        ],
                    )
                } else {
                    after_options(args, "uCa", &[])
                };
                let opts = &texts[..end.min(texts.len())];
                if opts
                    .iter()
                    .any(|t| cluster_has(t, 'e', "ugpCDrtTUh") || *t == "--edit")
                {
                    return self.unparsed();
                }
                for (k, t) in opts.iter().enumerate() {
                    if *t == "-D" || *t == "--chdir" {
                        self.check_dir(args.get(k + 1));
                    } else if let Some(v) = t
                        .strip_prefix("--chdir=")
                        .or_else(|| t.strip_prefix("-D").filter(|v| !v.is_empty()))
                    {
                        let w = Word {
                            text: v.to_string(),
                            ..Word::default()
                        };
                        self.check_dir(Some(&w));
                    } else if cluster_has(t, 'D', "ugpCrtTUh") {
                        self.check_dir(None);
                    }
                }
                if end >= args.len() {
                    let shell = opts.iter().any(|t| {
                        cluster_has(t, 's', "ugpCDrtTUh")
                            || cluster_has(t, 'i', "ugpCDrtTUh")
                            || *t == "--shell"
                            || *t == "--login"
                    });
                    if shell {
                        self.unparsed();
                    }
                    return;
                }
                self.run(ctx, rest(end));
            }
            "env" => self.env(ctx, args),
            "command" => {
                if args
                    .iter()
                    .take_while(|a| a.text.starts_with('-'))
                    .any(|a| a.text.contains('v') || a.text.contains('V'))
                {
                    return;
                }
                self.run(ctx, rest(after_options(args, "", &[])));
            }
            "exec" => self.run(ctx, rest(after_options(args, "a", &[]))),
            "time" => self.run(
                ctx,
                rest(after_options(args, "of", &["--output", "--format"])),
            ),
            "nice" => self.run(ctx, rest(after_options(args, "n", &["--adjustment"]))),
            "ionice" => self.run(ctx, rest(after_options(args, "cnpPu", &[]))),
            "stdbuf" => self.run(
                ctx,
                rest(after_options(
                    args,
                    "ioe",
                    &["--input", "--output", "--error"],
                )),
            ),
            "caffeinate" => self.run(ctx, rest(after_options(args, "tw", &[]))),
            "fakeroot" => self.run(ctx, rest(after_options(args, "lsib", &[]))),
            "strace" | "ltrace" | "valgrind" => {
                self.run(ctx, rest(after_options(args, "eopsuEabIOSPXAnl", &[])))
            }
            "timeout" => {
                let i = after_options(args, "sk", &["--signal", "--kill-after"]);
                self.run(ctx, rest(i + 1));
            }
            "xargs" => {
                let i = after_options(
                    args,
                    "adEILnPs",
                    &[
                        "--arg-file",
                        "--delimiter",
                        "--max-lines",
                        "--max-args",
                        "--max-procs",
                        "--max-chars",
                        "--process-slot-var",
                    ],
                );
                if i < args.len() {
                    self.run(
                        Ctx {
                            extra: true,
                            stdin: Stdin::None,
                            ..ctx
                        },
                        rest(i),
                    );
                }
            }
            "flock" => {
                if let Some(k) = args
                    .iter()
                    .position(|a| a.text == "-c" || a.text == "--command")
                {
                    match args.get(k + 1) {
                        Some(w) => self.script_word(ctx, w),
                        None => self.unparsed(),
                    }
                    return;
                }
                let i = after_options(args, "Ew", &["--timeout", "--conflict-exit-code"]);
                self.run(ctx, rest(i + 1));
            }
            "chroot" => {
                let i = after_options(args, "", &["--userspec", "--groups"]);
                if i + 1 >= args.len() {
                    return self.unparsed();
                }
                self.run(ctx, rest(i + 1));
            }
            "coproc" => {
                // Runs in the background, past the command's end: never free.
                self.unparsed();
                self.loosely(|c| {
                    c.run(ctx, args);
                    if args.len() > 1 {
                        c.run(ctx, rest(1));
                    }
                });
            }
            "watch" => {
                let texts = lit_args(args);
                let i = after_options(args, "nq", &["--interval"]);
                if texts[..i.min(texts.len())]
                    .iter()
                    .any(|t| *t == "--exec" || cluster_has(t, 'x', "nq"))
                {
                    return self.run(ctx, rest(i));
                }
                self.joined(ctx, rest(i));
            }
            "su" | "runuser" | "script" | "sg" => {
                let command = args.iter().position(|a| {
                    matches!(a.text.as_str(), "-c" | "--command" | "--session-command")
                });
                match command {
                    Some(k) => match args.get(k + 1) {
                        Some(w) => self.script_word(ctx, w),
                        None => self.unparsed(),
                    },
                    None if name == "runuser" => match args.iter().position(|a| a.text == "--") {
                        Some(k) => self.run(ctx, rest(k + 1)),
                        None => self.unparsed(),
                    },
                    None if name == "sg" && args.len() > 1 => self.joined(ctx, rest(1)),
                    None => self.unparsed(),
                }
            }
            "hyperfine" => {
                for a in args.iter().filter(|a| !a.text.starts_with('-')) {
                    self.script_word(ctx, a);
                }
            }
            "parallel" => self.unparsed(),
            "eval" => self.joined(ctx, args),
            "source" | "." => match args.first() {
                // A name without a slash is looked up in PATH first, not in the project.
                Some(w) if w.lit().is_some_and(|t| t.ends_with("/bin/activate")) => {
                    self.venv_activate(w)
                }
                Some(w) if w.text.contains('/') => self.script(ctx, w, Run::Shell),
                _ => self.unparsed(),
            },
            "trap" => {
                let mut args = args;
                if args.first().is_some_and(|a| a.lit() == Some("--")) {
                    args = &args[1..];
                }
                let Some(first) = args.first() else { return };
                let t = first.text.as_str();
                if matches!(t, "-p" | "-l" | "-P" | "-")
                    || (first.lit() == Some("") && !first.dynamic)
                {
                    return;
                }
                if args.len() == 1
                    && first
                        .lit()
                        .is_some_and(|t| t.bytes().all(|b| b.is_ascii_alphanumeric()))
                {
                    return; // `trap INT`: resets a signal
                }
                // The action runs later (at exit, or on a signal in a shell that lives on).
                self.unparsed();
                self.script_word(ctx, first);
            }
            // builtin, nohup, setsid, chronic, unbuffer, noglob, nocorrect, -, busybox, toybox,
            // tini, dumb-init, catchsegv.
            _ => {
                // builtin, nohup, setsid, chronic, unbuffer, noglob, nocorrect, -, busybox,
                // toybox, tini, dumb-init, catchsegv: options these rules don't model ask.
                let i = after_options(args, "", &[]);
                if args[..i].iter().any(|a| a.text != "--") {
                    self.unparsed();
                }
                self.run(ctx, rest(i));
            }
        }
    }

    /// Arguments joined with spaces and run as shell text (`eval`, `watch`).
    fn joined(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        if args.is_empty() {
            return;
        }
        if let Some(w) = args.iter().find(|a| a.lit().is_none()) {
            return self.script_word(ctx, w);
        }
        let text = lit_args(args).join(" ");
        self.text(&text, ctx.depth + 1);
    }

    fn env(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if a.dynamic {
                return self.unparsed();
            }
            let t = a.text.as_str();
            if t == "--" {
                i += 1;
                break;
            }
            if !t.starts_with('-') || t == "-" {
                break;
            }
            // -S splits its string into words, which come before the remaining arguments.
            let split = if t == "-S" || t == "--split-string" {
                Some((args.get(i + 1), i + 2))
            } else {
                t.strip_prefix("--split-string=")
                    .or_else(|| t.strip_prefix("-S"))
                    .map(|_| (Some(a), i + 1))
            };
            if let Some((string, next)) = split {
                let Some(string) = string else {
                    return self.unparsed();
                };
                let rest = &args[next.min(args.len())..];
                if string.lit().is_none() || rest.iter().any(|w| w.lit().is_none()) {
                    return self.unparsed();
                }
                let head = if std::ptr::eq(string, a) {
                    t.strip_prefix("--split-string=")
                        .or_else(|| t.strip_prefix("-S"))
                        .unwrap_or("")
                } else {
                    string.text.as_str()
                };
                let mut text = head.to_string();
                for w in rest {
                    text.push(' ');
                    text.push_str(&w.text);
                }
                return self.text(&text, ctx.depth + 1);
            }
            if t == "-C"
                || t == "--chdir"
                || t.starts_with("--chdir=")
                || (t.starts_with("-C") && t.len() > 2)
            {
                let value = if t == "-C" || t == "--chdir" {
                    args.get(i + 1).cloned()
                } else {
                    let v = t
                        .strip_prefix("--chdir=")
                        .or_else(|| t.strip_prefix("-C"))
                        .unwrap_or("");
                    Some(Word {
                        text: v.to_string(),
                        ..Word::default()
                    })
                };
                self.check_dir(value.as_ref());
                i += if t == "-C" || t == "--chdir" { 2 } else { 1 };
                continue;
            }
            if t == "-u" || t == "--unset" {
                i += 2;
                continue;
            }
            if t.starts_with("-u") || t.starts_with("--unset=") || t.contains("signal") {
                i += 1;
                continue;
            }
            if matches!(
                t,
                "-i" | "-0" | "-v" | "--ignore-environment" | "--null" | "--debug"
            ) {
                i += 1;
                continue;
            }
            return self.unparsed();
        }
        self.run(ctx, &args[i..]);
    }
}

/// GNU sed's script: `Some((runs a command, writes a file))`, `None` when it can't be read.
fn sed_scan(script: &str) -> Option<(bool, bool)> {
    let s = script.as_bytes();
    let mut i = 0;
    let (mut exec, mut write) = (false, false);
    let to_eol = |i: &mut usize| {
        while *i < s.len() && s[*i] != b'\n' {
            *i += 1;
        }
    };
    let label = |i: &mut usize| {
        while *i < s.len() && s[*i] != b'\n' && s[*i] != b';' {
            *i += 1;
        }
    };
    // A delimited part (`/re/`), from just after its opening delimiter; false if unterminated.
    let part = |i: &mut usize, d: u8| -> bool {
        while *i < s.len() {
            if s[*i] == b'\\' {
                *i += 2;
                continue;
            }
            if s[*i] == d {
                *i += 1;
                return true;
            }
            *i += 1;
        }
        false
    };
    loop {
        while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b';') {
            i += 1;
        }
        if i >= s.len() {
            return Some((exec, write));
        }
        // Addresses: N, $, /re/, \cREc, first~step, addr,+N, then !.
        for _ in 0..2 {
            match s[i] {
                b'0'..=b'9' => {
                    while i < s.len() && (s[i].is_ascii_digit() || s[i] == b'~') {
                        i += 1;
                    }
                }
                b'$' => i += 1,
                b'/' => {
                    i += 1;
                    if !part(&mut i, b'/') {
                        return None;
                    }
                    while i < s.len() && matches!(s[i], b'I' | b'M') {
                        i += 1;
                    }
                }
                b'\\' if i + 1 < s.len() => {
                    let d = s[i + 1];
                    i += 2;
                    if !part(&mut i, d) {
                        return None;
                    }
                }
                b'+' | b'~' => {
                    i += 1;
                    while i < s.len() && s[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                _ => {}
            }
            if i < s.len() && s[i] == b',' {
                i += 1;
                continue;
            }
            break;
        }
        while i < s.len() && matches!(s[i], b' ' | b'\t' | b'!') {
            i += 1;
        }
        if i >= s.len() {
            return None;
        }
        let c = s[i];
        i += 1;
        match c {
            b'{' | b'}' | b'=' | b'd' | b'D' | b'g' | b'G' | b'h' | b'H' | b'n' | b'N' | b'p'
            | b'P' | b'x' | b'z' | b'F' => {}
            b'q' | b'Q' | b'l' | b'L' => {
                while i < s.len() && (s[i].is_ascii_digit() || s[i] == b' ') {
                    i += 1;
                }
            }
            b':' | b'b' | b't' | b'T' => label(&mut i),
            b'#' => to_eol(&mut i),
            b'a' | b'i' | b'c' => {
                // Text to the end of the line; a line ending in a backslash goes on.
                loop {
                    to_eol(&mut i);
                    if i > 0 && s[i - 1] == b'\\' && i < s.len() {
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            b'r' | b'R' => to_eol(&mut i),
            b'w' | b'W' => {
                write = true;
                to_eol(&mut i);
            }
            b'e' => {
                exec = true;
                to_eol(&mut i);
            }
            b's' | b'y' => {
                let d = *s.get(i)?;
                if d == b'\n' || d == b'\\' {
                    return None;
                }
                i += 1;
                if !part(&mut i, d) || !part(&mut i, d) {
                    return None;
                }
                if c == b's' {
                    while i < s.len() {
                        match s[i] {
                            b'e' => exec = true,
                            b'w' => {
                                write = true;
                                to_eol(&mut i);
                                break;
                            }
                            b'g' | b'p' | b'i' | b'I' | b'm' | b'M' | b'0'..=b'9' => {}
                            _ => break,
                        }
                        i += 1;
                    }
                }
            }
            _ => return None,
        }
    }
}
