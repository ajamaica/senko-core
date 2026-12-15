//! Which shell commands wait for the user (`SE_CLASSIFY_COMMAND`). One function for both
//! platforms: Senko's project shell asks before anything this returns a risk for.
//!
//! The text is parsed quote-aware into every command it runs (`parse.rs`): commands in `;`,
//! `&&`, `||`, `|` and `&` lists, in `$( … )`, backticks, subshells, groups, `case` arms and
//! function bodies, and in unquoted heredocs. Leading assignments and wrappers (`sudo`, `env`,
//! `xargs`, `timeout`, …) are looked through. Strings run by a shell (`sh -c`, `eval`, `trap`,
//! heredocs and here-strings fed to a shell, `git rebase -x`, `watch`) are classified too, at
//! most `MAX_DEPTH` levels deep, and so are script files run or sourced from the project, read
//! from disk (`classify_command_in`). Anything this can't follow is `Unparsed`, which asks.
//! The per-command rules are in `rules.rs`.

mod git;
mod parse;
mod rules;
mod tools;

use crate::paths;
use parse::{Kind, Parsed, Pipe, RedirKind, Word};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Why a command waits for the user. JSON: the camelCase name. Sorted in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Risk {
    Commit,
    Push,
    OpenPr,
    DeleteFiles,
    RewriteHistory,
    InstallPackages,
    /// The classifier could not tell what runs.
    Unparsed,
}

/// Longer commands, and longer script files, are `Unparsed`.
pub const MAX_COMMAND_BYTES: usize = 64 << 10;
/// Strings and files run by a command (`sh -c`, `eval`, a heredoc, a script file) are followed
/// this many levels deep; deeper is `Unparsed`.
const MAX_DEPTH: u32 = 4;
/// Script files read for one classification, and their bytes in all.
const MAX_FILES: usize = 32;
const MAX_FILE_BYTES_TOTAL: usize = 1 << 20;
/// Commands looked at for one classification; past it the answer is `Unparsed`.
const MAX_WORK: u32 = 50_000;
/// Commands nested in one another through wrappers (`sudo nice timeout …`), in all levels.
const MAX_RUN_NEST: u32 = 32;
/// Words of one command looked at; the rest makes it `Unparsed`.
const MAX_WORDS: usize = 2048;

/// The risks of `command`, sorted and deduplicated; empty means it runs without asking. Script
/// files it runs are `Unparsed` (there is no project to read them from).
pub fn classify_command(command: &str) -> Vec<Risk> {
    classify_command_in(command, None)
}

/// As `classify_command`, for a shell that starts in `root`: script files the command runs or
/// sources by a relative path inside `root` are read and classified by their contents (at most
/// `MAX_COMMAND_BYTES` each; links out of `root` count as unreadable). A file the same command
/// could change or move before it runs (a write to it, `cp`/`mv`/`git checkout`, a `cd`) makes
/// the answer `Unparsed`.
pub fn classify_command_in(command: &str, root: Option<&Path>) -> Vec<Risk> {
    let root = root.and_then(|r| r.canonicalize().ok());
    let mut c = Classifier {
        root,
        risks: BTreeSet::new(),
        loose: false,
        work: 0,
        exhausted: false,
        nest: 0,
        other_git_dir: false,
        dir: Some(String::new()),
        links: Vec::new(),
        files: Vec::new(),
        file_bytes: 0,
        writes: Vec::new(),
        cwd: false,
    };
    c.text(command, 0);
    c.finish()
}

/// What a command's stdin is, for shells and interpreters that read their program from it.
#[derive(Clone, Copy)]
enum Stdin<'a> {
    None,
    /// The output of this command, or of a group (`None`).
    Pipe(Option<usize>),
    File(&'a Word),
    Heredoc(usize),
    Here(&'a Word),
}

#[derive(Clone, Copy)]
struct Ctx<'a> {
    p: &'a Parsed,
    stdin: Stdin<'a>,
    depth: u32,
    /// Run by `xargs` or `find -exec`: more arguments come that aren't in the text.
    extra: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    /// `./x`: the kernel runs it, so its `#!` line counts.
    Exec,
    /// `sh x`, `source x`, `sh < x`: read as shell whatever its first line says.
    Shell,
}

