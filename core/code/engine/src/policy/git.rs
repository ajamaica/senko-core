//! `git`, `hub` and `gh`.

use super::parse::Word;
use super::rules::{benign_git_key, cluster, cluster_has, has_any, lit_args};
use super::{Classifier, Ctx, Risk};

use Risk::*;

/// Git commands that change no history and run no program by themselves (some with rules).
const FREE_COMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "shortlog",
    "branch",
    "rev-parse",
    "rev-list",
    "ls-files",
    "ls-tree",
    "ls-remote",
    "blame",
    "annotate",
    "add",
    "stage",
    "mv",
    "checkout",
    "switch",
    "restore",
    "stash",
    "fetch",
    "remote",
    "tag",
    "describe",
    "grep",
    "cat-file",
    "show-ref",
    "for-each-ref",
    "merge-base",
    "name-rev",
    "config",
    "help",
    "version",
    "init",
    "clone",
    "worktree",
    "diff-tree",
    "diff-index",
    "diff-files",
    "count-objects",
    "check-ignore",
    "check-attr",
    "check-mailmap",
    "var",
    "whatchanged",
    "reflog",
    "notes",
    "bisect",
    "submodule",
    "lfs",
    "format-patch",
    "apply",
    "archive",
    "bundle",
    "show-branch",
    "range-diff",
    "cherry",
    "verify-commit",
    "verify-tag",
    "fsck",
    "sparse-checkout",
    "hash-object",
    "interpret-trailers",
    "stripspace",
    "check-ref-format",
    "column",
    "request-pull",
];

/// Git commands with a risk of their own.
const RISKY_COMMANDS: &[&str] = &[
    "commit",
    "push",
    "reset",
    "rebase",
    "merge",
    "cherry-pick",
    "revert",
    "am",
    "pull",
    "rm",
    "clean",
    "filter-branch",
    "filter-repo",
    "replace",
    "update-ref",
    "fast-import",
    "replay",
    "send-email",
    "send-pack",
    "http-push",
    "subtree",
    "citool",
];

/// Commands that change the working tree's files (a script read may be one of them).
const TREE_WRITERS: &[&str] = &[
    "checkout",
    "restore",
    "switch",
    "reset",
    "stash",
    "apply",
    "am",
    "pull",
    "merge",
    "cherry-pick",
    "revert",
    "rebase",
    "mv",
    "rm",
    "clean",
    "clone",
    "worktree",
    "read-tree",
    "checkout-index",
    "sparse-checkout",
    "submodule",
    "filter-branch",
    "filter-repo",
    "lfs",
];

/// `git reset` that only unstages: no mode option, and either nothing, `HEAD`, or paths after
/// `--` (with nothing or `HEAD` before it), or `HEAD` followed by paths.
fn reset_unstages(texts: &[&str]) -> bool {
    if texts.iter().any(|t| {
        matches!(*t, "--soft" | "--mixed" | "--hard" | "--merge" | "--keep")
            || t.starts_with("--recurse")
    }) {
        return false;
    }
    let operands: Vec<&str> = texts
        .iter()
        .copied()
        .filter(|t| !t.starts_with('-'))
        .collect();
    match texts.iter().position(|t| *t == "--") {
        Some(k) => {
            let before: Vec<&&str> = texts[..k].iter().filter(|t| !t.starts_with('-')).collect();
            before.is_empty() || (before.len() == 1 && *before[0] == "HEAD")
        }
        None => operands.is_empty() || operands[0] == "HEAD",
    }
}

