//! Package managers, project runners, interpreters and HTTP clients, default-deny: a form these
//! rules don't model is `Unparsed`.

use super::parse::Word;
use super::rules::{cluster, dangerous_variable, lit_args, unversioned};
use super::{Classifier, Ctx, Risk};

use Risk::*;

/// What a package manager with no subcommand does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bare {
    Free,
    Install,
    Unparsed,
}

/// One package manager's command line, as far as these rules understand it.
struct Pm {
    names: &'static [&'static str],
    /// Options before the subcommand that take the next word as their value.
    valued: &'static [&'static str],
    /// Options before the subcommand that take no value.
    flags: &'static [&'static str],
    /// Subcommands that change nothing outside the project (tests, builds, listings).
    free: &'static [&'static str],
    install: &'static [&'static str],
    /// Subcommands that download a package and run it.
    runner: &'static [&'static str],
    /// Subcommands that run the rest of the line as a command.
    wrap: &'static [&'static str],
    /// Subcommands that delete build output.
    delete: &'static [&'static str],
    /// A subcommand may be a package.json script of one of the common names.
    scripts: bool,
    bare: Bare,
    /// Options, anywhere, that change what runs (`--script-shell`, `--config`): `Unparsed`.
    danger: &'static [&'static str],
}

const COMMON_SCRIPTS: &[&str] = &[
    "build",
    "dev",
    "lint",
    "format",
    "fmt",
    "typecheck",
    "check",
    "serve",
    "preview",
    "watch",
    "test",
    "start",
    "compile",
    "bundle",
    "e2e",
    "coverage",
];

const NPM_INSTALL: &[&str] = &[
    "install",
    "i",
    "in",
    "ins",
    "inst",
    "insta",
    "instal",
    "isnt",
    "isnta",
    "isntal",
    "isntall",
    "add",
    "ci",
    "clean-install",
    "ic",
    "install-clean",
    "isntall-clean",
    "install-test",
    "it",
    "install-ci-test",
    "cit",
    "update",
    "up",
    "upgrade",
    "udpate",
    "create",
    "uninstall",
    "remove",
    "rm",
    "r",
    "un",
    "unlink",
    "link",
    "ln",
    "prune",
    "dedupe",
    "ddp",
    "rebuild",
    "rb",
];