/// Something the command may write, for the check that no script read is changed first.
enum Write {
    Path(String),
    Unknown,
    /// Project code (a test runner, `python x.py`): it may write anything, but it can also run
    /// anything, so it doesn't make a recognised virtualenv `activate` read unsafe.
    Runner,
}

struct ReadFile {
    path: PathBuf,
    /// A virtualenv's `bin/activate`, accepted without classifying its contents.
    venv: bool,
    #[cfg(unix)]
    id: (u64, u64),
}

struct Classifier {
    root: Option<PathBuf>,
    risks: BTreeSet<Risk>,
    /// Looking for risks in what may or may not be a command (arguments of unknown tools,
    /// arithmetic): `Unparsed` found here is dropped, files are not read, writes not recorded.
    loose: bool,
    work: u32,
    exhausted: bool,
    /// `run` calls under way, for `MAX_RUN_NEST`.
    nest: u32,
    /// The git command being classified runs in another folder (`git -C DIR`).
    other_git_dir: bool,
    /// The folder the shell is in, relative to the project root, as `cd`s with literal
    /// arguments inside the project leave it; `None` once a `cd` went elsewhere or unknown.
    dir: Option<String>,
    /// Links this command makes (`ln`), relative to the root: writes through them can't be
    /// checked.
    links: Vec<String>,
    files: Vec<ReadFile>,
    file_bytes: usize,
    writes: Vec<Write>,
    cwd: bool,
}

impl Classifier {
    fn add(&mut self, risk: Risk) {
        self.risks.insert(risk);
    }

    fn unparsed(&mut self) {
        self.risks.insert(Risk::Unparsed);
    }

    fn spend(&mut self) -> bool {
        self.work += 1;
        if self.work > MAX_WORK {
            self.exhausted = true;
        }
        !self.exhausted
    }

    /// Runs `f` looking loosely: its risks count, but not its `Unparsed`.
    fn loosely(&mut self, f: impl FnOnce(&mut Self)) {
        let saved = std::mem::take(&mut self.risks);
        let was = std::mem::replace(&mut self.loose, true);
        f(self);
        self.loose = was;
        let found = std::mem::replace(&mut self.risks, saved);
        self.risks
            .extend(found.into_iter().filter(|r| *r != Risk::Unparsed));
    }

    fn finish(mut self) -> Vec<Risk> {
        if self.exhausted {
            self.unparsed();
        }
        if !self.files.is_empty() && self.scripts_may_change() {
            self.unparsed();
        }
        self.risks.into_iter().collect()
    }

    /// Whether something the command writes could be a script file it reads (or a `cd` makes
    /// a relative path name another file).
    fn scripts_may_change(&self) -> bool {
        if self.cwd {
            return true;
        }
        let Some(root) = &self.root else { return true };
        let scripts = self.files.iter().any(|f| !f.venv);
        self.writes.iter().any(|w| {
            let rel = match w {
                Write::Path(rel) => rel,
                Write::Unknown => return true,
                Write::Runner => return scripts,
            };
            let Ok(abs) = paths::resolve(root, rel) else {
                return true;
            };
            if self.files.iter().any(|f| f.path == abs) {
                return true;
            }
            match abs.metadata() {
                Ok(m) if m.is_dir() => true,
                #[cfg(unix)]
                Ok(m) => {
                    use std::os::unix::fs::MetadataExt;
                    self.files.iter().any(|f| f.id == (m.dev(), m.ino()))
                }
                _ => false,
            }
        })
    }

    /// Whether `rel` names something in the project (only with a project).
    fn project_has(&self, rel: &str) -> bool {
        let Some(rel) = self.in_dir(rel) else {
            return true;
        };
        self.root.as_ref().is_some_and(|root| {
            rel.is_empty() || paths::resolve(root, &rel).is_ok_and(|abs| abs.exists())
        })
    }