impl Classifier {
    pub(super) fn git(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let mut j = 0;
        let mut other_dir = false;
        while j < args.len() {
            let a = &args[j];
            if a.dynamic {
                return self.unparsed();
            }
            let t = a.text.as_str();
            match t {
                "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
                | "--attr-source" => {
                    other_dir |= t != "--namespace" && t != "--attr-source";
                    // Git writes in that folder (`git -C /abs init`): check it like a write.
                    if matches!(t, "-C" | "--git-dir" | "--work-tree") {
                        self.check_dir(args.get(j + 1));
                    }
                    j += 2;
                    continue;
                }
                "-c" => {
                    match args.get(j + 1) {
                        Some(kv)
                            if kv.lit().is_some_and(|kv| {
                                benign_git_key(kv.split('=').next().unwrap_or(""))
                            }) => {}
                        _ => self.unparsed(),
                    }
                    j += 2;
                    continue;
                }
                "--no-pager"
                | "-p"
                | "--paginate"
                | "-P"
                | "--bare"
                | "--literal-pathspecs"
                | "--glob-pathspecs"
                | "--noglob-pathspecs"
                | "--icase-pathspecs"
                | "--no-replace-objects"
                | "--no-optional-locks"
                | "--no-lazy-fetch"
                | "--no-advice"
                | "--exec-path" => {
                    j += 1;
                    continue;
                }
                "--version" | "-v" | "--help" | "-h" | "--html-path" | "--man-path"
                | "--info-path" => return,
                _ => {}
            }
            if [
                "--git-dir=",
                "--work-tree=",
                "--namespace=",
                "--super-prefix=",
                "--attr-source=",
                "--list-cmds=",
            ]
            .iter()
            .any(|p| t.starts_with(p))
            {
                j += 1;
                continue;
            }
            if t.starts_with('-') {
                // --exec-path=…, --config-env, and anything unknown.
                return self.unparsed();
            }
            break;
        }
        let Some(sub) = args.get(j) else { return };
        self.other_git_dir = other_dir;
        self.git_subcommand(ctx, &sub.text, &args[j + 1..]);
        self.other_git_dir = false;
    }