const PMS: &[Pm] = &[
    Pm {
        names: &["npm"],
        valued: &[
            "-w",
            "--workspace",
            "--prefix",
            "-C",
            "--cache",
            "--registry",
            "--loglevel",
            "--tag",
            "--otp",
        ],
        flags: &[
            "-g",
            "--global",
            "-s",
            "--silent",
            "-q",
            "--quiet",
            "-d",
            "--verbose",
            "-y",
            "--yes",
            "-ws",
            "--workspaces",
            "--include-workspace-root",
            "--if-present",
            "--offline",
            "--prefer-offline",
            "--json",
            "--no-color",
            "--legacy-peer-deps",
            "--dry-run",
            "-D",
            "-E",
            "-O",
            "-S",
        ],
        free: &[
            "test",
            "t",
            "tst",
            "start",
            "stop",
            "restart",
            "run",
            "run-script",
            "rum",
            "urn",
            "ls",
            "list",
            "ll",
            "la",
            "view",
            "v",
            "info",
            "show",
            "outdated",
            "why",
            "explain",
            "root",
            "prefix",
            "bin",
            "help",
            "doctor",
            "ping",
            "search",
            "pack",
            "audit",
            "fund",
            "query",
            "pkg",
        ],
        install: NPM_INSTALL,
        runner: &["exec", "x"],
        wrap: &[],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[
            "--script-shell",
            "--node-options",
            "--userconfig",
            "--globalconfig",
            "--shell",
        ],
    },
    Pm {
        names: &["pnpm"],
        valued: &[
            "--filter",
            "-F",
            "-C",
            "--dir",
            "--workspace-dir",
            "--reporter",
            "--loglevel",
            "--store-dir",
            "--virtual-store-dir",
        ],
        flags: &[
            "-r",
            "--recursive",
            "-w",
            "--workspace-root",
            "-s",
            "--silent",
            "--parallel",
            "--stream",
            "--aggregate-output",
            "--if-present",
            "--frozen-lockfile",
            "--offline",
            "--prefer-offline",
            "-g",
            "--global",
            "--no-bail",
            "--fail-if-no-match",
            "--sequential",
        ],
        free: &[
            "test",
            "t",
            "tst",
            "run",
            "run-script",
            "start",
            "ls",
            "list",
            "ll",
            "la",
            "why",
            "outdated",
            "licenses",
            "root",
            "bin",
            "help",
            "audit",
            "pack",
            "view",
            "info",
            "show",
        ],
        install: &[
            "install",
            "i",
            "add",
            "update",
            "up",
            "upgrade",
            "remove",
            "rm",
            "un",
            "uninstall",
            "link",
            "ln",
            "unlink",
            "import",
            "rebuild",
            "rb",
            "prune",
            "ci",
            "install-test",
            "it",
            "dedupe",
            "fetch",
            "create",
            "patch-commit",
            "env",
        ],
        runner: &["dlx"],
        wrap: &["exec"],
        delete: &[],
        scripts: true,
        bare: Bare::Free,
        danger: &[
            "--script-shell",
            "--node-options",
            "--config.",
            "--shell-emulator",
        ],
    },
    Pm {
        names: &["yarn"],
        valued: &[
            "--cwd",
            "--modules-folder",
            "--cache-folder",
            "--mutex",
            "--network-timeout",
            "--global-folder",
            "--link-folder",
            "--registry",
        ],
        flags: &[
            "-s",
            "--silent",
            "--verbose",
            "--offline",
            "--prefer-offline",
            "--frozen-lockfile",
            "--immutable",
            "--json",
            "--no-progress",
            "--non-interactive",
            "--ignore-engines",
            "--pure-lockfile",
        ],
        free: &[
            "run", "test", "start", "info", "list", "why", "outdated", "licenses", "bin", "help",
            "audit", "pack", "explain",
        ],
        install: &[
            "add",
            "install",
            "global",
            "up",
            "upgrade",
            "upgrade-interactive",
            "remove",
            "link",
            "unlink",
            "import",
            "create",
            "dedupe",
            "set",
            "plugin",
            "patch-commit",
        ],
        runner: &["dlx"],
        wrap: &["exec"],
        delete: &[],
        scripts: true,
        bare: Bare::Install,
        danger: &[
            "--script-shell",
            "--node-options",
            "--use-yarnrc",
            "--yarn-path",
        ],
    },
    Pm {
        names: &["pip", "pip3"],
        valued: &[
            "--index-url",
            "-i",
            "--extra-index-url",
            "--trusted-host",
            "--proxy",
            "--cache-dir",
            "--python",
            "--log",
            "--timeout",
            "--retries",
            "--cert",
            "--client-cert",
            "--exists-action",
            "--keyring-provider",
            "--root-user-action",
        ],
        flags: &[
            "-q",
            "--quiet",
            "-v",
            "--verbose",
            "--no-cache-dir",
            "--disable-pip-version-check",
            "--isolated",
            "--require-virtualenv",
            "--no-color",
            "--no-input",
            "--user",
        ],
        free: &[
            "list", "show", "freeze", "check", "help", "debug", "inspect", "hash", "search",
        ],
        install: &["install", "download", "wheel", "uninstall"],
        runner: &[],
        wrap: &[],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &["--config-settings", "-C"],
    },
    Pm {
        names: &["cargo"],
        valued: &["-C", "-Z", "--color"],
        flags: &[
            "-q",
            "--quiet",
            "-v",
            "-vv",
            "--verbose",
            "--frozen",
            "--locked",
            "--offline",
        ],
        free: &[
            "build",
            "b",
            "test",
            "t",
            "check",
            "c",
            "run",
            "r",
            "fmt",
            "clippy",
            "doc",
            "d",
            "bench",
            "tree",
            "metadata",
            "version",
            "help",
            "locate-project",
            "pkgid",
            "verify-project",
            "search",
            "read-manifest",
            "nextest",
        ],
        install: &[
            "install",
            "add",
            "binstall",
            "update",
            "remove",
            "rm",
            "fetch",
            "generate-lockfile",
        ],
        runner: &[],
        wrap: &[],
        delete: &["clean"],
        scripts: false,
        bare: Bare::Free,
        danger: &["--config"],
    },
    Pm {
        names: &["go"],
        valued: &[],
        flags: &[],
        free: &[
            "build", "test", "vet", "fmt", "run", "list", "version", "doc", "help", "mod", "work",
            "env",
        ],
        install: &["install", "get"],
        runner: &[],
        wrap: &[],
        delete: &["clean"],
        scripts: false,
        bare: Bare::Free,
        danger: &["-exec", "-toolexec", "--exec", "--toolexec", "-overlay"],
    },
    Pm {
        names: &["gem"],
        valued: &[],
        flags: &["-q", "--quiet", "-V", "--verbose"],
        free: &[
            "list",
            "info",
            "search",
            "env",
            "help",
            "contents",
            "which",
            "query",
            "specification",
            "dependency",
            "outdated",
        ],
        install: &["install", "update", "uninstall", "fetch", "pristine"],
        runner: &[],
        wrap: &[],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["brew"],
        valued: &[],
        flags: &["-q", "--quiet", "-v", "--verbose", "-d", "--debug"],
        free: &[
            "list",
            "ls",
            "info",
            "search",
            "help",
            "config",
            "doctor",
            "deps",
            "uses",
            "outdated",
            "leaves",
            "--prefix",
            "--cellar",
            "--repository",
            "home",
            "desc",
            "options",
            "log",
        ],
        install: &[
            "install",
            "reinstall",
            "upgrade",
            "tap",
            "bundle",
            "uninstall",
            "remove",
            "rm",
            "link",
            "unlink",
            "untap",
            "pin",
            "unpin",
            "update",
        ],
        runner: &[],
        wrap: &[],
        delete: &["cleanup"],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["apt", "apt-get", "aptitude"],
        valued: &["-c", "-t"],
        flags: &[
            "-y",
            "--yes",
            "-q",
            "-qq",
            "--quiet",
            "--no-install-recommends",
            "--assume-yes",
            "-s",
            "--simulate",
        ],
        free: &[
            "list",
            "show",
            "search",
            "policy",
            "depends",
            "rdepends",
            "changelog",
            "update",
            "help",
        ],
        install: &[
            "install",
            "reinstall",
            "build-dep",
            "upgrade",
            "dist-upgrade",
            "full-upgrade",
            "remove",
            "purge",
            "autoremove",
            "source",
            "download",
            "satisfy",
        ],
        runner: &[],
        wrap: &[],
        delete: &["clean", "autoclean"],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["apt-cache"],
        valued: &[],
        flags: &[],
        free: &[
            "search", "show", "policy", "depends", "rdepends", "showpkg", "pkgnames", "madison",
            "stats",
        ],
        install: &[],
        runner: &[],
        wrap: &[],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["apk"],
        valued: &["-X", "--repository", "--root", "-p"],
        flags: &[
            "-q",
            "--quiet",
            "-v",
            "--verbose",
            "--no-cache",
            "-U",
            "--update-cache",
            "--no-progress",
        ],
        free: &[
            "info", "search", "list", "policy", "update", "version", "dot", "stats", "audit",
            "verify",
        ],
        install: &["add", "upgrade", "fix", "del", "fetch"],
        runner: &[],
        wrap: &[],
        delete: &["cache"],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["conda", "mamba", "micromamba"],
        valued: &["-n", "--name", "-p", "--prefix"],
        flags: &["-q", "--quiet", "-y", "--yes", "-v", "--json"],
        free: &["list", "info", "search", "activate", "deactivate"],
        install: &[
            "install",
            "create",
            "update",
            "upgrade",
            "remove",
            "uninstall",
        ],
        runner: &[],
        wrap: &["run"],
        delete: &["clean"],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["composer"],
        valued: &["-d", "--working-dir"],
        flags: &[
            "-q",
            "--quiet",
            "-v",
            "-vv",
            "-vvv",
            "-n",
            "--no-interaction",
            "--no-ansi",
            "--ansi",
        ],
        free: &[
            "show",
            "info",
            "list",
            "validate",
            "outdated",
            "depends",
            "why",
            "prohibits",
            "why-not",
            "licenses",
            "diagnose",
            "run",
            "run-script",
            "test",
            "dump-autoload",
            "dumpautoload",
            "check-platform-reqs",
            "help",
            "search",
            "status",
            "fund",
            "audit",
        ],
        install: &[
            "require",
            "install",
            "update",
            "upgrade",
            "u",
            "i",
            "create-project",
            "remove",
            "rm",
            "global",
            "reinstall",
            "bump",
        ],
        runner: &[],
        wrap: &["exec"],
        delete: &["clear-cache"],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["poetry"],
        valued: &["-C", "--directory", "-P", "--project"],
        flags: &[
            "-q",
            "--quiet",
            "-v",
            "-vv",
            "-n",
            "--no-interaction",
            "--no-ansi",
            "--ansi",
        ],
        free: &[
            "show", "check", "env", "version", "build", "help", "list", "about", "search",
        ],
        install: &[
            "add", "install", "update", "sync", "lock", "remove", "self", "source",
        ],
        runner: &[],
        wrap: &["run"],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["pipenv"],
        valued: &["--python"],
        flags: &[
            "-q",
            "--quiet",
            "-v",
            "--verbose",
            "--venv",
            "--where",
            "--py",
        ],
        free: &["graph", "check", "scripts", "requirements", "verify"],
        install: &[
            "install",
            "update",
            "sync",
            "lock",
            "uninstall",
            "upgrade",
            "clean",
        ],
        runner: &[],
        wrap: &["run"],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["pdm"],
        valued: &["-p", "--project"],
        flags: &["-q", "--quiet", "-v", "--verbose"],
        free: &["list", "info", "show", "build", "search"],
        install: &[
            "add", "install", "update", "sync", "lock", "remove", "self", "import",
        ],
        runner: &[],
        wrap: &["run"],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["bundle", "bundler"],
        valued: &["--gemfile"],
        flags: &["--verbose", "--no-color"],
        free: &[
            "list", "show", "info", "check", "outdated", "platform", "doctor", "help", "version",
        ],
        install: &[
            "install", "add", "update", "remove", "binstubs", "lock", "cache", "package",
            "pristine",
        ],
        runner: &[],
        wrap: &["exec"],
        delete: &["clean"],
        scripts: false,
        bare: Bare::Install,
        danger: &[],
    },
    Pm {
        names: &["dotnet"],
        valued: &[],
        flags: &["--info", "--list-sdks", "--list-runtimes"],
        free: &[
            "build",
            "test",
            "run",
            "format",
            "publish",
            "pack",
            "help",
            "--info",
            "--list-sdks",
            "--list-runtimes",
            "sln",
            "list",
        ],
        install: &["add", "tool", "workload", "remove", "restore"],
        runner: &[],
        wrap: &[],
        delete: &["clean"],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &["rustup"],
        valued: &[],
        flags: &["-q", "--quiet", "-v", "--verbose"],
        free: &["show", "which", "doc", "help", "check"],
        install: &[
            "install",
            "update",
            "toolchain",
            "component",
            "target",
            "default",
            "override",
            "self",
            "set",
            "uninstall",
        ],
        runner: &[],
        wrap: &["run"],
        delete: &[],
        scripts: false,
        bare: Bare::Free,
        danger: &[],
    },
    Pm {
        names: &[
            "nvm", "pyenv", "rbenv", "asdf", "mise", "rtx", "volta", "sdk", "corepack", "nix",
            "nix-env", "dnf", "yum", "microdnf", "zypper", "snap", "flatpak", "port", "pkg",
            "opkg", "luarocks", "cabal", "stack", "opam", "pod", "cpan", "cpanm", "mix",
        ],
        valued: &[],
        flags: &["-q", "--quiet", "-v", "--verbose", "-y", "--yes"],
        free: &[
            "list", "ls", "info", "search", "version", "versions", "which", "current", "show",
            "help", "test", "compile", "format", "where", "query",
        ],
        install: &[
            "install",
            "i",
            "in",
            "add",
            "use",
            "update",
            "up",
            "upgrade",
            "reinstall",
            "remove",
            "uninstall",
            "enable",
            "prepare",
            "global",
            "local",
            "shell",
            "deps.get",
            "archive.install",
            "escript.install",
            "groupinstall",
            "plugin",
            "profile",
            "refresh",
        ],
        runner: &["exec", "run", "x"],
        wrap: &[],
        delete: &[],
        scripts: false,
        bare: Bare::Unparsed,
        danger: &[],
    },
];

