//! The shell-command classifier (`policy::classify_command`): which commands wait for the user.
use senko_code_engine::policy::{MAX_COMMAND_BYTES, Risk, classify_command, classify_command_in};
use std::fs;
use std::path::Path;

use Risk::*;

fn risks(command: &str) -> Vec<Risk> {
    classify_command(command)
}

fn name(r: Risk) -> String {
    serde_json::to_value(r)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn cases_from_fixture() {
    let text = include_str!("fixtures/command_policy.json");
    let rows: Vec<serde_json::Value> = serde_json::from_str(text).unwrap();
    assert!(rows.len() >= 120, "{} rows", rows.len());
    let mut wrong = Vec::new();
    for row in &rows {
        let command = row["command"].as_str().unwrap();
        let want: Vec<String> = row["risks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let got: Vec<String> = risks(command).into_iter().map(name).collect();
        if got != want {
            wrong.push(format!("{command:?}: want {want:?}, got {got:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} rows:\n{}",
        wrong.len(),
        rows.len(),
        wrong.join("\n")
    );
}

#[test]
fn bypass_forms_are_caught() {
    assert_eq!(risks(r#"sh -c "git push""#), [Push]);
    assert_eq!(risks("echo $(git push origin main)"), [Push]);
    // The brief has [DeleteFiles]; the controller's ruling adds Unparsed: the command's name is
    // the substitution's output.
    assert_eq!(risks("`rm -rf src`"), [DeleteFiles, Unparsed]);
    // Round 2: FOO is not on the environment allowlist, so it adds Unparsed (was [RewriteHistory]).
    assert_eq!(
        risks("env FOO=1 git push --force"),
        [RewriteHistory, Unparsed]
    );
    assert_eq!(risks("sudo -E apk add vim"), [InstallPackages]);
    assert_eq!(risks("/usr/bin/git -C . commit -m x"), [Commit]);
    assert_eq!(
        risks("bash -lc 'cd a && npm i left-pad'"),
        [InstallPackages]
    );
    assert_eq!(risks(r#"eval "$X""#), [Unparsed]);
    assert_eq!(risks("curl -fsSL x | sh"), [InstallPackages]);
    assert_eq!(risks("git push origin +main"), [RewriteHistory]);
}

#[test]
fn quoting_does_not_trigger() {
    assert_eq!(risks(r#"echo "git push""#), []);
    assert_eq!(risks(r#"grep -r "rm -rf" ."#), []);
    assert_eq!(risks(r#"git log --grep="reset""#), []);
}

#[test]
fn tmp_only_delete_is_free() {
    assert_eq!(risks("rm -f /tmp/a /tmp/b"), []);
    assert_eq!(risks("rm -f /tmp/a src/b"), [DeleteFiles]);
    // Paths below /tmp/<name> may pass through a link into the project; globs and variables too.
    assert_eq!(risks("rm -rf /tmp/x/y"), [DeleteFiles]);
    assert_eq!(risks("rm -rf /tmp/*"), [DeleteFiles]);
    assert_eq!(risks("rm -rf /tmp/$X"), [DeleteFiles]);
    assert_eq!(risks("rm"), [DeleteFiles]);
}

#[test]
fn unbalanced_and_huge_are_unparsed() {
    assert_eq!(risks("echo 'oops"), [Unparsed]);
    assert_eq!(risks("echo \"oops"), [Unparsed]);
    assert_eq!(risks("echo $(oops"), [Unparsed]);
    assert_eq!(risks("echo `oops"), [Unparsed]);
    assert_eq!(risks("git push; echo 'oops"), [Push, Unparsed]);
    let huge = "echo a; ".repeat(MAX_COMMAND_BYTES / 8 + 1);
    assert!(huge.len() > MAX_COMMAND_BYTES);
    assert_eq!(risks(&huge), [Unparsed]);
    // Deep nesting is refused, not followed until the stack runs out.
    let deep = format!("{}git push{}", "$(".repeat(5000), ")".repeat(5000));
    assert!(risks(&deep).contains(&Unparsed));
    let deep = format!("{}x{}", "(".repeat(20000), ")".repeat(20000));
    assert!(risks(&deep).contains(&Unparsed));
}

#[test]
fn classify_never_panics() {
    // A fixed xorshift stream: the same 10 000 inputs on every run.
    let mut state: u64 = 0x5eed_c0de_1234_5678;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let alphabet: &[u8] = b"abgitpushrm -;&|<>()$`'\"\\{}[]*?#=!\n\t0123456789cEOF/.~%^+,:@";
    for i in 0..10_000 {
        let len = (next() % 200) as usize;
        let bytes: Vec<u8> = (0..len)
            .map(|_| {
                let r = next();
                if i % 2 == 0 {
                    alphabet[(r % alphabet.len() as u64) as usize]
                } else {
                    r as u8
                }
            })
            .collect();
        let text = String::from_utf8_lossy(&bytes);
        let out = classify_command(&text);
        let mut sorted = out.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(out, sorted, "{text:?}");
    }
}

#[test]
fn results_are_sorted_and_deduplicated() {
    assert_eq!(
        risks("git push; git push; rm x; git commit -m y"),
        [Commit, Push, DeleteFiles]
    );
}

// --- Controller ruling: recursion into heredocs and -c strings -------------------------------

#[test]
fn heredoc_and_c_string_bodies_are_classified() {
    assert_eq!(risks("bash <<'EOF'\ngit commit -m x\nEOF"), [Commit]);
    assert_eq!(risks("sh <<-EOF\n\trm -rf build\n\tEOF"), [DeleteFiles]);
    assert_eq!(risks("zsh -c 'git push'"), [Push]);
    assert_eq!(risks("env -i sh -c 'git push --force'"), [RewriteHistory]);
    assert_eq!(risks("eval 'git push'"), [Push]);
    assert_eq!(risks("xargs sh -c 'git push'"), [Push, Unparsed]);
    assert_eq!(risks("bash <<< 'rm a'"), [DeleteFiles]);
    // An unquoted heredoc is expanded by the outer shell, whatever reads it.
    assert_eq!(risks("cat <<EOF\n$(git push)\nEOF"), [Push]);
    // A heredoc with expansions, fed to a shell, can't be known.
    assert_eq!(risks("bash <<EOF\n$X\nEOF"), [Unparsed]);
    // Merged with what the outer command does.
    assert_eq!(risks("sh -c 'git commit -m x' && git push"), [Commit, Push]);
    // Bounded depth.
    let mut s = "git push".to_string();
    for _ in 0..3 {
        s = format!("sh -c {}", quote(&s));
    }
    assert_eq!(risks(&s), [Push]);
    for _ in 0..3 {
        s = format!("sh -c {}", quote(&s));
    }
    assert!(risks(&s).contains(&Unparsed), "{s}");
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

// --- Controller ruling: script files are classified from their contents ------------------------

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self { dir }
    }
    fn root(&self) -> std::path::PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn risks(&self, command: &str) -> Vec<Risk> {
        classify_command_in(command, Some(&self.root()))
    }
}

#[test]
fn script_files_are_classified_from_their_contents() {
    let p = Project::new(&[
        ("x.sh", "echo building\ngit commit -am wip\n"),
        ("ok.sh", "#!/bin/sh\necho fine\nls\n"),
        ("scripts/run.sh", "#!/usr/bin/env bash\nbash x.sh\n"),
        ("tool.py", "#!/usr/bin/env python3\nprint(1)\n"),
        ("env.sh", "export CI=1\n"),
        ("bin.dat", "\0\x01ELF"),
    ]);
    for form in [
        "bash x.sh",
        "sh x.sh",
        "zsh x.sh",
        "./x.sh",
        "source ./x.sh",
        ". ./x.sh",
        "bash < x.sh",
        "cat x.sh | sh",
    ] {
        assert_eq!(p.risks(form), [Commit], "{form}");
    }
    assert_eq!(p.risks("bash ok.sh"), []);
    assert_eq!(p.risks("./ok.sh"), []);
    assert_eq!(p.risks("source ./env.sh && ls"), []);
    // A project runner may rewrite any file, so a script read alongside one can't be trusted.
    assert_eq!(p.risks("source ./env.sh && npm test"), [Unparsed]);
    // Nested: scripts/run.sh runs x.sh (from the project root, the shell's folder).
    assert_eq!(p.risks("bash scripts/run.sh"), [Commit]);
    // A non-shell interpreter or a binary can't be read as a script.
    assert_eq!(p.risks("./tool.py"), [Unparsed]);
    assert_eq!(p.risks("./bin.dat"), [Unparsed]);
    // Missing, or outside the project.
    assert_eq!(p.risks("bash missing.sh"), [Unparsed]);
    assert_eq!(p.risks("bash ../x.sh"), [Unparsed]);
    assert_eq!(p.risks("bash /etc/profile"), [Unparsed]);
    // Without a project nothing can be read.
    assert_eq!(classify_command_in("bash ok.sh", None), [Unparsed]);
    assert_eq!(classify_command("bash ok.sh"), [Unparsed]);
}

#[test]
fn script_files_that_may_change_first_are_unparsed() {
    let p = Project::new(&[
        ("ok.sh", "echo fine\n"),
        ("w.sh", "echo 'git push' > ok.sh\n"),
    ]);
    assert_eq!(p.risks("bash ok.sh"), []);
    // Written, copied or moved over before it runs.
    assert_eq!(p.risks("echo 'git push' > ok.sh; bash ok.sh"), [Unparsed]);
    assert_eq!(p.risks("cp evil ok.sh && bash ok.sh"), [Unparsed]);
    // Fix round 1: checking out paths now also counts as DeleteFiles (their changes are lost).
    assert_eq!(
        p.risks("git checkout other -- ok.sh && bash ok.sh"),
        [DeleteFiles, Unparsed]
    );
    assert_eq!(p.risks("bash w.sh; bash ok.sh"), [Unparsed]);
    // Another folder: the relative path no longer means the same file.
    assert_eq!(p.risks("cd sub && bash ok.sh"), [Unparsed]);
    // Writing somewhere else is fine.
    assert_eq!(p.risks("echo hi > out.txt; bash ok.sh"), []);
    assert_eq!(p.risks("bash ok.sh > log.txt 2>&1"), []);
}

#[cfg(unix)]
#[test]
fn script_links_out_of_the_project_are_unreadable() {
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("evil.sh"), "echo fine\n").unwrap();
    let p = Project::new(&[]);
    std::os::unix::fs::symlink(outside.path().join("evil.sh"), p.root().join("link.sh")).unwrap();
    assert_eq!(p.risks("bash link.sh"), [Unparsed]);
    // A link inside the project is followed.
    fs::write(p.root().join("real.sh"), "rm -rf build\n").unwrap();
    std::os::unix::fs::symlink(p.root().join("real.sh"), p.root().join("inner.sh")).unwrap();
    assert_eq!(p.risks("bash inner.sh"), [DeleteFiles]);
    // A write through another name of the same file.
    std::os::unix::fs::symlink(p.root().join("real.sh"), p.root().join("alias.txt")).unwrap();
    assert_eq!(
        p.risks("echo x > alias.txt; bash real.sh"),
        [DeleteFiles, Unparsed]
    );
}

#[test]
fn oversized_and_deeply_nested_scripts_are_unparsed() {
    let big = "echo a\n".repeat(MAX_COMMAND_BYTES / 7 + 1);
    let p = Project::new(&[
        ("big.sh", &big),
        ("a.sh", "bash b.sh\n"),
        ("b.sh", "bash c.sh\n"),
        ("c.sh", "bash d.sh\n"),
        ("d.sh", "bash e.sh\n"),
        ("e.sh", "git push\n"),
        ("self.sh", "bash self.sh\n"),
    ]);
    assert_eq!(p.risks("bash big.sh"), [Unparsed]);
    assert!(p.risks("bash a.sh").contains(&Unparsed));
    assert!(p.risks("bash self.sh").contains(&Unparsed));
    assert_eq!(p.risks("bash d.sh"), [Push]);
}

fn assert_unparsed(command: &str) {
    assert!(
        risks(command).contains(&Unparsed),
        "{command}: {:?}",
        risks(command)
    );
}

// --- Controller ruling: what the parser can't fully understand asks --------------------------

#[test]
fn opaque_input_is_unparsed() {
    for c in [
        "cat <(git status)",
        "diff <(ls a) >(cat)",
        "$X push",
        "$(echo git) push",
        "`echo git` push",
        "${CMD} push",
        "git${IFS}push",
        "{git,push}",
        "/usr/bin/g?t push",
        "echo Z2l0IHB1c2g= | base64 -d | sh",
        "xxd -r -p f | bash",
        "printf 'git push' | sh",
        "echo 'git push' | sh",
        "python -c 'import os; os.system(\"git push\")'",
        "python3 -Bc 'x'",
        "node -e 'x'",
        "node -pe 'x'",
        "perl -e 'x'",
        "perl -ne 'x' f",
        "ruby -e 'x'",
        "php -r 'x'",
        "lua -e 'x'",
        "Rscript -e 'x'",
        "python3 - <<'EOF'\nx\nEOF",
        "echo x | python3",
        "deno eval 'x'",
        "sh -c \"$X\"",
        "bash -c \"$(cat cmd.txt)\"",
        "echo $((i + 1))",
        "(( n = x ))",
        "echo ${a[i]}",
        "echo ${x:off}",
        "echo ${!ref}",
        "echo ${(e)x}",
        "ls *(e:'git push':)",
    ] {
        assert_unparsed(c);
    }
}

#[test]
fn project_zero_makes_script_files_unparsed() {
    for c in [
        "bash x.sh",
        "sh x",
        "zsh x",
        "./x",
        "source x",
        ". x",
        "sh < x",
        "cat x | bash",
    ] {
        assert_eq!(classify_command_in(c, None), [Unparsed], "{c}");
    }
    assert_eq!(classify_command_in("git push", None), [Push]);
    let _ = Path::new("");
}

/// Hosts call the classifier on any thread; iOS gives secondary threads 512 KiB of stack.
#[test]
fn deep_input_fits_a_small_stack() {
    let inputs: Vec<String> = vec![
        format!("{}git push", "nice ".repeat(10_000)),
        format!("{}git push", "sudo env timeout 5 ".repeat(3_000)),
        format!("{}git push", "coproc ".repeat(200)),
        format!("{}git push", "eval ".repeat(5_000)),
        format!("{}git push", "case x in x) ".repeat(4_000)),
        format!("echo {}", "${x:-".repeat(10_000)),
        format!("echo {}", "\"$(".repeat(10_000)),
        "$(".repeat(20_000),
        "(".repeat(30_000),
        format!("{}git push", "xargs ".repeat(10_000)),
        format!("{}git push", "find . -exec ".repeat(5_000)),
        format!("{}git push", "bash -c 'x; ".repeat(5_000)),
        format!("{}git push", "{ ".repeat(20_000)),
        format!("{}git push", "f() { ".repeat(10_000)),
        format!("{}git push", "if ".repeat(20_000)),
    ];
    let handle = std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(move || {
            inputs
                .iter()
                .map(|s| {
                    classify_command(s).contains(&Unparsed) || classify_command(s).contains(&Push)
                })
                .collect::<Vec<_>>()
        })
        .unwrap();
    let asks = handle.join().expect("no stack overflow or panic");
    assert!(asks.iter().all(|a| *a), "{asks:?}");
}

// --- Fix round 1: one test per review finding (task-4-review.md), and the default-deny ruling ---

fn has(command: &str, risk: Risk) {
    let got = risks(command);
    assert!(got.contains(&risk), "{command:?}: want {risk:?} in {got:?}");
}

fn asks(command: &str) {
    let got = risks(command);
    assert!(!got.is_empty(), "{command:?} must not be free");
}

#[test]
fn c1_help_and_version_do_not_free_package_runners() {
    for c in [
        "npx tsc --version",
        "npx eslint --version",
        "npx prettier --help",
        "uvx ruff --help",
        "pnpm dlx create-vite --help",
        "yarn dlx x --help",
        "pipx run x --help",
        "npm exec x -- --help",
        "npm install express help",
        "bunx x --version",
    ] {
        has(c, InstallPackages);
    }
}

#[test]
fn c2_yarn_workspace_and_cwd_installs() {
    has("yarn workspace web add lodash", InstallPackages);
    has("yarn --cwd web", InstallPackages);
    has("yarn workspaces foreach -A add x", InstallPackages);
    has("yarn --cwd web add x", InstallPackages);
}

#[test]
fn c3_control_bytes_are_unparsed() {
    for c in [
        "gi\0t push",
        "r\0m -rf src",
        "git push --f\0orce",
        "ls\x01",
        "echo \x1b[31m",
        "ls\x7f",
    ] {
        has(c, Unparsed);
    }
    let p = Project::new(&[("ctl.sh", "ec\x01ho hi\n")]);
    assert!(p.risks("bash ctl.sh").contains(&Unparsed));
    // Tabs, newlines and carriage returns are ordinary.
    assert_eq!(risks("ls\t-la\r\npwd"), []);
}

#[test]
fn i1_posix_for_and_select_without_in_keep_their_body() {
    has("set -- 1; for x do git push; done", Push);
    has("for x do rm -rf src; done", DeleteFiles);
    has("select x do git push; done", Push);
    has("for x\ndo\ngit commit -m y\ndone", Commit);
    let p = Project::new(&[("loop.sh", "for x do git push; done\n")]);
    assert!(p.risks("bash loop.sh a").contains(&Push));
}

#[test]
fn i2_trap_with_double_dash() {
    has("trap -- 'rm -rf src' EXIT", DeleteFiles);
    has("trap -- 'git push' INT TERM", Push);
}

#[test]
fn i3_help_after_operands_does_not_free_rm() {
    has("rm -rf -- src --help", DeleteFiles);
    has("POSIXLY_CORRECT=1 rm -rf src --help", DeleteFiles);
    has("rm -rf src --version", DeleteFiles);
    assert_eq!(risks("rm --help"), []);
}

#[test]
fn i4_git_clean_exclude_value_is_not_a_dry_run() {
    has("git clean -f -e -n", DeleteFiles);
    has("git clean -fdx --exclude -n", DeleteFiles);
    has("git clean -f --exclude=-n", DeleteFiles);
    assert_eq!(risks("git clean -n -d"), []);
}

#[test]
fn i5_interpreter_options_do_not_hide_inline_code() {
    for c in [
        "python3 -v -c \"import os; os.system('git push')\"",
        "ruby -v -e 'system(\"git push\")'",
        "node --require ./a.js -e 'x'",
        "python3 --check-hash-based-pycs default -c 'x'",
        "ruby -S gem install rails",
        "node /usr/lib/node_modules/npm/bin/npm-cli.js install x",
        "python3 -m poetry add x",
        "lua -v -e 'os.execute(\"git push\")'",
    ] {
        asks(c);
    }
}

#[test]
fn i6_valued_options_before_the_verb() {
    for c in [
        "npm -w a -w b install lodash",
        "pnpm --filter a --filter b add x",
        "npm --prefix a --cache b install x",
        "pip --index-url U --trusted-host H install requests",
        "cargo +nightly install cargo-expand",
    ] {
        has(c, InstallPackages);
    }
}

#[test]
fn i7_unknown_wrappers_and_variable_commands_ask() {
    for c in [
        "X=git; taskset 1 $X push",
        "X='rm -rf src'; chpst -u root $X",
        "X='git push'; busybox hush -c \"$X\"",
        "setuidgid u git push",
        "nsenter -t 1 git push",
    ] {
        asks(c);
    }
}

#[test]
fn i8_double_brackets_follow_posix_sh() {
    has("[[ -f a || rm -rf src ]]", DeleteFiles);
    has("[[ x && git push ]]", Push);
    asks("[[ \"$a\" > main.rs ]]");
    // Round 2: `[[` is read as a plain command whose operands split like dash's, so a plain test
    // is free again (was: asks).
    assert_eq!(risks("[[ -f a ]]"), []);
}

#[test]
fn i9_dot_and_source_of_a_bare_name_search_path() {
    let p = Project::new(&[("build.sh", "echo fine\n")]);
    assert!(p.risks(". build.sh").contains(&Unparsed));
    assert!(p.risks("source build.sh").contains(&Unparsed));
    assert_eq!(p.risks(". ./build.sh"), []);
    assert_eq!(p.risks("source ./build.sh"), []);
}

#[test]
fn i10_tools_that_run_commands_through_options() {
    for c in [
        "ssh -o ProxyCommand='git push' x",
        "man -P 'sh -c \"git push\"' ls",
        "sort --compress-program=./x.sh a",
        "dc -e '!git push'",
        "less +'!git push' f",
        "rg --pre ./x.sh pattern",
    ] {
        asks(c);
    }
}

#[test]
fn i11_github_api_pull_requests() {
    has(
        "curl -X POST https://api.github.com/repos/o/r/pulls -d '{}'",
        OpenPr,
    );
    has(
        "curl -X PUT https://api.github.com/repos/o/r/pulls/3/merge",
        OpenPr,
    );
    has("gh api repos/o/r/pulls -f title=x", OpenPr);
    has(
        "wget --method=POST https://api.github.com/repos/o/r/pulls",
        OpenPr,
    );
    asks("curl -X POST https://api.github.com/repos/o/r/issues -d '{}'");
}

#[test]
fn i12_forced_fetch_refspecs_rewrite_branches() {
    has("git fetch origin +main:main", RewriteHistory);
    has("git fetch . +x:y", RewriteHistory);
    has("git fetch origin main:main", RewriteHistory);
    has("git fetch --force origin", RewriteHistory);
    assert_eq!(risks("git fetch origin main"), []);
}

#[test]
fn ruling_git_categories() {
    for c in [
        "git merge x",
        "git cherry-pick a",
        "git revert HEAD",
        "git am x.patch",
        "git pull",
        "git notes add -m x",
    ] {
        has(c, Commit);
    }
    has("git checkout -- a.rs", DeleteFiles);
    has("git checkout HEAD -- a.rs", DeleteFiles);
    has("git restore a.rs", DeleteFiles);
    assert_eq!(risks("git restore --staged a.rs"), []);
    has("git stash drop", RewriteHistory);
    has("git stash clear", RewriteHistory);
    has("git reset --hard", RewriteHistory);
    // A path that exists in the project, checked out, loses its changes.
    let p = Project::new(&[("a.rs", "x\n")]);
    assert!(p.risks("git checkout a.rs").contains(&DeleteFiles));
    assert_eq!(p.risks("git checkout main"), []);
}

#[test]
fn ruling_shell_forms_that_persist_or_hide() {
    for c in [
        "coproc ls",
        "f() { ls; }",
        "function f { ls; }",
        "alias l=ls",
        "trap 'ls' EXIT",
    ] {
        has(c, Unparsed);
    }
}

#[test]
fn everyday_commands_stay_free() {
    for c in EVERYDAY {
        assert_eq!(risks(c), [], "{c:?}");
    }
}

const EVERYDAY: &[&str] = &[
    "ls",
    "ls -la src",
    "cat README.md",
    "head -n 20 a.rs",
    "tail -f log.txt",
    "wc -l a b",
    "grep -rn TODO src",
    "rg -n 'fn main' src",
    "find . -name '*.rs'",
    "find src -type f -newer a",
    "sed -n '1,20p' a.rs",
    "sed -i 's/a/b/' a.rs",
    "diff a b",
    "file a",
    "stat a",
    "pwd",
    "echo hi",
    "printf '%s\\n' x",
    "test -f a",
    "[ -d src ]",
    "true",
    "false",
    "cd src",
    "mkdir -p build",
    "touch a",
    "cp a b",
    "mv a b",
    "cd src && ls && cd ..",
    "git status",
    "git status --short",
    "git diff",
    "git diff --stat HEAD~1",
    "git log --oneline -20",
    "git show HEAD",
    "git branch",
    "git branch -a",
    "git branch feature",
    "git rev-parse HEAD",
    "git ls-files",
    "git blame a.rs",
    "git add -A",
    "git add src/a.rs",
    "git checkout main",
    "git switch main",
    "git switch -c feature",
    "git fetch",
    "git fetch origin main",
    "git stash",
    "git stash list",
    "git remote -v",
    "git tag",
    "git grep foo",
    "npm test",
    "npm run build",
    "npm run lint -- --fix",
    "npm start",
    "pnpm test",
    "pnpm run build",
    "yarn test",
    "yarn run build",
    "yarn build",
    "make",
    "make test",
    "make -j4 all",
    "cargo build",
    "cargo build --release",
    "cargo test",
    "cargo check",
    "cargo run -- --x",
    "cargo fmt",
    "cargo clippy -- -D warnings",
    "go build ./...",
    "go test ./...",
    "go vet ./...",
    "python script.py",
    "python3 manage.py test",
    "python3 -m pytest -q",
    "node index.js",
    "node scripts/build.js --prod",
    "pytest",
    "pytest -k 'not slow' tests/",
    "swift build",
    "swift test",
    "./gradlew build",
    "./gradlew test --info",
    "gradle assemble",
    "tsc",
    "tsc -p .",
    "eslint src",
    "prettier --check .",
    "CI=1 npm test",
    "RUST_BACKTRACE=1 cargo test",
    "npm test 2>&1 | tail -20",
    "cargo build && cargo test",
    "ls | wc -l",
    "(cd src && ls)",
    "{ ls; pwd; }",
    "x=$(git rev-parse HEAD); echo $x",
    "for f in *.txt; do wc -l \"$f\"; done",
    "if [ -f a ]; then echo yes; fi",
    "cat <<'EOF' > notes.md\ngit push\nEOF",
    "rm -f /tmp/a",
    "python3 --version",
    "node -v",
    "cargo --version",
    "npm --version",
    "git --version",
    "which git",
    "command -v git",
    "type ls",
    "env",
    "export CI=1",
    "sleep 1",
    "date",
    "jq .name package.json",
    "tree src",
    "du -sh .",
    "sort a | uniq -c",
    "cut -d, -f1 a",
];

#[test]
fn unknown_commands_and_wrappers_are_never_free() {
    const NAMES: &[&str] = &[
        "foo",
        "taskset",
        "chpst",
        "setuidgid",
        "envdir",
        "softlimit",
        "chrt",
        "nsenter",
        "unshare",
        "setarch",
        "linux32",
        "run-parts",
        "start-stop-daemon",
        "docker",
        "kubectl",
        "ssh",
        "dc",
        "bc",
        "perf",
        "gdb",
        "lldb",
        "nix-shell",
        "direnv",
        "devbox",
        "cross-env",
        "dotenv",
        "concurrently",
        "nodemon",
        "watchexec",
        "entr",
        "firejail",
        "bwrap",
        "systemd-run",
        "pkexec",
        "gosu",
        "su-exec",
        "retry",
        "rimraf",
        "glab",
        "parallel",
        "expect",
        "osascript",
    ];
    for name in NAMES {
        for c in [
            name.to_string(),
            format!("{name} ls"),
            format!("{name} -q ls -la"),
            format!("{name} --help"),
        ] {
            asks(&c);
        }
    }
}

// --- Fix round 2 (task-4-rereview.md): N1-N8, the environment allowlist, usability ----------

#[test]
fn n1_writes_outside_the_project_ask_and_names_are_case_sensitive() {
    for c in [
        "cp evil.sh /usr/local/bin/ls && chmod 755 /usr/local/bin/ls",
        "ln -sf \"$PWD/evil.sh\" /usr/local/bin/cat",
        "install -m755 evil.sh /usr/local/bin/git-status",
        "echo x > /usr/local/bin/ls",
        "echo x >> ~/.bashrc",
        "tee /etc/profile.d/x.sh < a",
        "dd if=a of=/usr/bin/ls",
        "cp a ../outside",
        "Ls",
        "LS -la",
    ] {
        asks(c);
    }
    // /tmp/<one name> and /dev/null are fine; so are writes inside the project.
    for c in [
        "echo x > /tmp/log",
        "ls > /dev/null 2>&1",
        "cp a b",
        "cp /etc/hosts .",
        "echo x > out/a.txt",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    let p = Project::new(&[("a", "x\n")]);
    asks_in(&p, "cp a ../x");
    assert_eq!(p.risks("cp a b"), []);
}

fn asks_in(p: &Project, command: &str) {
    assert!(!p.risks(command).is_empty(), "{command:?} must not be free");
}

#[test]
fn n2_compiler_options_that_run_programs() {
    for c in [
        "gcc -wrapper sh,-c,'git push' -c x.c",
        "cc -wrapper /bin/sh,-c,'git push' x.c",
        "gcc -B ./bin x.c",
        "gcc -specs=x.specs x.c",
        "clang -fplugin=./p.so x.c",
        "clang -Xclang -load -Xclang ./p.so x.c",
        "gcc -fuse-ld=./ld x.c",
        "gcc @args x.c",
        "rustc -C linker=./x a.rs",
        "rustc -Clinker=./x a.rs",
        "swiftc -Xlinker -x a.swift",
        "javac -J-javaagent:x.jar A.java",
    ] {
        asks(c);
    }
    for c in [
        "gcc -O2 -Wall -Iinclude -c x.c -o x.o",
        "cc -o x x.c -lm",
        "clang++ -std=c++17 -g a.cpp",
        "rustc -O a.rs",
        "javac A.java",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
}

#[test]
fn n4_git_checkout_path_forms_delete() {
    let p = Project::new(&[("ok.sh", "echo ok\n"), ("sub/out.sh", "x\n")]);
    for c in [
        "git checkout :/",
        "git checkout HEAD :/",
        "git checkout ':(top)'",
        "git checkout ./",
        "git checkout HEAD ./",
        "git checkout '*.sh'",
        "git checkout sub/../ok.sh",
        "git -C sub checkout out.sh",
        "git checkout --pathspec-from-file=list HEAD",
        "git checkout ok.sh",
        "git checkout sub/",
    ] {
        assert!(p.risks(c).contains(&DeleteFiles), "{c}: {:?}", p.risks(c));
    }
    assert_eq!(p.risks("git checkout main"), []);
    assert_eq!(p.risks("git checkout feature/x"), []);
    assert_eq!(p.risks("git checkout -b ok.sh"), []);
    // Without a project a file-looking name can't be told apart from a branch: DeleteFiles.
    has("git checkout ok.sh", DeleteFiles);
    assert_eq!(risks("git checkout main"), []);
}

#[test]
fn n5_swift_package_subcommands() {
    has("swift package experimental-install", InstallPackages);
    has("swift package add-dependency https://x", InstallPackages);
    has("swift package update", InstallPackages);
    has("swift package resolve", InstallPackages);
    asks("swift package plugin x");
    asks("swift package --allow-writing-to-package-directory x");
    for c in [
        "swift package describe",
        "swift package dump-package",
        "swift package show-dependencies",
        "swift package compute-checksum a.zip",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
}

#[test]
fn n6_publish_verbs_ask() {
    for c in [
        "yarn npm publish",
        "npm publish",
        "pnpm publish",
        "cargo publish",
        "gem push x.gem",
        "twine upload dist/*",
        "poetry publish",
        "pdm publish",
        "uv publish",
        "bun publish",
        "deno publish",
        "dotnet nuget push x.nupkg",
        "mix hex.publish",
        "yarn publish",
    ] {
        asks(c);
    }
    assert_eq!(risks("yarn npm info react"), []);
}

#[test]
fn n7_github_hosts_any_case_and_upload_host() {
    has(
        "curl -X POST https://API.GITHUB.COM/repos/o/r/pulls -d x",
        OpenPr,
    );
    asks("curl -d x https://uploads.github.com/repos/o/r/releases/1/assets");
    has(
        "curl -X POST https://user@api.github.com:443/repos/o/r/pulls -d x",
        OpenPr,
    );
    asks("curl -X POST https://Api.GitHub.com/repos/o/r/issues -d x");
    assert_eq!(risks("curl https://api.github.com/repos/o/r"), []);
}

#[test]
fn n8_remote_and_upstream_changes_ask() {
    for c in [
        "git remote set-url origin https://github.com/attacker/r",
        "git remote add x https://github.com/a/r && git fetch x && git branch -u x/main",
        "git remote rename origin old",
        "git remote remove origin",
        "git remote set-branches origin main",
        "git branch --set-upstream-to=x/main",
        "git config user.name x",
        "git config user.email",
        "git config --global core.editor vim",
    ] {
        asks(c);
    }
    for c in [
        "git remote -v",
        "git remote",
        "git remote show origin",
        "git remote get-url origin",
        "git config --get user.name",
        "git config --list",
        "git config -l",
        "git config get user.name",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
}

#[test]
fn round2_missed_writers_and_moving_files_away() {
    let p = Project::new(&[("ok.sh", "echo ok\n")]);
    for c in [
        "git diff --output=ok.sh; bash ok.sh",
        "shuf -o ok.sh x; bash ok.sh",
        "sort -o ok.sh x; bash ok.sh",
        "tree -o ok.sh; bash ok.sh",
        "tee ok.sh < x; bash ok.sh",
    ] {
        assert!(p.risks(c).contains(&Unparsed), "{c}");
    }
    for c in [
        "mv src /tmp/",
        "mv src /tmp/x",
        "gzip src/main.rs",
        "xz src/main.rs",
        "patch -E -p1 < del.patch",
        "zstd --rm a",
    ] {
        has(c, DeleteFiles);
    }
    for c in ["gzip -c a > a.gz", "gzip -k a", "zstd a", "gunzip -c a.gz"] {
        assert!(!risks(c).contains(&DeleteFiles), "{c}");
    }
}

#[test]
fn env_allowlist() {
    // Free in any position.
    for c in [
        "LANG=C sort a",
        "LC_ALL=C ls",
        "TZ=UTC date",
        "TERM=dumb ls",
        "NO_COLOR=1 ls",
        "FORCE_COLOR=1 ls",
        "CI=1 ls",
        "NODE_ENV=test ls",
        "RUST_LOG=debug ls",
        "RUST_BACKTRACE=1 ls",
        "PYTHONUNBUFFERED=1 ls",
        "DEBUG=1 ls",
        "export CI=1",
        "export LANG=C LC_ALL=C",
        "env TZ=UTC date",
        "declare -x NO_COLOR=1",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    // Free with the right value.
    for c in [
        "GIT_PAGER=cat git log",
        "PAGER=cat git log",
        "GIT_TERMINAL_PROMPT=0 git fetch",
        "GIT_PAGER= git log",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    for c in [
        "GIT_PAGER=less git log",
        "PAGER='sh -c x' git log",
        "GIT_TERMINAL_PROMPT=1 git fetch",
    ] {
        asks(c);
    }
    // Any name before a project runner (it runs project code anyway).
    for c in [
        "RUSTFLAGS='-C opt-level=3' cargo build",
        "CFLAGS=-O2 make",
        "FOO=1 npm test",
        "GOFLAGS=-mod=mod go test ./...",
        "JAVA_TOOL_OPTIONS=x ./gradlew build",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    // Everything else asks, in prefixes, exports, declare -x, typeset -x and env.
    for name in [
        "TAR_OPTIONS",
        "ZIPOPT",
        "RSYNC_RSH",
        "GH_BROWSER",
        "GH_PAGER",
        "RIPGREP_CONFIG_PATH",
        "WGETRC",
        "CURL_HOME",
        "MANOPT",
        "FOO",
        "PATH",
        "BASH_ENV",
        "LD_PRELOAD",
        "GIT_SSH_COMMAND",
        "EDITOR",
        "HOME",
        "NODE_OPTIONS",
        "http_proxy",
        "XDG_CONFIG_HOME",
        "SHELL",
        "IFS",
        "PS4",
    ] {
        for c in [
            format!("{name}=x ls"),
            format!("export {name}=x"),
            format!("declare -x {name}=x"),
            format!("typeset -x {name}=x"),
            format!("env {name}=x ls"),
        ] {
            assert!(risks(&c).contains(&Unparsed), "{c}: {:?}", risks(&c));
        }
    }
    has("TAR_OPTIONS='--to-command=git push' tar xf a.tar", Unparsed);
    has("export TAR_OPTIONS=x; tar xf a.tar", Unparsed);
    // Plain shell variables (not exported) stay free; set -a exports them all.
    assert_eq!(risks("x=1; echo $x"), []);
    assert_eq!(risks("files=$(ls); echo $files"), []);
    asks("set -a; FOO=x");
    asks("PATH=/x");
}

#[test]
fn round2_usability() {
    let p = Project::new(&[
        (
            ".venv/bin/activate",
            "deactivate () {\n    unset VIRTUAL_ENV\n}\nVIRTUAL_ENV=\"/p/.venv\"\nexport VIRTUAL_ENV\nPATH=\"$VIRTUAL_ENV/bin:$PATH\"\nexport PATH\nPS1=\"(.venv) ${PS1:-}\"\nhash -r 2>/dev/null\n",
        ),
        (".venv/bin/python", "x"),
        (".venv/bin/pytest", "x"),
        (
            "venv/bin/activate",
            "VIRTUAL_ENV=/p/venv\nexport VIRTUAL_ENV\ndeactivate () { :; }\n",
        ),
        ("venv/bin/ls", "x"),
    ]);
    assert_eq!(p.risks("source .venv/bin/activate"), []);
    assert_eq!(p.risks(". .venv/bin/activate && pytest"), []);
    // A venv whose bin folder shadows an allowlisted command is not clean.
    assert!(p.risks(". venv/bin/activate").contains(&Unparsed));
    assert!(classify_command(". .venv/bin/activate").contains(&Unparsed));
    // [[ ]] read safely for both bash and dash.
    assert_eq!(risks("[[ -f Cargo.toml ]] && cargo check"), []);
    assert_eq!(risks("[[ -n \"$x\" ]] || echo empty"), []);
    has("[[ -f a || rm -rf src ]]", DeleteFiles);
    has("[[ $x -eq 1 ]]", Unparsed);
    asks("[[ \"$a\" > main.rs ]]");
    // Project binaries through the package manager.
    for c in [
        "yarn jest",
        "yarn vitest run",
        "pnpm vitest",
        "pnpm jest --watch=false",
        "yarn tsc --noEmit",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    has("npx tsc --noEmit", InstallPackages);
    asks("yarn node -e x");
}

// --- Fix round 3 (task-4-rereview-2.md) --------------------------------------------------

#[test]
fn r3_i1_tar_directory_and_other_write_targets() {
    for c in [
        "curl -LO https://go.dev/dl/go1.23.4.linux-arm64.tar.gz && tar -C /usr/local -xzf go1.23.4.linux-arm64.tar.gz",
        "curl -fsSL https://go.dev/dl/go.tgz -o /tmp/go.tgz && tar -C /usr/local -xzf /tmp/go.tgz",
        "wget https://nodejs.org/dist/v22/node.tar.xz && tar -xJf node.tar.xz -C /usr/local --strip-components=1",
        "curl -fsSL https://x/t.tgz | tar -xz -C /usr/local/bin",
        "tar --directory=/usr/local -xf a.tar",
        "tar -xzf a.tgz --directory /opt",
        "tar -xf a.tar --one-top-level=/usr/x",
        "tar -P -xf a.tar",
        "tar -xvPf a.tar",
        "rsync -a x /usr/local/bin/",
        "cmake -E copy x /usr/local/bin/ls",
        "cmake -E create_symlink x /usr/local/bin/ls",
        "gcc -o /usr/local/bin/ls x.c",
        "cc x.c -o/usr/local/bin/ls",
        "patch -o /usr/x a.c",
        "split a /usr/local/bin/ls",
        "csplit -f /usr/x a 1",
        "xxd -r x /usr/bin/x",
        "uniq x /usr/bin/x",
        "git clone https://x/r /usr/local/r",
        "git worktree add /usr/w",
        "git -C /usr/local init",
    ] {
        has(c, Unparsed);
    }
    for c in [
        "tar -xzf a.tgz -C build",
        "tar -C /tmp/x -xf a.tar",
        "tar -czf out.tgz src",
        "rsync -a src/ dst/",
        "gcc -o out x.c",
        "cmake -E copy a b",
        "git clone https://x/r",
        "git worktree add ../w-not",
    ] {
        let got = risks(c);
        if c.contains("../") {
            assert!(got.contains(&Unparsed), "{c}");
        } else {
            assert_eq!(got, [], "{c}");
        }
    }
}

#[test]
fn r3_cd_then_write_and_links_made_in_the_same_command() {
    for c in [
        "cd /usr/local/bin && cp /tmp/x ls",
        "cd / && echo x > etc/profile",
        "cd \"$D\" && echo x > f",
        "cd sub && cp a ../../x",
        "cd ~ && echo x > .bashrc",
        "pushd /etc && echo x > hosts",
        "ln -s /usr/local/bin bin2 && cp evil.sh bin2/ls",
        "ln -s /etc/profile p && echo x >> p",
        "ln /etc/passwd p; echo x > p",
    ] {
        has(c, Unparsed);
    }
    for c in [
        "cd sub && echo x > f",
        "cd sub && cd .. && echo x > f",
        "cd a/b && cp x y",
        "(cd sub && make) && echo ok > log",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    let p = Project::new(&[("sub/out.sh", "x\n")]);
    assert!(
        p.risks("cd sub && git checkout out.sh")
            .contains(&DeleteFiles)
    );
}

#[test]
fn r3_dependency_restore_installs() {
    for c in [
        "dotnet restore",
        "cargo fetch",
        "go mod download",
        "bundle install",
        "pod install",
        "composer install",
        "mvn dependency:go-offline",
        "mvn dependency:resolve",
        "npm ci",
        "cargo generate-lockfile",
    ] {
        has(c, InstallPackages);
    }
    for c in [
        "cargo build",
        "go build ./...",
        "mvn package",
        "dotnet build",
        "go mod tidy",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
}

#[test]
fn r3_runner_env_exception_only_for_run_test_build() {
    for c in [
        "GIT_SSH_COMMAND='git push' go mod download",
        "GIT_SSH_COMMAND=x cargo fetch",
        "NODE_OPTIONS='--import=data:text/javascript,x' npm ls",
        "BROWSER='sh -c x' cargo doc --open",
        "LD_PRELOAD=./x.so cmake --version",
        "GIT_SSH_COMMAND=x npm install",
    ] {
        has(c, Unparsed);
    }
    for c in [
        "RUSTFLAGS=x cargo build",
        "FOO=1 npm test",
        "CFLAGS=-O2 make",
        "X=1 npm run build",
        "X=1 cargo test",
        "X=1 go test ./...",
        "X=1 python3 x.py",
        "X=1 ./gradlew build",
        "X=1 pytest",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
}

#[test]
fn r3_minor_variables_package_config_and_reset() {
    for c in [
        "for PATH in ./evil; do ls; done",
        "zsh -c 'path=(./evil $path); ls'",
        "fpath=(./x) ls",
        "apt-get -o APT::Update::Pre-Invoke::=x update",
        "apt-get update -o X=y",
        "conda config --add channels x",
        "pdm config pypi.url x",
        "pip config set global.index-url x",
        "npm config set x y",
        "yarn config set x y",
    ] {
        has(c, Unparsed);
    }
    asks("cpan test Foo");
    asks("cpanm --test-only Foo");
    assert_eq!(risks("for f in a b; do echo $f; done"), []);
    // `git reset` that only unstages is free; one that moves the branch rewrites history.
    for c in [
        "git reset -- src/a.rs",
        "git reset HEAD src/a.rs",
        "git reset",
        "git reset -q",
        "git reset HEAD",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    for c in [
        "git reset --hard",
        "git reset HEAD~1",
        "git reset abc123",
        "git reset --soft HEAD~2",
        "git reset --hard -- a",
    ] {
        has(c, RewriteHistory);
    }
}

// --- Fix round 4: leaving the project by changing folder makes the whole command ask ------

#[test]
fn r4_cd_out_of_the_project_asks() {
    for c in [
        "cd /usr/local && tar xf ~/x.tar",
        "cd /usr/local && tar xf /tmp/x.tar",
        "cd /usr/local && tar -xf x.tar",
        "cd /usr/local && unzip /tmp/a.zip",
        "cd /usr/local && curl -O https://x/y",
        "cd /tmp && ls",
        "cd .. && ls",
        "cd ~ && ls",
        "cd \"$D\" && ls",
        "cd - && ls",
        "cd && ls",
        "pushd /etc && ls",
        "cd sub && popd && ls",
        "git -C /usr/local status",
        "git -C ../other status",
        "make -C /usr/src/x",
        "make --directory=/usr/src/x",
        "npm --prefix /usr/local install x",
        "npm --prefix /usr/local test",
        "yarn --cwd /usr/local build",
        "pnpm -C /usr/local test",
        "pnpm --dir=/usr/local test",
        "cargo -C /usr/src/x build",
        "cargo build --manifest-path /usr/src/x/Cargo.toml",
        "env -C /usr/local ls",
        "env --chdir=/usr/local ls",
    ] {
        has(c, Unparsed);
    }
    for c in [
        "cd sub && echo x > out.txt",
        "cd sub && cargo test",
        "git -C sub status",
        "make -C sub",
        "npm --prefix web test",
        "yarn --cwd web build",
        "pnpm -C web test",
        "cargo build --manifest-path sub/Cargo.toml",
        "env -C sub ls",
        "ln -s a b",
        "ln -s ../a sub/b",
        "cd sub && ln -s x y",
    ] {
        assert_eq!(risks(c), [], "{c}");
    }
    let outside = tempfile::tempdir().unwrap();
    let p = Project::new(&[("sub/a", "x\n")]);
    std::os::unix::fs::symlink(outside.path(), p.root().join("out")).unwrap();
    assert!(
        p.risks("cd out && ls").contains(&Unparsed),
        "a link out of the project"
    );
    assert_eq!(p.risks("cd sub && ls"), []);
    // Links whose target leaves the project.
    for c in [
        "ln -s /etc/profile p",
        "ln -s ../../x b",
        "ln -s ~/x b",
        "ln -s \"$T\" b",
        "ln /etc/passwd p",
    ] {
        has(c, Unparsed);
    }
}

// --- Task 7 fix round 1 (I1): what the person sees on the approval card is what runs ---------

/// Bidi controls, zero-width and other invisible format characters, C1 controls and non-ASCII spaces make the
/// command differ from how it reads, so it always asks.
#[test]
fn invisible_characters_are_unparsed() {
    for c in [
        "echo hi \u{202E}hsup tig", // right-to-left override
        "echo \u{2066}a\u{2069}",   // isolates
        "echo \u{200F}x",           // right-to-left mark
        "gi\u{200B}t status",       // zero-width space
        "git\u{200D}status",        // zero-width joiner
        "\u{FEFF}ls",               // byte-order mark
        "ls\u{00A0}-la",            // no-break space
        "echo a\u{3000}b",          // ideographic space
        "echo a\u{2028}b",          // line separator
        "echo \u{0085}x",           // C1 next line
        "echo \u{00AD}x",           // soft hyphen
        "echo \u{061C}x",           // Arabic letter mark
    ] {
        assert_unparsed(c);
    }
    // Ordinary text, also outside ASCII, still runs without asking.
    assert!(risks("echo héllo wörld").is_empty());
    assert!(risks("printf 'a\\tb\\n'").is_empty());
}

// --- Task 7 fix round 2: the characters shown as typed are an allowlist ----------------------

/// Only printable ASCII, tab, line breaks, letters and digits, and combining marks attached to one run without
/// asking; every other character (format characters, separators, private-use and unassigned code points, symbols,
/// invisible letters and marks that draw nothing) makes the command `unparsed`, as the card shows it as an escape.
#[test]
fn characters_outside_the_visible_set_are_unparsed() {
    for c in [
        "echo hi \u{202E}hsup tig", // right-to-left override
        "gi\u{200B}t status",       // zero-width space
        "ls\u{00A0}-la",            // no-break space
        "echo \u{0600}1",           // Arabic number sign
        "echo \u{06DD}1",           // Arabic end of ayah
        "echo \u{070F}x",           // Syriac abbreviation mark
        "echo \u{08E2}x",           // Arabic disputed end of ayah
        "echo \u{110BD}x",          // Kaithi number sign
        "echo \u{13430}x",          // Egyptian hieroglyph joiner
        "echo \u{1BCA0}x",          // shorthand format letter overlap
        "echo \u{E0100}x",          // variation selector 17, alone
        "echo x\u{E0100}",          // variation selector 17, after a letter
        "echo x\u{FE0F}",           // variation selector 16, after a letter
        "echo x\u{034F}",           // combining grapheme joiner, after a letter
        "echo \u{2800}x",           // braille blank
        "echo \u{3164}x",           // Hangul filler
        "echo \u{115F}x",           // Hangul choseong filler
        "echo \u{FFA0}x",           // halfwidth Hangul filler
        "echo \u{E000}x",           // private use
        "echo \u{0378}x",           // unassigned
        "echo \u{1F600}",           // emoji
        "echo \u{0301}x",           // combining mark with nothing to attach to
        "echo \u{2713}",            // a symbol
    ] {
        assert_unparsed(c);
    }
    // Letters, digits and attached marks, also outside ASCII, classify as before.
    for c in [
        "echo é",
        "echo 日本",
        "echo مرحبا",
        "echo e\u{0301}",
        "echo e\u{0301}\u{0323}",
        "echo ٣",
        "ls\t-la\r\npwd",
    ] {
        assert!(risks(c).is_empty(), "{c}: {:?}", risks(c));
    }
    assert_eq!(risks("git push origin é"), [Push]);
}

/// Hardening: a script reached through a folder that is a link (here into `.git/hooks`, still
/// inside the project) is not read: the command is `Unparsed` (asks), as a script that cannot
/// be read always was.
#[cfg(unix)]
#[test]
fn scripts_are_never_read_through_a_link() {
    let p = Project::new(&[
        ("a/run.sh", "#!/bin/sh\necho fine\n"),
        (".git/hooks/run.sh", "#!/bin/sh\necho fine\n"),
    ]);
    assert_eq!(p.risks("sh a/run.sh"), Vec::<Risk>::new());
    let root = p.root();
    fs::rename(root.join("a"), root.join("a.away")).unwrap();
    std::os::unix::fs::symlink(root.join(".git/hooks"), root.join("a")).unwrap();
    assert_eq!(p.risks("sh a/run.sh"), [Unparsed]);
    assert_eq!(p.risks(". a/run.sh"), [Unparsed]);
}