    /// `rel`, from the shell's folder, as a path from the root with `..` resolved: `None` when
    /// the folder is unknown or the path leaves the root.
    fn in_dir(&self, rel: &str) -> Option<String> {
        let base = self.dir.as_ref()?;
        let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
        for c in rel.split('/') {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                c => parts.push(c),
            }
        }
        Some(parts.join("/"))
    }

    /// The folder `ARG` names from the shell's folder, when it is a literal path that stays in
    /// the project (with a project, also through links: `paths::resolve`).
    fn folder_inside(&self, arg: Option<&Word>) -> Option<String> {
        let t = arg.and_then(Word::lit)?;
        if t.is_empty() || t.starts_with('/') || t.starts_with('~') || t == "-" {
            return None;
        }
        let rel = self.in_dir(t)?;
        match &self.root {
            Some(root) if !rel.is_empty() => paths::resolve(root, &rel).ok().map(|_| rel),
            _ => Some(rel),
        }
    }

    /// `cd ARG`, `pushd`, `popd`: a literal folder inside the project is followed, so later
    /// relative writes resolve from it. Any other change of folder (outside the project, a
    /// variable, `~`, `-`, none) makes the whole command `Unparsed`: what runs there, and what
    /// it writes to its current folder, can't be checked.
    pub(super) fn change_dir(&mut self, arg: Option<&Word>) {
        self.cwd = true;
        self.dir = self.folder_inside(arg);
        if self.dir.is_none() {
            self.unparsed();
        }
    }

    /// A tool's own folder option (`git -C`, `make -C`, `npm --prefix`, `env -C`): `Unparsed`
    /// unless it names a literal folder inside the project.
    pub(super) fn check_dir(&mut self, arg: Option<&Word>) {
        self.cwd = true;
        if self.folder_inside(arg).is_none() {
            self.unparsed();
        }
    }

    /// `ln [-s] TARGET LINK`: a link whose target is literal and inside the project is just
    /// another project file; one that points anywhere else is `Unparsed` (it could lead a later
    /// write, or a later run, outside the project).
    pub(super) fn link(&mut self, target: Option<&Word>, link: &Word, symbolic: bool) {
        let inside = target.and_then(Word::lit).is_some_and(|t| {
            if t.is_empty() || t.starts_with('/') || t.starts_with('~') {
                return false;
            }
            // A symbolic link's relative target counts from the link's own folder.
            let from = match (symbolic, link.lit()) {
                (true, Some(l)) => l
                    .rsplit_once('/')
                    .map_or(String::new(), |(d, _)| format!("{d}/")),
                (true, None) => return false,
                (false, _) => String::new(),
            };
            let w = Word {
                text: format!("{from}{t}"),
                ..Word::default()
            };
            self.folder_inside(Some(&w)).is_some()
        });
        if !inside {
            self.unparsed();
            self.made_link(link);
        }
    }

    /// A link the command makes: later writes through it are `Unparsed`.
    pub(super) fn made_link(&mut self, w: &Word) {
        match w.lit().and_then(|t| self.in_dir(t)) {
            Some(rel) => self.links.push(rel),
            None => self.unparsed(),
        }
    }

    /// A file the command writes. A target outside the project (an absolute path other than
    /// `/tmp/<name>` and `/dev/null`-like devices, `~`, a `..` that leaves it, a link out of it)
    /// is `Unparsed`: it could replace a program on PATH or a shell's startup file. So is a
    /// target held in a variable.
    fn write_to(&mut self, target: Option<&Word>) {
        let Some(t) = target.and_then(Word::lit) else {
            self.unparsed();
            self.write_unknown();
            return;
        };
        if matches!(t, "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty")
            || t.starts_with("/dev/fd/")
        {
            return;
        }
        if rules::tmp_path(t) {
            return;
        }
        // Relative to the shell's folder (`cd sub && echo x > f`), resolved to the root.
        let rel = if t.is_empty() || t.starts_with('/') || t.starts_with('~') {
            None
        } else {
            self.in_dir(t)
        };
        let Some(rel) = rel else {
            self.unparsed();
            self.write_unknown();
            return;
        };
        if self
            .links
            .iter()
            .any(|l| rel == *l || rel.starts_with(&format!("{l}/")))
        {
            // Through a link made earlier in the same command: it may lead anywhere.
            self.unparsed();
        }
        if rel.is_empty() {
            // The folder itself (`cp x .`).
            self.write_unknown();
            return;
        }
        if let Some(root) = &self.root
            && paths::resolve(root, &rel).is_err()
        {
            self.unparsed();
        }
        if !self.loose {
            self.writes.push(Write::Path(rel));
        }
    }

    /// A project runner ran: it may have written anything.
    fn write_runner(&mut self) {
        if !self.loose {
            self.writes.push(Write::Runner);
        }
    }

    fn write_unknown(&mut self) {
        if !self.loose {
            self.writes.push(Write::Unknown);
        }
    }

    /// Classifies shell text run `depth` levels below the user's command.
    fn text(&mut self, text: &str, depth: u32) {
        if depth > MAX_DEPTH || text.len() > MAX_COMMAND_BYTES {
            self.unparsed();
            return;
        }
        if !self.spend() {
            return;
        }
        // Shells drop NUL and handle other control bytes in ways the parser doesn't model
        // (`gi\0t push` runs `git push`).
        if text
            .bytes()
            .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7f)
        {
            self.unparsed();
        }
        // What the person reads on the approval card must be what runs: any character the card can't draw as
        // itself (an allowlist, `visible::shows_as_typed`) is shown as an escape, so the command asks.
        if !crate::visible::shows_as_typed(text) {
            self.unparsed();
        }
        let p = parse::parse(text);
        if p.unparsed {
            self.unparsed();
        }
        for loose in &p.loose {
            self.loosely(|c| c.text(loose, depth + 1));
        }
        for i in 0..p.cmds.len() {
            self.cmd(&p, i, depth);
        }
    }

    /// A string a command runs as shell code (`sh -c`, `eval`, `trap`): its literal text.
    fn script_word(&mut self, ctx: Ctx<'_>, w: &Word) {
        match w.lit() {
            Some(t) => self.text(t, ctx.depth + 1),
            None => {
                self.unparsed();
                if w.subs.clone().any(|j| rules::fetches(&ctx.p.cmds[j].words)) {
                    self.add(Risk::InstallPackages);
                }
            }
        }
    }

    fn cmd(&mut self, p: &Parsed, i: usize, depth: u32) {
        let cmd = &p.cmds[i];
        let mut stdin = match cmd.pipe {
            Pipe::None => Stdin::None,
            Pipe::From(j) => Stdin::Pipe(Some(j)),
            Pipe::Unknown => Stdin::Pipe(None),
        };
        for r in &cmd.redirs {
            match (r.kind, r.target.as_ref()) {
                (RedirKind::Out, target) => self.write_to(target),
                (RedirKind::In, Some(t)) => stdin = Stdin::File(t),
                (RedirKind::HereString, Some(t)) => stdin = Stdin::Here(t),
                (RedirKind::Heredoc(h), _) => stdin = Stdin::Heredoc(h),
                _ => {}
            }
        }
        match cmd.kind {
            Kind::Header => {
                // `for NAME in …` sets NAME, like an assignment.
                if let Some(name) = cmd.words.get(1).and_then(Word::lit)
                    && !rules::plain_shell_var(name)
                    && !rules::env_allowed(name, None)
                {
                    self.unparsed();
                }
                return;
            }
            Kind::Simple => {}
        }
        // `[[ a > b ]]` compares in bash but truncates `b` in dash.
        if cmd.words.first().and_then(Word::lit) == Some("[[")
            && cmd
                .redirs
                .iter()
                .any(|r| matches!(r.kind, RedirKind::In | RedirKind::Out))
        {
            self.unparsed();
        }
        let mut words = cmd.words.as_slice();
        if words.len() > MAX_WORDS {
            self.unparsed();
            words = &words[..MAX_WORDS];
        }
        let ctx = Ctx {
            p,
            stdin,
            depth,
            extra: false,
        };
        self.run(ctx, words);
    }

    /// A word that sets a variable (`NAME=value`): its name and, when known, its value.
    fn assignment(&mut self, w: &Word) -> Option<(String, Option<String>)> {
        let text = w.text.get(..w.lit_prefix)?;
        let eq = text.find('=')?;
        let mut name = &text[..eq];
        if let Some(n) = name.strip_suffix('+') {
            name = n;
        }
        if let Some(open) = name.find('[') {
            let sub = name[open + 1..].strip_suffix(']')?;
            if sub.is_empty() || !sub.bytes().all(|b| b.is_ascii_digit()) {
                self.unparsed();
            }
            name = &name[..open];
        }
        let valid = name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid {
            return None;
        }
        let value = (!w.dynamic).then(|| w.text[eq + 1..].to_string());
        Some((name.to_string(), value))
    }

    /// `words` as one command: assignments, then the command and its arguments.
    fn run(&mut self, ctx: Ctx<'_>, words: &[Word]) {
        if !self.spend() {
            return;
        }
        if self.nest >= MAX_RUN_NEST {
            self.unparsed();
            return;
        }
        self.nest += 1;
        self.run_command(ctx, words);
        self.nest -= 1;
    }

    fn run_command(&mut self, ctx: Ctx<'_>, words: &[Word]) {
        let mut i = 0;
        let mut vars = Vec::new();
        while let Some(var) = words.get(i).and_then(|w| self.assignment(w)) {
            vars.push(var);
            i += 1;
        }
        // Variables: an allowlist. Before a project runner any name is free (it runs project
        // code anyway); alone they are shell variables, free when they can't be an exported one.
        let head = words.get(i).map(|w| rules::head_name(&w.text));
        for (name, value) in &vars {
            let free = rules::env_allowed(name, value.as_deref())
                || match head.as_deref() {
                    Some(h) => rules::project_runner(h, &words[i + 1..]),
                    None => rules::plain_shell_var(name),
                };
            if !free {
                self.unparsed();
            }
        }
        let Some(w) = words.get(i) else { return };
        if w.dynamic || w.glob || w.brace {
            self.unparsed();
            return;
        }
        let mut raw = w.text.as_str();
        if let Some(r) = raw.strip_prefix('=').filter(|r| !r.is_empty()) {
            raw = r; // zsh: `=git` is git's path
        }
        if raw.is_empty() {
            return;
        }
        if raw.contains('=') {
            // Not an assignment, so a command named `a=b`, or an env-style variable for `env`.
            self.unparsed();
            return;
        }
        let name = if raw.starts_with('/') {
            match rules::system_binary(raw) {
                Some(base) => base,
                None => {
                    self.unparsed();
                    return;
                }
            }
        } else if raw.starts_with('~') {
            self.unparsed();
            return;
        } else if raw.contains('/') {
            // `./gradlew`, `node_modules/.bin/eslint`: the project's own runners, by name.
            let file = raw.rsplit('/').next().unwrap_or(raw);
            let in_bin = raw.contains("node_modules/.bin/");
            if file == "gradlew" || (in_bin && rules::project_bin(file)) {
                self.dispatch(ctx, file, &words[i + 1..]);
                return;
            }
            self.script(ctx, w, Run::Exec);
            return;
        } else {
            raw
        };
        // Names are matched exactly: on a case-sensitive file system `Ls` is another program.
        let name = name.to_string();
        self.dispatch(ctx, &name, &words[i + 1..]);
        if ctx.extra && rules::sensitive(&name) {
            self.unparsed();
        }
    }

    /// A shell script file: read from the project and classified, or `Unparsed`.
    fn script(&mut self, ctx: Ctx<'_>, w: &Word, how: Run) {
        if self.loose {
            self.unparsed();
            return;
        }
        let Some(content) = self.read_script(w, how) else {
            self.unparsed();
            return;
        };
        self.text(&content, ctx.depth + 1);
    }

    fn read_script(&mut self, w: &Word, how: Run) -> Option<String> {
        let rel = w.lit()?;
        if rel.starts_with('/') || rel.starts_with('~') {
            return None;
        }
        let root = self.root.as_ref()?;
        if self.files.len() >= MAX_FILES {
            return None;
        }
        let abs = paths::resolve(root, rel).ok()?;
        // Read by folder handles at its real place (`confined`): never through a link on the
        // way or in `.git` (then it cannot be read: unparsed, asks).
        let (meta, bytes) = read_by_handle(root, &abs)?;
        if bytes.len() > MAX_COMMAND_BYTES || bytes.contains(&0) {
            return None;
        }
        self.file_bytes += bytes.len();
        if self.file_bytes > MAX_FILE_BYTES_TOTAL {
            return None;
        }
        let text = String::from_utf8(bytes).ok()?;
        if how == Run::Exec && !rules::shell_shebang(&text) {
            return None;
        }
        self.files.push(ReadFile {
            path: abs,
            venv: false,
            #[cfg(unix)]
            id: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            },
        });
        Some(text)
    }

    /// `. .venv/bin/activate`: a virtualenv's activate script, in the project, is free without
    /// classifying it (it sets PATH and PS1 and defines `deactivate`), unless its `bin` folder
    /// holds a program that would shadow an allowlisted command.
    fn venv_activate(&mut self, w: &Word) {
        if self.loose {
            return self.unparsed();
        }
        let ok = (|| {
            let rel = w.lit()?;
            let root = self.root.as_ref()?;
            if rel.starts_with('/') || rel.starts_with('~') || self.files.len() >= MAX_FILES {
                return None;
            }
            let abs = paths::resolve(root, rel).ok()?;
            let (meta, bytes) = read_by_handle(root, &abs)?;
            let text = String::from_utf8(bytes).ok()?;
            let control = text
                .bytes()
                .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7f);
            if control || !text.contains("VIRTUAL_ENV") || !text.contains("deactivate") {
                return None;
            }
            let folder = paths::rel_of(root, abs.parent()?)?;
            let dir = crate::confined::folder(root, &folder).ok()??;
            for entry in crate::confined::listing(&dir).ok()? {
                if rules::shadows_allowlisted(&entry.name) {
                    return None;
                }
            }
            self.files.push(ReadFile {
                path: abs,
                venv: true,
                #[cfg(unix)]
                id: {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino())
                },
            });
            Some(())
        })();
        if ok.is_none() {
            self.unparsed();
        }
    }

    /// A shell or interpreter that reads its program from stdin.
    fn stdin_program(&mut self, ctx: Ctx<'_>, shell: bool) {
        match ctx.stdin {
            Stdin::Pipe(Some(j)) if rules::pipeline_fetches(ctx.p, j) => {
                self.add(Risk::InstallPackages)
            }
            _ if !shell => self.unparsed(),
            Stdin::Heredoc(h) => {
                let doc = &ctx.p.heredocs[h];
                if doc.dynamic || !doc.closed {
                    self.unparsed();
                } else {
                    self.text(&doc.body, ctx.depth + 1);
                }
            }
            Stdin::Here(w) => self.script_word(ctx, w),
            Stdin::File(w) => self.script(ctx, w, Run::Shell),
            Stdin::Pipe(Some(j)) => match rules::cat_one_file(&ctx.p.cmds[j].words) {
                Some(w) => self.script(ctx, w, Run::Shell),
                None => self.unparsed(),
            },
            Stdin::Pipe(None) | Stdin::None => self.unparsed(),
        }
    }
}

/// A project script at `abs` (resolved, inside `root`) read by folder handles from the root
/// (`confined`): `None` through a link on the way, in `.git`, not a regular file, or over
/// `MAX_COMMAND_BYTES`.
fn read_by_handle(root: &Path, abs: &Path) -> Option<(std::fs::Metadata, Vec<u8>)> {
    use std::io::Read;
    let rel = paths::rel_of(root, abs)?;
    let file = crate::confined::entry(root, &rel).ok()?.open().ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_COMMAND_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_COMMAND_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some((meta, bytes))
}