/// Downloaded and run every time: `npx`, `uvx`, …
const RUNNERS: &[&str] = &["npx", "pnpx", "bunx", "uvx", "cpan", "cpanm"];

/// Project tools that run with plain arguments: they build, test or lint, and may run the
/// project's own code (accepted, like `npm test`) and write files.
const PROJECT_TOOLS: &[&str] = &[
    "ninja",
    "gradle",
    "gradlew",
    "mvn",
    "xcodebuild",
    "tsc",
    "eslint",
    "prettier",
    "jest",
    "vitest",
    "mocha",
    "pytest",
    "py.test",
    "black",
    "ruff",
    "mypy",
    "flake8",
    "pylint",
    "isort",
    "rake",
    "rspec",
    "rubocop",
    "swiftlint",
    "swiftformat",
    "clang-format",
    "rustfmt",
    "gofmt",
    "golangci-lint",
    "biome",
    "stylelint",
    "vite",
    "next",
    "webpack",
    "rollup",
    "esbuild",
    "turbo",
    "nx",
];

const INFO: &[&str] = &[
    "--version",
    "-v",
    "-V",
    "--help",
    "-h",
    "help",
    "version",
    "-version",
];

/// A word that is a URL or path handed to the network tools.
fn github_write_kind(texts: &[&str]) -> Option<Risk> {
    // Hosts compare without case, with any user info or port (`https://x@API.GitHub.com:443`).
    let lower: Vec<String> = texts.iter().map(|t| t.to_ascii_lowercase()).collect();
    let github = lower.iter().any(|t| {
        t.contains("github.com")
            || t.contains("/api/v3/")
            || t.contains("/api/uploads/")
            || t.starts_with("repos/")
            || t.starts_with("/repos/")
    });
    if !github {
        return None;
    }
    if lower
        .iter()
        .any(|t| t.contains("uploads.github.com") || t.contains("/api/uploads/"))
    {
        return Some(Unparsed);
    }
    if lower
        .iter()
        .any(|t| t.contains("/pulls") || t.contains("/merge"))
    {
        return Some(OpenPr);
    }
    if lower
        .iter()
        .any(|t| t.contains("/git/refs") || t.contains("/contents/") || t.contains("/git/commits"))
    {
        return Some(Push);
    }
    Some(Unparsed)
}

impl Classifier {
    /// Returns `false` when `name` isn't one of this file's tools.
    pub(super) fn tool(&mut self, ctx: Ctx<'_>, name: &str, args: &[Word]) -> bool {
        let base = unversioned(name);
        if RUNNERS.contains(&name) {
            self.add(InstallPackages);
            return true;
        }
        if let Some(pm) = PMS
            .iter()
            .find(|pm| pm.names.contains(&name) || pm.names.contains(&base))
        {
            self.package(ctx, pm, args);
            return true;
        }
        match base {
            "pipx" => self.pipx(args),
            "uv" => self.uv(ctx, args),
            "bun" => self.bun(ctx, args),
            "deno" => self.deno(args),
            "python" | "pypy" => self.python(ctx, args),
            "node" | "nodejs" => self.node(ctx, args),
            "ts-node" | "tsx" => self.simple_interpreter(ctx, args),
            "ruby" => self.ruby(ctx, args),
            "perl" => self.perl(ctx, args),
            "php" => self.php(ctx, args),
            "lua" | "luajit" | "rscript" => self.simple_interpreter(ctx, args),
            "dpkg" => self.cluster_pm(
                args,
                &[
                    "-l",
                    "-L",
                    "-s",
                    "-S",
                    "-c",
                    "--list",
                    "--status",
                    "--listfiles",
                    "--search",
                    "--print-architecture",
                    "--contents",
                    "--get-selections",
                ],
                "irP",
                &[
                    "--install",
                    "--unpack",
                    "--remove",
                    "--purge",
                    "--configure",
                ],
            ),
            "rpm" => self.cluster_pm(
                args,
                &[],
                "iUFe",
                &["--install", "--upgrade", "--freshen", "--erase"],
            ),
            "pacman" | "yay" | "paru" => self.pacman(args),
            "make" | "gmake" => self.make(args),
            "swift" => self.swift(args),
            "gcc" | "g++" | "cc" | "c++" | "clang" | "clang++" => self.c_compiler(args),
            "rustc" => self.flagged_compiler(
                args,
                &["-C", "--codegen"],
                &[
                    "-Clinker",
                    "-Clink-arg",
                    "-Clink-args",
                    "-Z",
                    "@",
                    "--codegen=linker",
                    "--codegen=link-arg",
                ],
                true,
            ),
            "swiftc" => self.flagged_compiler(
                args,
                &[],
                &[
                    "-Xlinker",
                    "-Xcc",
                    "-Xclang-linker",
                    "-Xfrontend",
                    "-Xllvm",
                    "-use-ld",
                    "-ld-path",
                    "-tools-directory",
                    "-plugin-path",
                    "-load-plugin",
                    "-external-plugin-path",
                    "@",
                ],
                false,
            ),
            "javac" | "kotlinc" => self.flagged_compiler(
                args,
                &[],
                &[
                    "-J",
                    "-Xplugin",
                    "@",
                    "-processorpath",
                    "--processor-path",
                    "-processor",
                ],
                false,
            ),
            "cmake" => self.cmake(args),
            "curl" | "wget" | "http" | "https" | "xh" => self.http(name, args),
            "mvn" if args.iter().any(|a| a.text.starts_with("dependency:")) => {
                self.add(InstallPackages);
                self.project_tool(args);
            }
            _ if PROJECT_TOOLS.contains(&name) => self.project_tool(args),
            _ => return false,
        }
        true
    }