    pub(super) fn git_subcommand(&mut self, ctx: Ctx<'_>, sub: &str, args: &[Word]) {
        if !FREE_COMMANDS.contains(&sub) && !RISKY_COMMANDS.contains(&sub) {
            // Plumbing, maintenance (gc, prune), tools that run programs (difftool, gui) and
            // names that may be aliases.
            return self.unparsed();
        }
        // A variable may hold an option that runs something (--upload-pack=…) or forces, and so
        // may a glob (a file named `--amend`); globs are fine where no option is dangerous.
        const GLOB_SAFE: &[&str] = &[
            "add", "stage", "diff", "log", "show", "status", "blame", "annotate", "ls-files", "mv",
            "rm", "restore", "shortlog",
        ];
        if args
            .iter()
            .any(|a| a.dynamic || ((a.glob || a.brace) && !GLOB_SAFE.contains(&sub)))
        {
            self.unparsed();
        }
        let texts = lit_args(args);
        // Options that make git run a program, or read a config that can.
        const RUNS: &[&str] = &[
            "--upload-pack",
            "--receive-pack",
            "--exec",
            "--ext-diff",
            "--textconv",
            "--config",
            "--template",
            "--open-files-in-pager",
            "--config-env",
        ];
        if texts.iter().any(|t| {
            t.contains("ext::")
                || (RUNS
                    .iter()
                    .any(|r| *t == *r || t.starts_with(&format!("{r}=")))
                    && !(sub == "rebase" && t.starts_with("--exec")))
        }) {
            self.unparsed();
        }
        if TREE_WRITERS.contains(&sub) {
            self.write_unknown();
        }
        // Files git writes by option: `--output=F`, `archive -o F`, `format-patch -o DIR`.
        for (k, a) in args.iter().enumerate() {
            let t = a.text.as_str();
            let next = matches!(t, "--output" | "--output-directory")
                || (t == "-o" && matches!(sub, "archive" | "format-patch"));
            if next {
                self.write_to(args.get(k + 1));
            } else if let Some(v) = t
                .strip_prefix("--output=")
                .or_else(|| t.strip_prefix("--output-directory="))
            {
                let w = Word {
                    text: v.to_string(),
                    dynamic: a.dynamic,
                    ..Word::default()
                };
                self.write_to(Some(&w));
            }
        }
        let words: Vec<&str> = texts
            .iter()
            .copied()
            .filter(|t| !t.starts_with('-'))
            .collect();
        let first = words.first().copied().unwrap_or("");
        let has = |o: &str| texts.contains(&o);
        let abort = texts
            .iter()
            .any(|t| matches!(*t, "--abort" | "--quit" | "--skip" | "--show-current-patch"));
        match sub {
            "commit" => self.add(if has("--amend") {
                RewriteHistory
            } else {
                Commit
            }),
            "citool" => self.add(Commit),
            "merge" | "cherry-pick" | "revert" | "am" if !abort => self.add(Commit),
            "merge" | "cherry-pick" | "revert" | "am" => {}
            "push" => self.git_push(&texts),
            "send-email" | "send-pack" | "http-push" => self.add(Push),
            "lfs" => match first {
                "push" => self.add(Push),
                "install" | "update" | "uninstall" | "migrate" => self.unparsed(),
                _ => {}
            },
            "subtree" => match first {
                "push" => self.add(Push),
                _ => self.add(Commit),
            },
            // `git reset [HEAD] [--] PATHS` and a bare `git reset` only unstage: free. Anything
            // naming another commit, or a mode, moves the branch.
            "reset" if reset_unstages(&texts) => {}
            "reset" | "filter-repo" | "replace" | "fast-import" | "replay" | "update-ref" => {
                self.add(RewriteHistory)
            }
            "rebase" => {
                self.add(RewriteHistory);
                self.option_scripts(ctx, args, &["-x", "--exec"]);
            }
            "filter-branch" => {
                self.add(RewriteHistory);
                self.option_scripts(
                    ctx,
                    args,
                    &[
                        "--env-filter",
                        "--tree-filter",
                        "--index-filter",
                        "--parent-filter",
                        "--msg-filter",
                        "--commit-filter",
                        "--tag-name-filter",
                    ],
                );
            }
            "branch" => {
                let force = texts
                    .iter()
                    .any(|t| *t == "--force" || cluster_has(t, 'f', "mtu"));
                let big = texts.iter().any(|t| {
                    cluster_has(t, 'D', "mtu")
                        || cluster_has(t, 'M', "mtu")
                        || cluster_has(t, 'C', "mtu")
                });
                // -D, -M, -C and -f (also with -d) move or drop a branch that may not be merged.
                if big || force {
                    self.add(RewriteHistory);
                }
                // A new upstream changes where a later approved push goes.
                if texts.iter().any(|t| {
                    t.starts_with("--set-upstream") || *t == "-u" || cluster_has(t, 'u', "mtc")
                }) {
                    self.unparsed();
                }
            }
            "tag"
                if texts.iter().any(|t| {
                    matches!(*t, "--delete" | "--force")
                        || cluster_has(t, 'd', "mFu")
                        || cluster_has(t, 'f', "mFu")
                }) =>
            {
                self.add(RewriteHistory)
            }
            "reflog" if matches!(first, "expire" | "delete") => self.add(RewriteHistory),
            "notes" if !matches!(first, "" | "list" | "show" | "get-ref") => self.add(Commit),
            "stash" if matches!(first, "drop" | "clear") => self.add(RewriteHistory),
            "checkout" => {
                if texts
                    .iter()
                    .any(|t| *t == "--orphan" || cluster_has(t, 'B', "b"))
                {
                    self.add(RewriteHistory);
                }
                if self.checkout_discards(args) {
                    self.add(DeleteFiles);
                }
            }
            "restore" => {
                let staged = texts.iter().any(|t| matches!(*t, "--staged" | "-S"));
                let worktree = texts
                    .iter()
                    .any(|t| matches!(*t, "--worktree" | "-W") || cluster_has(t, 'W', "s"));
                if !staged || worktree {
                    self.add(DeleteFiles);
                }
            }
            "switch" => {
                if texts.iter().any(|t| {
                    matches!(*t, "--force-create" | "--orphan") || cluster_has(t, 'C', "c")
                }) {
                    self.add(RewriteHistory);
                }
                if texts
                    .iter()
                    .any(|t| matches!(*t, "-f" | "--force" | "--discard-changes"))
                {
                    self.add(DeleteFiles);
                }
            }
            "pull" => {
                let rebase = texts.iter().any(|t| {
                    *t == "-r"
                        || *t == "--rebase"
                        || (t.starts_with("--rebase=") && *t != "--rebase=false")
                });
                self.add(if rebase { RewriteHistory } else { Commit });
                if self.forced_refspecs(&texts) {
                    self.add(RewriteHistory);
                }
                self.git_runs_remote(&texts, false);
            }
            "fetch" => {
                if self.forced_refspecs(&texts) {
                    self.add(RewriteHistory);
                }
                self.git_runs_remote(&texts, false);
            }
            "rm" => self.add(DeleteFiles),
            "clean" => self.git_clean(&texts),
            // Pointing a remote somewhere else changes where a later approved push goes.
            "remote" if !matches!(first, "" | "show" | "get-url" | "update" | "prune") => {
                self.unparsed()
            }
            "worktree" => match first {
                "remove" => self.add(DeleteFiles),
                "add" => self.write_to(args.iter().filter(|a| !a.text.starts_with('-')).nth(1)),
                "" | "list" | "prune" | "lock" | "unlock" | "move" | "repair" => {}
                _ => self.unparsed(),
            },
            "submodule" if first == "foreach" => {
                let rest: Vec<&Word> = args
                    .iter()
                    .skip_while(|a| a.text != "foreach")
                    .skip(1)
                    .filter(|a| !matches!(a.text.as_str(), "--recursive" | "-q" | "--quiet"))
                    .collect();
                if rest.iter().any(|a| a.lit().is_none()) {
                    self.unparsed();
                } else if !rest.is_empty() {
                    let text = rest
                        .iter()
                        .map(|a| a.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.text(&text, ctx.depth + 1);
                }
            }
            "bisect" if first == "run" => {
                let k = args
                    .iter()
                    .position(|a| a.text == "run")
                    .map_or(args.len(), |k| k + 1);
                self.run(ctx, &args[k..]);
            }
            "config" => self.git_config(&texts),
            "grep"
                if texts.iter().any(|t| {
                    t.starts_with("--open-files-in-pager") || cluster_has(t, 'O', "efABCm")
                }) =>
            {
                self.unparsed()
            }
            // `-c key=value` and `-u PROGRAM` for the new repository.
            "clone"
                if texts
                    .iter()
                    .any(|t| t.starts_with("-c") || t.starts_with("-u")) =>
            {
                self.unparsed()
            }
            // The new repository's folder: the operand after the URL.
            "clone" => {
                const VALUED: &[&str] = &[
                    "-b",
                    "--branch",
                    "-o",
                    "--origin",
                    "--depth",
                    "--reference",
                    "--separate-git-dir",
                    "-j",
                    "--jobs",
                    "--filter",
                ];
                let mut ops = Vec::new();
                let mut k = 0;
                while k < args.len() {
                    let t = args[k].text.as_str();
                    if VALUED.contains(&t) {
                        k += 2;
                        continue;
                    }
                    if !t.starts_with('-') {
                        ops.push(&args[k]);
                    }
                    k += 1;
                }
                if let Some(dest) = ops.get(1) {
                    self.write_to(Some(dest));
                }
            }
            "ls-remote" => self.git_runs_remote(&texts, true),
            _ => {}
        }
    }

    /// `git clean` deletes unless the line is an unambiguous dry run: `-n` and nothing but
    /// options it understands (an `-e`/`--exclude` value is skipped, never read as `-n`).
    fn git_clean(&mut self, texts: &[&str]) {
        let mut i = 0;
        let mut dry = false;
        let mut understood = true;
        while i < texts.len() {
            let t = texts[i];
            i += 1;
            match t {
                "-n" | "--dry-run" => dry = true,
                "-d" | "-x" | "-X" | "-q" | "--quiet" => {}
                "-e" | "--exclude" => i += 1,
                "--" => break,
                _ if t.starts_with("--exclude=") => {}
                _ if t.starts_with("-e") => {}
                _ if cluster(t).is_some_and(|c| c.chars().all(|ch| "ndxXq".contains(ch))) => {
                    dry |= t.contains('n');
                }
                _ if t.starts_with('-') => understood = false,
                _ => {}
            }
        }
        if !(dry && understood) {
            self.add(DeleteFiles);
        }
    }

    /// A fetch refspec that moves a local ref: `+src:dst`, `src:dst`, or `--force`.
    fn forced_refspecs(&self, texts: &[&str]) -> bool {
        texts
            .iter()
            .any(|t| matches!(*t, "--force" | "-f") || cluster_has(t, 'f', ""))
            || texts
                .iter()
                .filter(|t| !t.starts_with('-'))
                .skip(1)
                .any(|t| t.starts_with('+') || t.contains(':'))
    }

    fn git_push(&mut self, texts: &[&str]) {
        if has_any(texts, &["--receive-pack", "--exec", "--repo"]) {
            self.unparsed();
        }
        let rewrite = texts.iter().any(|t| {
            matches!(
                *t,
                "--force" | "--force-if-includes" | "--mirror" | "--delete" | "--prune"
            ) || t.starts_with("--force-with-lease")
                || cluster_has(t, 'f', "o")
                || cluster_has(t, 'd', "o")
                || (!t.starts_with('-')
                    && (t.starts_with('+')
                        || t.starts_with(':')
                        || t.contains(":+")
                        || t.contains(" +")))
        });
        self.add(if rewrite { RewriteHistory } else { Push });
    }

    /// Options that make git run a program for the remote side.
    fn git_runs_remote(&mut self, texts: &[&str], short_u: bool) {
        if has_any(texts, &["--upload-pack", "--exec", "--receive-pack"])
            || (short_u && texts.iter().any(|t| t.starts_with("-u")))
        {
            self.unparsed();
        }
    }

    /// Values of options whose text git runs with the shell (`rebase -x CMD`).
    fn option_scripts(&mut self, ctx: Ctx<'_>, args: &[Word], options: &[&str]) {
        for (k, a) in args.iter().enumerate() {
            let t = a.text.as_str();
            if options.contains(&t) {
                match args.get(k + 1) {
                    Some(w) => self.script_word(ctx, w),
                    None => self.unparsed(),
                }
            } else if let Some(v) = options
                .iter()
                .find_map(|o| t.strip_prefix(&format!("{o}=")))
            {
                if a.dynamic {
                    self.unparsed();
                } else {
                    self.text(v, ctx.depth + 1);
                }
            }
        }
    }

    /// `git config`: reading is free; writing a key that can run programs asks.
    /// `git config`: only reads (`--get*`, `--list`/`-l`, `get`, `list`) are free; a write may
    /// point a remote, a hook folder or a program anywhere.
    fn git_config(&mut self, texts: &[&str]) {
        const READ: &[&str] = &[
            "--get",
            "--get-all",
            "--get-regexp",
            "--get-urlmatch",
            "--list",
            "-l",
            "--get-color",
            "--get-colorbool",
        ];
        let operands: Vec<&str> = texts
            .iter()
            .copied()
            .filter(|t| !t.starts_with('-'))
            .collect();
        let read = texts.iter().any(|t| READ.contains(t))
            || matches!(operands.first(), Some(&("get" | "list")));
        let writes = texts.iter().any(|t| {
            matches!(
                *t,
                "--add"
                    | "--unset"
                    | "--unset-all"
                    | "--replace-all"
                    | "--rename-section"
                    | "--remove-section"
                    | "-e"
                    | "--edit"
            )
        });
        if !read || writes {
            self.unparsed();
        }
    }

    /// Whether `git checkout ARGS` writes files from the index or a commit over the work tree,
    /// throwing away changes. Only plain branch-name words are free: anything that is or may
    /// be a path (after `--`, pathspec magic, `.`-leading, globs, `..`, a trailing `/`, a word
    /// naming something in the project, or any operand when git runs in another folder) is
    /// DeleteFiles. Without a project a word with a dot can't be told from a file: DeleteFiles.
    fn checkout_discards(&self, args: &[Word]) -> bool {
        let mut i = 0;
        let mut operands = Vec::new();
        while i < args.len() {
            let a = &args[i];
            let t = a.text.as_str();
            i += 1;
            if a.dynamic || a.glob || a.brace {
                return true;
            }
            match t {
                "--" => return i < args.len(),
                "-f" | "--force" | "-p" | "--patch" | "--ours" | "--theirs" | "-m" | "--merge" => {
                    return true;
                }
                "-b" | "-B" | "--orphan" | "--conflict" => i += 1,
                _ if t.starts_with("--pathspec-from-file") => return true,
                _ if t.starts_with('-') => {}
                _ => operands.push(t),
            }
        }
        if self.other_git_dir && !operands.is_empty() {
            return true;
        }
        let has_project = self.root.is_some();
        operands.iter().any(|w| {
            w.contains(':')
                || w.starts_with('.')
                || w.contains("..")
                || w.ends_with('/')
                || w.bytes().any(|b| b"*?[".contains(&b))
                || self.project_has(w)
                || (!has_project && w.rsplit('/').next().is_some_and(|last| last.contains('.')))
        })
    }

    pub(super) fn hub(&mut self, ctx: Ctx<'_>, args: &[Word]) {
        let first = args
            .iter()
            .find(|a| !a.text.starts_with('-'))
            .map(|a| a.text.as_str());
        match first {
            Some("pull-request") => self.add(OpenPr),
            Some("api" | "delete" | "release" | "create" | "fork" | "sync" | "gist") => {
                self.unparsed()
            }
            Some("browse" | "ci-status" | "compare" | "issue" | "pr") => {}
            _ => self.git(ctx, args),
        }
    }

    pub(super) fn gh(&mut self, args: &[Word]) {
        let mut words = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if a.dynamic {
                return self.unparsed();
            }
            let t = a.text.as_str();
            if t == "-R" || t == "--repo" {
                i += 2;
                continue;
            }
            if t == "--version" || t == "--help" || t == "-h" {
                return;
            }
            if !t.starts_with('-') {
                words.push(t);
            }
            i += 1;
        }
        const READS: &[&str] = &[
            "list", "view", "status", "diff", "checks", "watch", "download", "ls", "clone",
        ];
        const GROUPS: &[&str] = &[
            "issue",
            "run",
            "repo",
            "release",
            "workflow",
            "gist",
            "cache",
            "label",
            "secret",
            "variable",
            "codespace",
            "project",
            "org",
            "ruleset",
            "attestation",
            "ssh-key",
            "gpg-key",
        ];
        match (words.first().copied(), words.get(1).copied()) {
            (None, _) => {}
            (Some("api"), _) => self.gh_api(&words),
            (Some("pr"), Some("create")) => self.add(OpenPr),
            (Some("pr"), Some("merge")) => self.add(Push),
            (Some("pr"), Some(v)) if READS.contains(&v) || v == "checkout" => {}
            (Some("status" | "browse" | "search" | "help" | "version" | "completion"), _) => {}
            (Some(g), Some(v)) if GROUPS.contains(&g) && READS.contains(&v) => {}
            _ => self.unparsed(),
        }
    }
}