    fn project_tool(&mut self, args: &[Word]) {
        if args.iter().any(|a| a.lit().is_none() && !a.glob) {
            self.unparsed();
        }
        self.write_runner();
    }

    fn package(&mut self, ctx: Ctx<'_>, pm: &Pm, args: &[Word]) {
        let texts = lit_args(args);
        if args.is_empty() {
            return self.bare(pm.bare);
        }
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        if args.iter().any(|a| a.dynamic) {
            self.unparsed();
        }
        // apt's `-o Key=Value` can set hooks (`APT::Update::Pre-Invoke`) that run commands.
        if pm.names.contains(&"apt")
            && texts
                .iter()
                .any(|t| t.starts_with("-o") || t.starts_with("--option"))
        {
            self.unparsed();
        }
        if texts.iter().any(|t| {
            pm.danger.iter().any(|d| {
                t == d || t.starts_with(&format!("{d}=")) || (d.ends_with('.') && t.starts_with(d))
            })
        }) {
            self.unparsed();
        }
        // Folder options: the tool runs (and writes) there.
        if !pm.names.contains(&"pip") {
            const DIRS: &[&str] = &[
                "--prefix",
                "-C",
                "--dir",
                "--cwd",
                "--manifest-path",
                "--directory",
                "--project",
                "--working-dir",
                "--workspace-dir",
            ];
            for (k, a) in args.iter().enumerate() {
                let t = a.text.as_str();
                if DIRS.contains(&t) {
                    self.check_dir(args.get(k + 1));
                } else if let Some(v) = DIRS.iter().find_map(|d| t.strip_prefix(&format!("{d}="))) {
                    let w = Word {
                        text: v.to_string(),
                        dynamic: a.dynamic,
                        ..Word::default()
                    };
                    self.check_dir(Some(&w));
                }
            }
        }
        // Global options, then the subcommand. `cargo +nightly`, `yarn workspace NAME`.
        let mut i = 0;
        let mut unknown_option = false;
        while i < texts.len() {
            let t = texts[i];
            if pm.names.contains(&"cargo") && t.starts_with('+') {
                i += 1;
                continue;
            }
            if !t.starts_with('-') || t == "-" {
                break;
            }
            if t == "--" {
                i += 1;
                break;
            }
            if pm.valued.contains(&t) {
                i += 2;
            } else {
                if !(t.contains('=')
                    || pm.flags.contains(&t)
                    || matches!(
                        t,
                        "-q" | "--quiet"
                            | "-s"
                            | "--silent"
                            | "--verbose"
                            | "--json"
                            | "--no-color"
                    ))
                {
                    unknown_option = true;
                }
                i += 1;
            }
        }
        let rest = &args[i.min(args.len())..];
        let rest_texts = &texts[i.min(texts.len())..];
        let Some(&sub) = rest_texts.first() else {
            // Only options: `yarn --cwd web` installs there.
            return if unknown_option {
                self.unparsed()
            } else {
                self.bare(pm.bare)
            };
        };
        if unknown_option {
            self.unparsed();
        }
        let later: Vec<&str> = rest_texts[1..]
            .iter()
            .copied()
            .filter(|t| !t.starts_with('-'))
            .collect();
        if pm.names.contains(&"yarn") {
            if sub == "workspace" {
                return self.package(ctx, pm, rest.get(2..).unwrap_or(&[]));
            }
            if sub == "workspaces" && later.first() == Some(&"foreach") {
                let k = rest.iter().position(|a| a.text == "foreach").unwrap_or(0) + 1;
                let mut j = k;
                while j < rest.len() && rest[j].text.starts_with('-') {
                    j += if matches!(
                        rest[j].text.as_str(),
                        "--include" | "--exclude" | "--from" | "--since"
                    ) {
                        2
                    } else {
                        1
                    };
                }
                return self.package(ctx, pm, &rest[j.min(rest.len())..]);
            }
        }
        if pm.install.contains(&sub) || pm.runner.contains(&sub) {
            return self.add(InstallPackages);
        }
        if later
            .iter()
            .any(|w| pm.install.contains(w) || pm.runner.contains(w))
            && !pm.wrap.contains(&sub)
        {
            // `yarn workspaces foreach … add`, `npm audit fix`: an install somewhere in the line.
            if sub != "run" && sub != "run-script" {
                self.add(InstallPackages);
            }
        }
        if pm.names.contains(&"npm") {
            match sub {
                "version" if !later.is_empty() => return self.add(Commit),
                "audit" if later.contains(&"fix") => return self.add(InstallPackages),
                "init" | "innit" | "create" if !later.is_empty() => {
                    return self.add(InstallPackages);
                }
                "init" | "innit" => return,
                "config" | "c" => {
                    if !matches!(later.first(), Some(&"get") | Some(&"list") | Some(&"ls")) {
                        self.unparsed();
                    }
                    return;
                }
                _ => {}
            }
        }
        if pm.names.contains(&"go") {
            match sub {
                "run" if later.iter().any(|w| w.contains('@')) => return self.add(InstallPackages),
                "env" if rest_texts.iter().any(|t| *t == "-w" || *t == "-u") => {
                    return self.unparsed();
                }
                "mod" if later.first() == Some(&"download") => return self.add(InstallPackages),
                "mod"
                    if !matches!(
                        later.first(),
                        Some(
                            &("tidy"
                                | "download"
                                | "verify"
                                | "graph"
                                | "why"
                                | "edit"
                                | "init"
                                | "vendor")
                        )
                    ) =>
                {
                    return self.unparsed();
                }
                "work"
                    if !matches!(
                        later.first(),
                        Some(&("sync" | "init" | "use" | "edit" | "vendor"))
                    ) =>
                {
                    return self.unparsed();
                }
                _ => {}
            }
        }
        if pm.delete.contains(&sub) {
            return self.add(DeleteFiles);
        }
        if pm.wrap.contains(&sub) {
            let mut j = 1;
            while j < rest.len() && rest[j].text.starts_with('-') && rest[j].text != "--" {
                j += 1;
            }
            if rest.get(j).is_some_and(|a| a.text == "--") {
                j += 1;
            }
            if j >= rest.len() {
                return self.unparsed();
            }
            return self.run(ctx, &rest[j..]);
        }
        if pm.names.contains(&"yarn") && sub == "npm" {
            // `yarn npm publish|login|tag …` talk to the registry; only reads are free.
            if !matches!(later.first(), Some(&("info" | "whoami" | "audit"))) {
                self.unparsed();
            }
            return;
        }
        if pm.free.contains(&sub) || (pm.scripts && COMMON_SCRIPTS.contains(&sub)) {
            self.write_runner();
            return;
        }
        // `yarn jest`, `pnpm vitest`: a package.json script or a binary of the project's own
        // dependencies, which is project code, unless the word is one of the tool's own commands.
        const OWN: &[&str] = &[
            "publish",
            "login",
            "logout",
            "owner",
            "team",
            "tag",
            "version",
            "versions",
            "cache",
            "config",
            "policies",
            "set",
            "plugin",
            "patch",
            "unplug",
            "rebuild",
            "node",
            "deploy",
            "store",
            "server",
            "setup",
            "env",
            "self-update",
            "init",
            "import",
            "npm",
            "dlx",
            "exec",
            "workspace",
            "workspaces",
            "access",
            "adduser",
            "dist-tag",
            "hook",
            "token",
            "unpublish",
            "deprecate",
            "star",
            "stars",
            "whoami",
            "org",
            "profile",
            "search",
            "global",
            "generate-lock-entry",
            "upgrade-interactive",
            "prune",
            "autoclean",
            "check",
            "stage",
            "sdks",
            "pkg",
        ];
        let plain = sub
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && sub
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_:.".contains(&b));
        if pm.scripts && plain && !OWN.contains(&sub) {
            self.write_runner();
            return;
        }
        self.unparsed();
    }

    /// `swift`: build, test and run are project code; `package` by subcommand.
    fn swift(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        if args.iter().any(|a| a.dynamic) {
            return self.unparsed();
        }
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        if texts.iter().any(|t| t.starts_with("--allow-")) {
            return self.unparsed();
        }
        let words: Vec<&str> = texts
            .iter()
            .copied()
            .filter(|t| !t.starts_with('-'))
            .collect();
        match (words.first().copied(), words.get(1).copied()) {
            (Some("build" | "test" | "run"), _) => self.write_runner(),
            (Some(file), None) if file.ends_with(".swift") => self.write_runner(),
            (
                Some("package"),
                Some(
                    "describe" | "dump-package" | "show-dependencies" | "compute-checksum"
                    | "dump-symbol-graph" | "archive-source" | "format-source",
                ),
            ) => self.write_runner(),
            (Some("package"), Some("clean" | "reset" | "purge-cache")) => self.add(DeleteFiles),
            (
                Some("package"),
                Some(
                    "update"
                    | "resolve"
                    | "add-dependency"
                    | "experimental-install"
                    | "experimental-uninstall"
                    | "edit"
                    | "unedit"
                    | "add-product"
                    | "add-target"
                    | "add-target-dependency",
                ),
            ) => self.add(InstallPackages),
            _ => self.unparsed(),
        }
    }

    /// gcc and clang, known options only: options that pick or wrap the programs it runs
    /// (`-wrapper`, `-B`, `-specs`, `-fplugin`, `-Xclang -load`, `-fuse-ld=PATH`, `@file`) and
    /// anything unknown are `Unparsed`.
    fn c_compiler(&mut self, args: &[Word]) {
        const FLAGS: &[&str] = &[
            "-c",
            "-S",
            "-E",
            "-g",
            "-v",
            "-w",
            "-s",
            "-M",
            "-MM",
            "-MD",
            "-MMD",
            "-MP",
            "-pipe",
            "-pedantic",
            "-pedantic-errors",
            "-pthread",
            "-shared",
            "-static",
            "-rdynamic",
            "-nostdlib",
            "-nostdinc",
            "-ansi",
            "--version",
            "-dumpversion",
            "-dumpmachine",
            "-fsyntax-only",
            "-x",
            "-o",
            "-I",
            "-L",
            "-l",
            "-D",
            "-U",
            "-MF",
            "-MT",
            "-MQ",
            "-isystem",
            "-iquote",
            "-idirafter",
            "-include",
            "-arch",
            "-target",
            "--target",
            "-isysroot",
            "--sysroot",
        ];
        const VALUED: &[&str] = &[
            "-x",
            "-o",
            "-I",
            "-L",
            "-l",
            "-D",
            "-U",
            "-MF",
            "-MT",
            "-MQ",
            "-isystem",
            "-iquote",
            "-idirafter",
            "-include",
            "-arch",
            "-target",
            "--target",
            "-isysroot",
            "--sysroot",
        ];
        const PREFIXES: &[&str] = &[
            "-O",
            "-W",
            "-I",
            "-L",
            "-l",
            "-D",
            "-U",
            "-std=",
            "-m",
            "-g",
            "-march=",
            "-mtune=",
            "-o",
            "--target=",
            "--sysroot=",
            "-isystem",
            "-MF",
            "-x",
        ];
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            i += 1;
            let Some(t) = a.lit() else {
                return self.unparsed();
            };
            if t.starts_with('@') {
                // A response file: more options, unread.
                return self.unparsed();
            }
            if !t.starts_with('-') {
                continue;
            }
            let bad_f = t.starts_with("-f")
                && (t.starts_with("-fplugin")
                    || (t.starts_with("-fuse-ld=") && t.contains('/'))
                    || t.starts_with("-fprofile-use=/"));
            let bad_wl = (t.starts_with("-Wl,") || t.starts_with("-Wa,") || t.starts_with("-Wp,"))
                && (t.contains("plugin") || t.contains("-wrap") || t.contains("--dynamic-linker"));
            if bad_f || bad_wl {
                return self.unparsed();
            }
            if t.starts_with("-f") && t.len() > 2 {
                continue;
            }
            // The output file (`-o PATH`, `-oPATH`, `-MF PATH`) is a write like any other.
            if t == "-o" || t == "-MF" {
                self.write_to(args.get(i));
            } else if let Some(v) = t.strip_prefix("-o").filter(|v| !v.is_empty()) {
                let w = Word {
                    text: v.to_string(),
                    ..Word::default()
                };
                self.write_to(Some(&w));
            }
            if VALUED.contains(&t) {
                i += 1;
                continue;
            }
            if t.starts_with("-mllvm") {
                return self.unparsed();
            }
            if FLAGS.contains(&t)
                || PREFIXES
                    .iter()
                    .any(|p| t.starts_with(p) && t.len() > p.len())
            {
                continue;
            }
            // -wrapper, -B, -specs, -Xclang, -Xlinker, --param plugins and anything unknown.
            return self.unparsed();
        }
        self.write_runner();
    }

    /// A compiler with a short list of options that run programs (`rustc -C linker=`,
    /// `swiftc -Xlinker`, `javac -J`): those, `@file`, and dynamic arguments are `Unparsed`.
    fn flagged_compiler(
        &mut self,
        args: &[Word],
        valued_check: &[&str],
        bad: &[&str],
        rustc: bool,
    ) {
        for (k, a) in args.iter().enumerate() {
            let Some(t) = a.lit() else {
                return self.unparsed();
            };
            if bad.iter().any(|b| t.starts_with(b)) {
                return self.unparsed();
            }
            if t == "-o" {
                self.write_to(args.get(k + 1));
            }
            if valued_check.contains(&t) {
                let v = args.get(k + 1).map_or("", |w| w.text.as_str());
                if rustc && (v.starts_with("linker") || v.starts_with("link-arg")) {
                    return self.unparsed();
                }
            }
        }
        self.write_runner();
    }

    fn bare(&mut self, bare: Bare) {
        match bare {
            Bare::Free => {}
            Bare::Install => self.add(InstallPackages),
            Bare::Unparsed => self.unparsed(),
        }
    }

    /// `dpkg`, `rpm`: reads by option, installs by option letters.
    fn cluster_pm(
        &mut self,
        args: &[Word],
        reads: &[&str],
        install_letters: &str,
        install_long: &[&str],
    ) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        let first = texts.first().copied().unwrap_or("");
        if install_long.iter().any(|l| texts.contains(l))
            || texts.iter().any(|t| {
                cluster(t).is_some_and(|c| c.chars().any(|ch| install_letters.contains(ch)))
            })
        {
            return self.add(InstallPackages);
        }
        let rpm_query = first.starts_with("-q") || first == "--query";
        if !(reads.contains(&first) || rpm_query) {
            self.unparsed();
        }
    }

    fn pacman(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        let Some(first) = texts.first().and_then(|t| cluster(t)) else {
            return self.unparsed();
        };
        if first.starts_with('Q')
            || first == "Ss"
            || first == "Si"
            || first.starts_with("Ss")
            || first.starts_with("Si")
        {
            return;
        }
        if first.contains('S') || first.contains('U') || first.contains('R') {
            return self.add(InstallPackages);
        }
        self.unparsed();
    }

    fn pipx(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        match texts.iter().find(|t| !t.starts_with('-')).copied() {
            Some("list" | "environment" | "completions") => {}
            Some(
                "install" | "run" | "inject" | "upgrade" | "upgrade-all" | "reinstall"
                | "reinstall-all" | "uninstall" | "uninstall-all" | "runpip" | "install-all",
            ) => self.add(InstallPackages),
            _ => self.unparsed(),
        }
    }

    fn uv(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        let mut i = 0;
        while i < texts.len() && texts[i].starts_with('-') {
            i += if matches!(
                texts[i],
                "--directory" | "--project" | "--python" | "-p" | "--cache-dir" | "--config-file"
            ) {
                2
            } else {
                1
            };
        }
        let words: Vec<&str> = texts[i.min(texts.len())..]
            .iter()
            .copied()
            .filter(|t| !t.starts_with('-'))
            .collect();
        match (words.first().copied(), words.get(1).copied()) {
            (Some("add" | "sync" | "lock" | "remove"), _) => self.add(InstallPackages),
            (Some("pip"), Some("install" | "sync" | "uninstall" | "compile")) => {
                self.add(InstallPackages)
            }
            (Some("pip"), Some("list" | "show" | "freeze" | "check" | "tree")) => {}
            (Some("tool"), Some("install" | "run" | "upgrade" | "uninstall")) => {
                self.add(InstallPackages)
            }
            (Some("tool"), Some("list" | "dir")) => {}
            (Some("python"), Some("install" | "uninstall" | "pin")) => self.add(InstallPackages),
            (Some("python"), Some("list" | "find" | "dir")) => {}
            (Some("venv" | "tree" | "version" | "build" | "help"), _) => {}
            (Some("run"), _) => {
                let k = args
                    .iter()
                    .position(|a| a.text == "run")
                    .map_or(args.len(), |k| k + 1);
                let mut j = k;
                while j < args.len() && args[j].text.starts_with('-') && args[j].text != "--" {
                    let t = args[j].text.as_str();
                    if t == "--with"
                        || t.starts_with("--with=")
                        || t == "--with-requirements"
                        || t == "--with-editable"
                    {
                        self.add(InstallPackages);
                    }
                    j += if matches!(
                        t,
                        "--with"
                            | "--with-requirements"
                            | "--with-editable"
                            | "--python"
                            | "-p"
                            | "--package"
                            | "--env-file"
                            | "--extra"
                            | "--group"
                            | "--directory"
                            | "--project"
                    ) {
                        2
                    } else {
                        1
                    };
                }
                if args.get(j).is_some_and(|a| a.text == "--") {
                    j += 1;
                }
                if j >= args.len() {
                    return self.unparsed();
                }
                self.run(ctx, &args[j..]);
            }
            _ => self.unparsed(),
        }
    }

    fn bun(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        if texts
            .iter()
            .any(|t| matches!(*t, "-e" | "--eval" | "-p" | "--print"))
        {
            return self.unparsed();
        }
        let Some(first) = texts.iter().find(|t| !t.starts_with('-')).copied() else {
            return self.unparsed();
        };
        match first {
            "add" | "install" | "i" | "update" | "remove" | "rm" | "link" | "unlink" | "create"
            | "upgrade" | "x" | "pm" | "patch" => self.add(InstallPackages),
            "run" | "test" | "build" => self.write_runner(),
            _ if COMMON_SCRIPTS.contains(&first) => self.write_runner(),
            _ if first.contains('/') || first.contains('.') => {
                let _ = ctx;
                self.write_runner()
            }
            _ => self.unparsed(),
        }
    }

    fn deno(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        let Some(first) = texts.iter().find(|t| !t.starts_with('-')).copied() else {
            return self.unparsed();
        };
        let remote = texts.iter().any(|t| {
            t.starts_with("http://")
                || t.starts_with("https://")
                || t.starts_with("npm:")
                || t.starts_with("jsr:")
        });
        match first {
            "install" | "add" | "uninstall" | "remove" | "upgrade" | "outdated" => {
                self.add(InstallPackages)
            }
            "run" | "test" | "fmt" | "lint" | "check" | "task" | "bench" | "doc" | "info"
            | "compile" | "serve" => {
                if remote {
                    self.add(InstallPackages);
                }
                self.write_runner();
            }
            _ => self.unparsed(),
        }
    }

    /// `python [options] (FILE | -m MODULE) [args]`.
    fn python(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        const FLAGS: &str = "bBdEiIOqsSuvxR";
        const VALUED: &str = "WX";
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if a.dynamic {
                return self.unparsed();
            }
            let t = a.text.as_str();
            if t == "-" {
                return self.stdin_program(ctx, false);
            }
            if t == "--" {
                i += 1;
                break;
            }
            if t == "--check-hash-based-pycs" {
                i += 2;
                continue;
            }
            if t.starts_with("--") {
                return self.unparsed();
            }
            let Some(c) = cluster(t) else { break };
            let mut takes = false;
            for (k, ch) in c.char_indices() {
                if ch == 'm' {
                    let value = &c[k + 1..];
                    let (module, next) = if value.is_empty() {
                        (texts.get(i + 1).copied().unwrap_or(""), i + 2)
                    } else {
                        (value, i + 1)
                    };
                    return self.python_module(ctx, module, &args[next.min(args.len())..]);
                }
                if VALUED.contains(ch) {
                    takes = k + 1 == c.len();
                    break;
                }
                if !FLAGS.contains(ch) {
                    // `-c` and anything unknown.
                    return self.unparsed();
                }
            }
            i += if takes { 2 } else { 1 };
        }
        if i < args.len() {
            // A script file: project code.
            return self.write_runner();
        }
        self.stdin_program(ctx, false);
    }

    fn python_module(&mut self, ctx: Ctx<'_>, module: &str, rest: &[Word]) {
        const FREE: &[&str] = &[
            "pytest",
            "unittest",
            "venv",
            "http.server",
            "json.tool",
            "compileall",
            "py_compile",
            "mypy",
            "black",
            "ruff",
            "flake8",
            "pylint",
            "isort",
            "coverage",
            "timeit",
            "cProfile",
            "doctest",
            "build",
            "pydoc",
            "pyflakes",
            "pycodestyle",
            "tabnanny",
            "site",
        ];
        match module {
            "pip" | "pip3" => {
                if let Some(pm) = PMS.iter().find(|pm| pm.names.contains(&"pip")) {
                    self.package(ctx, pm, rest);
                }
            }
            "ensurepip" => self.add(InstallPackages),
            "pipx" => self.pipx(rest),
            "uv" => self.uv(ctx, rest),
            "poetry" | "pipenv" | "pdm" | "conda" => {
                if let Some(pm) = PMS.iter().find(|pm| pm.names.contains(&module)) {
                    self.package(ctx, pm, rest);
                }
            }
            _ if FREE.contains(&module) => self.write_runner(),
            _ => self.unparsed(),
        }
    }

    /// `node [options] FILE [args]` (or `--test`).
    fn node(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        const FLAGS: &[&str] = &[
            "--enable-source-maps",
            "--no-warnings",
            "--trace-warnings",
            "--trace-deprecation",
            "--test",
            "--watch",
            "--preserve-symlinks",
            "--abort-on-uncaught-exception",
            "--expose-gc",
            "--throw-deprecation",
            "--no-deprecation",
            "--pending-deprecation",
            "--trace-uncaught",
            "--test-only",
            "--no-experimental-fetch",
        ];
        const PREFIXES: &[&str] = &[
            "--inspect",
            "--experimental-",
            "--max-old-space-size=",
            "--stack-size=",
            "--unhandled-rejections=",
            "--env-file=",
            "--test-reporter=",
            "--test-name-pattern=",
            "--watch-path=",
            "--require=",
            "--import=",
            "--conditions=",
            "--loader=",
            "--experimental-loader=",
        ];
        const VALUED: &[&str] = &[
            "-r",
            "--require",
            "--import",
            "--loader",
            "--experimental-loader",
            "-C",
            "--conditions",
            "--env-file",
            "--test-reporter",
            "--test-name-pattern",
            "--watch-path",
        ];
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        let mut i = 0;
        let mut test = false;
        while i < args.len() {
            if args[i].dynamic {
                return self.unparsed();
            }
            let t = texts[i];
            if !t.starts_with('-') || t == "-" {
                break;
            }
            if t == "--" {
                i += 1;
                break;
            }
            test |= t == "--test";
            if VALUED.contains(&t) {
                i += 2;
            } else if FLAGS.contains(&t) || PREFIXES.iter().any(|p| t.starts_with(p)) {
                i += 1;
            } else {
                // -e, -p, --eval, --print and anything unknown.
                return self.unparsed();
            }
        }
        match texts.get(i) {
            Some(&"-") => self.stdin_program(ctx, false),
            Some(file)
                if file.starts_with('/')
                    && (file.contains("/node_modules/")
                        || file.contains("npm")
                        || file.contains("yarn")
                        || file.contains("pnpm")) =>
            {
                self.unparsed()
            }
            Some(_) => self.write_runner(),
            None if test => self.write_runner(),
            None => self.stdin_program(ctx, false),
        }
    }

    fn ruby(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        self.cluster_interpreter(ctx, args, "wWvdcyU", "ICE", "r")
    }

    fn perl(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        self.cluster_interpreter(ctx, args, "wWTtcsUX", "I", "Mml0C")
    }

    fn php(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        self.cluster_interpreter(ctx, args, "lnqHs", "Sdtcfz", "")
    }

    /// An interpreter whose options are letters (`ruby -w -I lib x.rb`): `flags` take nothing,
    /// `valued` the rest of the word or the next one, `attached` the rest of the word. Any other
    /// letter (inline code, `-S`, …) is `Unparsed`.
    fn cluster_interpreter(
        &mut self,
        ctx: Ctx<'_>,
        args: &[Word],
        flags: &str,
        valued: &str,
        attached: &str,
    ) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        let mut i = 0;
        while i < args.len() {
            if args[i].dynamic {
                return self.unparsed();
            }
            let t = texts[i];
            if t == "--" {
                i += 1;
                break;
            }
            if t == "-" || t.starts_with("--") {
                return self.unparsed();
            }
            let Some(c) = cluster(t) else { break };
            let mut takes = false;
            for (k, ch) in c.char_indices() {
                if valued.contains(ch) {
                    takes = k + 1 == c.len();
                    break;
                }
                if attached.contains(ch) {
                    break;
                }
                if !flags.contains(ch) {
                    return self.unparsed();
                }
            }
            i += if takes { 2 } else { 1 };
        }
        if i < args.len() {
            return self.write_runner();
        }
        self.stdin_program(ctx, false);
    }

    /// An interpreter run on a script file with no options (`lua x.lua`); anything else asks.
    fn simple_interpreter(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let texts = lit_args(args);
        if texts.len() == 1 && INFO.contains(&texts[0]) {
            return;
        }
        match args.first() {
            Some(a) if !a.dynamic && !a.text.starts_with('-') => self.write_runner(),
            Some(_) => self.unparsed(),
            None => self.stdin_program(ctx, false),
        }
    }

    fn make(&mut self, args: &[Word]) {
        for a in args {
            if let Some(v) = a
                .text
                .strip_prefix("--directory=")
                .or_else(|| a.text.strip_prefix("-C").filter(|v| !v.is_empty()))
            {
                let w = Word {
                    text: v.to_string(),
                    dynamic: a.dynamic,
                    ..Word::default()
                };
                self.check_dir(Some(&w));
            }
        }
        const FLAGS: &[&str] = &[
            "-k",
            "--keep-going",
            "-s",
            "--silent",
            "--quiet",
            "-n",
            "--dry-run",
            "--just-print",
            "-B",
            "--always-make",
            "-i",
            "--ignore-errors",
            "-q",
            "--question",
            "-w",
            "--print-directory",
            "--no-print-directory",
            "-r",
            "-R",
            "-S",
            "-e",
            "-t",
            "--touch",
        ];
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            let Some(t) = a.lit() else {
                return self.unparsed();
            };
            i += 1;
            if t == "-C" || t == "--directory" {
                self.check_dir(args.get(i));
                i += 1;
            } else if t == "-l" || t == "--load-average" {
                i += 1;
            } else if t == "-f" || t == "--file" || t == "--makefile" {
                match args.get(i).and_then(Word::lit) {
                    Some(f) if f != "-" && !f.starts_with("/dev/") => i += 1,
                    _ => return self.unparsed(),
                }
            } else if t.starts_with("-j") || t.starts_with("--jobs") {
                if t == "-j"
                    && args
                        .get(i)
                        .and_then(Word::lit)
                        .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                {
                    i += 1;
                }
            } else if t.starts_with("-C")
                || t.starts_with("--directory=")
                || t.starts_with("-O")
                || t.starts_with("--output-sync")
            {
            } else if let Some(f) = t
                .strip_prefix("--file=")
                .or_else(|| t.strip_prefix("--makefile="))
                .or_else(|| t.strip_prefix("-f"))
            {
                if f == "-" || f.starts_with("/dev/") {
                    return self.unparsed();
                }
            } else if t.starts_with('-') {
                if !FLAGS.contains(&t) {
                    return self.unparsed();
                }
            } else if let Some((name, value)) = t.split_once('=') {
                let name = name.trim_end_matches([':', '+', '?']);
                if dangerous_variable(name)
                    || matches!(name, "SHELL" | ".SHELLFLAGS" | "MAKESHELL")
                    || value.bytes().any(|b| b" ;|&$`()<>'\"\\".contains(&b))
                {
                    return self.unparsed();
                }
            }
        }
        self.write_runner();
    }

    fn cmake(&mut self, args: &[Word]) {
        let texts = lit_args(args);
        if args.iter().any(|a| a.dynamic) {
            return self.unparsed();
        }
        if let Some(k) = texts.iter().position(|t| *t == "-E") {
            return match texts.get(k + 1).copied() {
                Some("rm" | "remove" | "remove_directory") => self.add(DeleteFiles),
                Some(
                    "echo" | "echo_append" | "copy" | "copy_directory" | "copy_if_different"
                    | "make_directory" | "touch" | "touch_nocreate" | "cat" | "compare_files"
                    | "sha256sum" | "md5sum" | "sha1sum" | "capabilities" | "true" | "false"
                    | "rename" | "create_symlink",
                ) => {
                    let ops = &args[(k + 2).min(args.len())..];
                    let writes: Vec<&Word> = match texts[k + 1] {
                        "copy" | "copy_directory" | "copy_if_different" | "rename"
                        | "create_symlink" => ops.last().into_iter().collect(),
                        "make_directory" | "touch" | "touch_nocreate" => ops.iter().collect(),
                        _ => Vec::new(),
                    };
                    for w in writes {
                        self.write_to(Some(w));
                    }
                    if texts[k + 1] == "create_symlink"
                        && let [target, l] = ops
                    {
                        self.link(Some(target), l, true);
                    }
                    self.write_runner()
                }
                _ => self.unparsed(),
            };
        }
        if texts
            .iter()
            .any(|t| *t == "-P" || t.starts_with("--toolchain") || *t == "-C")
        {
            return self.unparsed();
        }
        self.write_runner();
    }

    /// curl, wget and HTTPie: a GitHub API write is a PR or a push; config files and `-e` that
    /// run more are `Unparsed`; output files are writes.
    fn http(&mut self, name: &str, args: &[Word]) {
        let texts = lit_args(args);
        if texts.iter().any(|t| {
            matches!(*t, "-K" | "--config" | "-e" | "--execute" | "--use-askpass")
                || t.starts_with("--config=")
                || t.starts_with("--execute=")
                || (name == "curl" && t.starts_with("-K"))
        }) {
            self.unparsed();
        }
        if let Some(risk) = github_write_kind(&texts) {
            let write = texts.iter().any(|t| {
                t.starts_with("-X")
                    || t.starts_with("--request")
                    || t.starts_with("--method")
                    || t.starts_with("-d")
                    || t.starts_with("--data")
                    || t.starts_with("--json")
                    || t.starts_with("-F")
                    || t.starts_with("--form")
                    || t.starts_with("-T")
                    || t.starts_with("--upload-file")
                    || t.starts_with("--post")
                    || t.starts_with("--body")
                    || matches!(*t, "POST" | "PUT" | "PATCH" | "DELETE")
                    || t.contains(":=")
                    || (name != "curl" && name != "wget" && t.contains('='))
            });
            if write {
                self.add(risk);
            }
        }
        // Output files: checked like any write (outside the project asks).
        let mut named_output = false;
        for (k, a) in args.iter().enumerate() {
            let t = a.text.as_str();
            let value_next = matches!(
                t,
                "-o" | "--output"
                    | "-O"
                    | "--output-document"
                    | "-P"
                    | "--directory-prefix"
                    | "--output-dir"
            );
            let curl_remote =
                name == "curl" && (t == "-O" || t == "--remote-name" || t == "--remote-name-all");
            if curl_remote {
                self.write_runner();
            } else if value_next {
                named_output = true;
                if args.get(k + 1).and_then(Word::lit) != Some("-") {
                    self.write_to(args.get(k + 1));
                }
            } else if let Some(v) = [
                "--output=",
                "--output-document=",
                "--directory-prefix=",
                "--output-dir=",
            ]
            .iter()
            .find_map(|p| t.strip_prefix(p))
            {
                named_output = true;
                if v != "-" {
                    let w = Word {
                        text: v.to_string(),
                        dynamic: a.dynamic,
                        ..Word::default()
                    };
                    self.write_to(Some(&w));
                }
            }
        }
        if name == "wget" && !named_output {
            // wget saves into the current folder under the URL's name.
            self.write_unknown();
        }
        if args.iter().any(|a| a.dynamic) && texts.iter().any(|t| t.contains("github")) {
            self.unparsed();
        }
    }

    /// `gh api PATH`.
    pub(super) fn gh_api(&mut self, words: &[&str]) {
        if words
            .iter()
            .any(|t| t.contains("pulls") || t.contains("/merge"))
        {
            self.add(OpenPr);
        } else {
            self.unparsed();
        }
    }
}
