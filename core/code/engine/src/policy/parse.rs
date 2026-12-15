//! Shell text to a flat list of commands, for the classifier (`policy.rs`). Quote-aware (single,
//! double, `$'…'`, backslash); `$( … )`, backticks, `( … )`, `{ … }`, `case`, `[[ … ]]`, heredocs
//! and function bodies all add their commands to the same list, because all of them run. What
//! this parser does not follow sets `unparsed`; it never guesses a command away.

use std::ops::Range;

/// Nesting (substitutions, subshells, backticks) past this is refused, not followed.
const MAX_NEST: u32 = 32;
/// Bytes allowed in an arithmetic expression that needs no further look: no names, no `$`.
const ARITH_SAFE: &[u8] = b"0123456789 \t\n+-*/%<>=!&|^~?:,()";

#[derive(Clone, Debug, Default)]
pub(super) struct Word {
    /// The literal text after quote removal; expansions add nothing to it.
    pub text: String,
    /// Holds a parameter, a command substitution or arithmetic: its value is unknown.
    pub dynamic: bool,
    /// Holds an unquoted `*`, `?` or `[…]`.
    pub glob: bool,
    /// Holds an unquoted brace expansion (`{a,b}`, `{1..3}`).
    pub brace: bool,
    /// Holds a quote or a backslash.
    pub quoted: bool,
    /// Bytes of `text` from its start that came from unquoted literal characters.
    pub lit_prefix: usize,
    /// The word is exactly `$#`, `$?`, `$$`, `$!` or `${#name}`: always a plain number.
    pub safe_number: bool,
    /// Commands this word's substitutions added, in `Parsed::cmds`.
    pub subs: Range<usize>,
}

impl Word {
    /// The text, if it is known exactly: no expansion, glob or brace expansion.
    pub fn lit(&self) -> Option<&str> {
        (!self.dynamic && !self.glob && !self.brace).then_some(self.text.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RedirKind {
    /// `<`
    In,
    /// `>`, `>>`, `>|`, `<>`, `&>`, `&>>`, `>&file`
    Out,
    /// `>&2`, `<&0`, `>&-`
    Dup,
    /// `<<`, `<<-`: the heredoc at this index of `Parsed::heredocs`.
    Heredoc(usize),
    /// `<<<`
    HereString,
}

#[derive(Clone, Debug)]
pub(super) struct Redir {
    pub kind: RedirKind,
    pub target: Option<Word>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pipe {
    None,
    /// Stdin is the output of this command (an index in `Parsed::cmds`).
    From(usize),
    /// Stdin is the output of a group or subshell.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Simple,
    /// `for`/`select` header: its words are not a command.
    Header,
}

#[derive(Clone, Debug)]
pub(super) struct Cmd {
    pub words: Vec<Word>,
    pub redirs: Vec<Redir>,
    pub pipe: Pipe,
    pub kind: Kind,
}

impl Cmd {
    fn new(pipe: Pipe) -> Self {
        Self {
            words: Vec::new(),
            redirs: Vec::new(),
            pipe,
            kind: Kind::Simple,
        }
    }
    fn is_empty(&self) -> bool {
        self.words.is_empty() && self.redirs.is_empty() && self.kind == Kind::Simple
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Heredoc {
    /// The body after expansion's quote rules (only meaningful when not `dynamic`).
    pub body: String,
    /// The delimiter was unquoted and the body holds an expansion.
    pub dynamic: bool,
    /// The delimiter line was found.
    pub closed: bool,
}

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub cmds: Vec<Cmd>,
    pub heredocs: Vec<Heredoc>,
    /// Something was not understood: the answer must include `Unparsed`.
    pub unparsed: bool,
    /// Text that may hold commands but whose syntax is not a command list (arithmetic that may
    /// be a subshell): the classifier looks at it for risks, without asking for its errors.
    pub loose: Vec<String>,
}

pub(super) fn parse(text: &str) -> Parsed {
    let mut out = Parsed::default();
    let result = {
        let mut p = Parser {
            s: text.as_bytes(),
            pos: 0,
            out: &mut out,
            nest: 0,
            pending: Vec::new(),
        };
        p.list(End::Eof).and_then(|()| p.read_heredocs())
    };
    if result.is_err() {
        out.unparsed = true;
    }
    out
}

/// A heredoc whose body starts after the next newline: (index, delimiter, strip tabs, quoted).
type Pending = (usize, Vec<u8>, bool, bool);

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Eof,
    Paren,
    Case,
}

type R<T> = Result<T, ()>;

/// Builds one word's text and flags.
#[derive(Default)]
struct Builder {
    bytes: Vec<u8>,
    w: Word,
    closed_prefix: bool,
    lbrace: bool,
    rbrace: bool,
    comma: bool,
    parts: u32,
    safe: bool,
}

impl Builder {
    fn lit(&mut self, c: u8) {
        self.bytes.push(c);
        if !self.closed_prefix {
            self.w.lit_prefix = self.bytes.len();
        }
    }
    fn quoted(&mut self, bytes: &[u8]) {
        self.w.quoted = true;
        self.closed_prefix = true;
        self.bytes.extend_from_slice(bytes);
    }
    fn dynamic(&mut self, safe_number: bool) {
        self.w.dynamic = true;
        self.closed_prefix = true;
        self.parts += 1;
        self.safe = safe_number;
    }
    fn finish(mut self, subs: Range<usize>) -> Word {
        self.w.text = String::from_utf8_lossy(&self.bytes).into_owned();
        self.w.brace = self.lbrace && self.rbrace && (self.comma || self.w.text.contains(".."));
        if matches!(self.w.text.as_str(), "[" | "[[" | "]]" | "]") {
            self.w.glob = false;
        }
        self.w.safe_number = self.parts == 1 && self.safe && self.bytes.is_empty();
        self.w.subs = subs;
        self.w
    }
}

struct Parser<'a, 'o> {
    s: &'a [u8],
    pos: usize,
    out: &'o mut Parsed,
    nest: u32,
    pending: Vec<Pending>,
}

fn is_delim(c: Option<u8>) -> bool {
    matches!(
        c,
        None | Some(b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>')
    )
}

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

const RESERVED: &[&str] = &[
    "if", "then", "elif", "else", "fi", "do", "done", "while", "until", "!", "{", "}", "esac",
];

impl Parser<'_, '_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }
    fn at(&self, off: usize) -> Option<u8> {
        self.s.get(self.pos + off).copied()
    }
    fn starts(&self, w: &[u8]) -> bool {
        self.s[self.pos..].starts_with(w)
    }
    fn word_is(&self, w: &[u8]) -> bool {
        self.starts(w) && is_delim(self.s.get(self.pos + w.len()).copied())
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        if self.nest >= MAX_NEST {
            return Err(());
        }
        self.nest += 1;
        let r = f(self);
        self.nest -= 1;
        r
    }

    /// Spaces, tabs and line continuations.
    fn blanks(&mut self) {
        loop {
            match self.peek() {
                Some(b' ' | b'\t') => self.pos += 1,
                Some(b'\\') if self.at(1) == Some(b'\n') => self.pos += 2,
                _ => return,
            }
        }
    }

    fn comment(&mut self) {
        while let Some(c) = self.peek() {
            if c == b'\n' {
                return;
            }
            self.pos += 1;
        }
    }

    fn newline(&mut self) -> R<()> {
        self.pos += 1;
        self.read_heredocs()
    }

    /// Blanks, comments and newlines.
    fn space(&mut self) -> R<()> {
        loop {
            self.blanks();
            match self.peek() {
                Some(b'\n') => self.newline()?,
                Some(b'#') => self.comment(),
                _ => return Ok(()),
            }
        }
    }

    fn list(&mut self, end: End) -> R<()> {
        loop {
            self.blanks();
            let Some(c) = self.peek() else {
                return if end == End::Eof { Ok(()) } else { Err(()) };
            };
            match c {
                b'#' => self.comment(),
                b'\n' => self.newline()?,
                b';' => {
                    if end == End::Case && matches!(self.at(1), Some(b';' | b'&')) {
                        return Ok(());
                    }
                    self.pos += 1;
                }
                b'&' | b'|' => self.pos += 1,
                b')' => match end {
                    End::Paren => {
                        self.pos += 1;
                        return Ok(());
                    }
                    End::Case => return Err(()),
                    End::Eof => {
                        self.out.unparsed = true;
                        self.pos += 1;
                    }
                },
                _ => {
                    if end == End::Case && self.word_is(b"esac") {
                        return Ok(());
                    }
                    self.pipeline()?;
                }
            }
        }
    }

    fn pipeline(&mut self) -> R<()> {
        let mut pipe = Pipe::None;
        loop {
            let last = self.simple(pipe)?;
            self.blanks();
            if self.peek() == Some(b'|') && self.at(1) != Some(b'|') {
                self.pos += 1;
                if self.peek() == Some(b'&') {
                    self.pos += 1;
                }
                self.space()?;
                pipe = match last {
                    Some(i) => Pipe::From(i),
                    None => Pipe::Unknown,
                };
                continue;
            }
            return Ok(());
        }
    }

    fn push(&mut self, cmd: Cmd) -> Option<usize> {
        if cmd.is_empty() {
            return None;
        }
        self.out.cmds.push(cmd);
        Some(self.out.cmds.len() - 1)
    }

    /// One simple command (or the start of a compound one), up to an operator. Returns the
    /// index of the last command it added.
    fn simple(&mut self, pipe: Pipe) -> R<Option<usize>> {
        let mut cmd = Cmd::new(pipe);
        let mut last = None;
        let mut word_end = usize::MAX;
        loop {
            self.blanks();
            let Some(c) = self.peek() else { break };
            match c {
                b'\n' | b';' | b'|' | b')' => break,
                b'&' if self.at(1) != Some(b'>') => break,
                b'&' => self.redir(&mut cmd)?,
                b'<' | b'>' if self.at(1) == Some(b'(') => {
                    let w = self.procsub()?;
                    cmd.words.push(w);
                }
                b'<' | b'>' => self.redir(&mut cmd)?,
                b'#' => self.comment(),
                b'(' => {
                    let adjacent = word_end == self.pos;
                    if cmd.words.is_empty() && cmd.kind == Kind::Simple {
                        self.paren_command()?;
                        // Words after a group form a command of their own.
                        last = self.push(std::mem::replace(&mut cmd, Cmd::new(Pipe::Unknown)));
                    } else if adjacent && cmd.words.last().is_some_and(|w| w.text.ends_with('=')) {
                        self.array()?;
                    } else if cmd.words.len() == 1 && self.is_function_parens() {
                        // `name ()`: a definition. Its body follows as commands; the name
                        // lives on in a shell that does, so it is never free.
                        self.out.unparsed = true;
                        cmd = Cmd::new(Pipe::None);
                    } else {
                        self.out.unparsed = true;
                        self.pos += 1;
                        self.deeper(|p| p.list(End::Paren))?;
                    }
                }
                _ => {
                    let w = self.word()?;
                    word_end = self.pos;
                    let fd_word = !w.quoted
                        && !w.dynamic
                        && (w.text.bytes().all(|b| b.is_ascii_digit())
                            || (w.text.starts_with('{')
                                && w.text.ends_with('}')
                                && w.text.len() > 2));
                    if fd_word
                        && matches!(self.peek(), Some(b'<' | b'>'))
                        && self.at(1) != Some(b'(')
                    {
                        self.redir(&mut cmd)?;
                        continue;
                    }
                    let lit = (!w.quoted && !w.dynamic).then(|| w.text.clone());
                    let first = cmd.words.is_empty() && cmd.kind == Kind::Simple;
                    match lit.as_deref() {
                        Some(r) if first && RESERVED.contains(&r) => {}
                        Some("{" | "}") => {
                            // `{`/`}` among words may open or close a group (zsh's short forms):
                            // what follows is read as a command.
                            last = self.push(std::mem::replace(&mut cmd, Cmd::new(Pipe::None)));
                        }
                        Some("case") if first => self.case_rest()?,
                        Some("do") if cmd.kind == Kind::Header => {
                            // `for x do …` (no `in`): the body starts here.
                            last = self.push(std::mem::replace(&mut cmd, Cmd::new(Pipe::None)));
                        }
                        Some("for" | "select") if first => {
                            cmd.kind = Kind::Header;
                            cmd.words.push(w);
                            self.blanks();
                            if self.starts(b"((") {
                                let end = self.arith_end(self.pos + 2).ok_or(())?;
                                self.arith(self.pos + 2..end);
                                self.pos = end + 2;
                            }
                        }
                        Some("function") if first => {
                            // A definition lives on in a shell that does: never free.
                            self.out.unparsed = true;
                            self.blanks();
                            if !is_delim(self.peek()) {
                                self.word()?;
                            }
                            self.blanks();
                            if self.peek() == Some(b'(') {
                                self.is_function_parens();
                            }
                        }
                        _ => cmd.words.push(w),
                    }
                }
            }
        }
        Ok(self.push(cmd).or(last))
    }

    /// At `(` after a function name: consumes `( )` and says whether it was there.
    fn is_function_parens(&mut self) -> bool {
        let mut i = self.pos + 1;
        while matches!(self.s.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        if self.s.get(i) == Some(&b')') {
            self.pos = i + 1;
            true
        } else {
            false
        }
    }

    /// `( … )` or `(( … ))` where a command starts.
    fn paren_command(&mut self) -> R<()> {
        if self.at(1) == Some(b'(')
            && let Some(end) = self.arith_end(self.pos + 2)
        {
            self.arith(self.pos + 2..end);
            self.pos = end + 2;
            return Ok(());
        }
        self.pos += 1;
        self.deeper(|p| p.list(End::Paren))
    }

    /// `name=( … )`: the words are values, but their substitutions run.
    fn array(&mut self) -> R<()> {
        self.pos += 1;
        loop {
            self.space()?;
            match self.peek() {
                None => return Err(()),
                Some(b')') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(c) if is_delim(Some(c)) => return Err(()),
                Some(_) => {
                    self.word()?;
                }
            }
        }
    }

    /// The `))` closing arithmetic that starts at `from`, by parenthesis count.
    fn arith_end(&self, from: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut i = from;
        while i < self.s.len() {
            match self.s[i] {
                b'(' => depth += 1,
                b')' if depth == 0 => {
                    return (self.s.get(i + 1) == Some(&b')')).then_some(i);
                }
                b')' => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// Arithmetic: names in it can be evaluated as expressions whose subscripts run
    /// substitutions, so anything beyond numbers and operators is unparsed, and read as
    /// commands too (it may have been a subshell).
    fn arith(&mut self, range: Range<usize>) {
        let content = &self.s[range];
        if !content.iter().all(|c| ARITH_SAFE.contains(c)) {
            self.out.unparsed = true;
            self.out
                .loose
                .push(String::from_utf8_lossy(content).into_owned());
        }
    }

    fn case_rest(&mut self) -> R<()> {
        self.blanks();
        if is_delim(self.peek()) {
            return Err(());
        }
        self.word()?;
        self.space()?;
        if !self.word_is(b"in") {
            return Err(());
        }
        self.pos += 2;
        loop {
            self.space()?;
            if self.peek().is_none() {
                return Err(());
            }
            if self.word_is(b"esac") {
                self.pos += 4;
                return Ok(());
            }
            if self.peek() == Some(b'(') {
                self.pos += 1;
            }
            loop {
                self.blanks();
                if is_delim(self.peek()) && self.peek() != Some(b')') {
                    return Err(());
                }
                if self.peek() != Some(b')') {
                    self.word()?;
                    self.blanks();
                }
                match self.peek() {
                    Some(b'|') => self.pos += 1,
                    Some(b')') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(()),
                }
            }
            self.deeper(|p| p.list(End::Case))?;
            if self.starts(b";;&") {
                self.pos += 3;
            } else if self.starts(b";;") || self.starts(b";&") {
                self.pos += 2;
            }
        }
    }

    fn procsub(&mut self) -> R<Word> {
        self.out.unparsed = true;
        self.pos += 2;
        let start = self.out.cmds.len();
        self.deeper(|p| p.list(End::Paren))?;
        let mut b = Builder::default();
        b.dynamic(false);
        Ok(b.finish(start..self.out.cmds.len()))
    }

    fn redir(&mut self, cmd: &mut Cmd) -> R<()> {
        const OPS: &[(&[u8], u8)] = &[
            (b"<<<", 4),
            (b"<<-", 2),
            (b"<<", 1),
            (b"<>", 0),
            (b"<&", 3),
            (b"<", 5),
            (b"&>>", 0),
            (b"&>", 0),
            (b">>", 0),
            (b">|", 0),
            (b">&", 3),
            (b">", 0),
        ];
        let (len, op) = OPS
            .iter()
            .find(|(t, _)| self.starts(t))
            .map(|(t, op)| (t.len(), *op))
            .ok_or(())?;
        self.pos += len;
        self.blanks();
        let target = if matches!(self.peek(), Some(b'<' | b'>')) && self.at(1) == Some(b'(') {
            self.procsub()?
        } else if is_delim(self.peek()) {
            return Err(());
        } else {
            self.word()?
        };
        match op {
            1 | 2 => {
                if target.dynamic {
                    self.out.unparsed = true;
                }
                self.out.heredocs.push(Heredoc::default());
                let idx = self.out.heredocs.len() - 1;
                let delim = target.text.into_bytes();
                self.pending.push((idx, delim, op == 2, target.quoted));
                cmd.redirs.push(Redir {
                    kind: RedirKind::Heredoc(idx),
                    target: None,
                });
            }
            3 => {
                let fd = target.text == "-" || target.text.bytes().all(|b| b.is_ascii_digit());
                let kind = if fd && !target.dynamic {
                    RedirKind::Dup
                } else {
                    RedirKind::Out
                };
                cmd.redirs.push(Redir {
                    kind,
                    target: Some(target),
                });
            }
            4 => cmd.redirs.push(Redir {
                kind: RedirKind::HereString,
                target: Some(target),
            }),
            5 => cmd.redirs.push(Redir {
                kind: RedirKind::In,
                target: Some(target),
            }),
            _ => cmd.redirs.push(Redir {
                kind: RedirKind::Out,
                target: Some(target),
            }),
        }
        Ok(())
    }

    fn read_heredocs(&mut self) -> R<()> {
        for (idx, delim, strip, quoted) in std::mem::take(&mut self.pending) {
            let mut body = Vec::new();
            let mut closed = false;
            while self.pos < self.s.len() {
                let end = self.s[self.pos..]
                    .iter()
                    .position(|&c| c == b'\n')
                    .map_or(self.s.len(), |i| self.pos + i);
                let mut line = &self.s[self.pos..end];
                if strip {
                    while let [b'\t', rest @ ..] = line {
                        line = rest;
                    }
                }
                self.pos = (end + 1).min(self.s.len());
                if line == delim.as_slice() {
                    closed = true;
                    break;
                }
                body.extend_from_slice(line);
                body.push(b'\n');
            }
            if !closed {
                self.out.unparsed = true;
            }
            let (text, dynamic) = if quoted {
                (String::from_utf8_lossy(&body).into_owned(), false)
            } else {
                self.expand_heredoc(&body)?
            };
            self.out.heredocs[idx] = Heredoc {
                body: text,
                dynamic,
                closed,
            };
        }
        Ok(())
    }

    /// An unquoted heredoc's body: the outer shell expands it (and runs its substitutions)
    /// whatever command reads it.
    fn expand_heredoc(&mut self, body: &[u8]) -> R<(String, bool)> {
        let nest = self.nest;
        let mut sub = Parser {
            s: body,
            pos: 0,
            out: &mut *self.out,
            nest,
            pending: Vec::new(),
        };
        let mut b = Builder::default();
        while let Some(c) = sub.peek() {
            match c {
                b'\\' if matches!(sub.at(1), Some(b'$' | b'`' | b'\\' | b'\n')) => {
                    if sub.at(1) != Some(b'\n') {
                        b.quoted(&[sub.s[sub.pos + 1]]);
                    }
                    sub.pos += 2;
                }
                b'$' => sub.dollar(&mut b, true)?,
                b'`' => sub.backtick(&mut b, true)?,
                _ => {
                    b.quoted(&[c]);
                    sub.pos += 1;
                }
            }
        }
        let w = b.finish(0..0);
        Ok((w.text, w.dynamic))
    }

    fn word(&mut self) -> R<Word> {
        let start = self.out.cmds.len();
        let mut b = Builder::default();
        while let Some(c) = self.peek() {
            match c {
                b' ' | b'\t' | b'\n' | b';' => break,
                b'&' | b'<' | b'>' | b'(' => break,
                b'|' | b')' => break,
                b'\\' => match self.at(1) {
                    Some(b'\n') => self.pos += 2,
                    Some(n) => {
                        b.quoted(&[n]);
                        self.pos += 2;
                    }
                    None => {
                        b.lit(b'\\');
                        self.pos += 1;
                    }
                },
                b'\'' => {
                    let from = self.pos + 1;
                    let end = self.s[from..].iter().position(|&c| c == b'\'').ok_or(())? + from;
                    b.quoted(&self.s[from..end]);
                    self.pos = end + 1;
                }
                b'"' => {
                    self.pos += 1;
                    self.dquote(&mut b)?;
                }
                b'$' => self.dollar(&mut b, false)?,
                b'`' => self.backtick(&mut b, false)?,
                b'*' | b'?' | b'[' => {
                    b.w.glob = true;
                    b.lit(c);
                    self.pos += 1;
                }
                _ => {
                    match c {
                        b'{' => b.lbrace = true,
                        b'}' => b.rbrace = true,
                        b',' => b.comma = true,
                        _ => {}
                    }
                    b.lit(c);
                    self.pos += 1;
                }
            }
        }
        Ok(b.finish(start..self.out.cmds.len()))
    }

    fn dquote(&mut self, b: &mut Builder) -> R<()> {
        b.quoted(&[]);
        loop {
            let c = self.peek().ok_or(())?;
            match c {
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'\\' => match self.at(1) {
                    Some(b'\n') => self.pos += 2,
                    Some(n @ (b'$' | b'`' | b'"' | b'\\')) => {
                        b.quoted(&[n]);
                        self.pos += 2;
                    }
                    _ => {
                        b.quoted(b"\\");
                        self.pos += 1;
                    }
                },
                b'$' => self.dollar(b, true)?,
                b'`' => self.backtick(b, true)?,
                _ => {
                    b.quoted(&[c]);
                    self.pos += 1;
                }
            }
        }
    }

    fn sub_list(&mut self) -> R<()> {
        self.deeper(|p| p.list(End::Paren))
    }

    fn dollar(&mut self, b: &mut Builder, in_dq: bool) -> R<()> {
        self.deeper(|p| p.dollar_inner(b, in_dq))
    }

    fn dollar_inner(&mut self, b: &mut Builder, in_dq: bool) -> R<()> {
        match self.at(1) {
            Some(b'(') => {
                if self.at(2) == Some(b'(')
                    && let Some(end) = self.arith_end(self.pos + 3)
                {
                    self.arith(self.pos + 3..end);
                    self.pos = end + 2;
                    b.dynamic(false);
                    return Ok(());
                }
                self.pos += 2;
                self.sub_list()?;
                b.dynamic(false);
            }
            Some(b'[') => {
                let from = self.pos + 2;
                let end = self.s[from..].iter().position(|&c| c == b']').ok_or(())? + from;
                self.arith(from..end);
                self.pos = end + 1;
                b.dynamic(false);
            }
            Some(b'{') => self.braced(b, in_dq)?,
            Some(b'\'') if !in_dq => self.ansi_c(b)?,
            Some(b'"') if !in_dq => self.pos += 1,
            Some(c) if c.is_ascii_digit() => {
                self.pos += 2;
                b.dynamic(false);
            }
            Some(c) if is_name_byte(c) => {
                self.pos += 1;
                while self.peek().is_some_and(is_name_byte) {
                    self.pos += 1;
                }
                b.dynamic(false);
            }
            Some(c @ (b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-')) => {
                self.pos += 2;
                b.dynamic(matches!(c, b'#' | b'?' | b'$' | b'!'));
            }
            _ => {
                if in_dq {
                    b.quoted(b"$");
                } else {
                    b.lit(b'$');
                }
                self.pos += 1;
            }
        }
        Ok(())
    }

    /// `${…}`. Only plain names, digit subscripts and the default/alternative, pattern and case
    /// operators are followed; indirection, transforms, substrings and zsh flags are unparsed.
    fn braced(&mut self, b: &mut Builder, in_dq: bool) -> R<()> {
        self.pos += 2;
        let mut length = false;
        if self.peek() == Some(b'#') && self.at(1) != Some(b'}') {
            length = true;
            self.pos += 1;
        }
        let name_start = self.pos;
        match self.peek() {
            Some(c) if c.is_ascii_digit() => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            Some(c) if is_name_byte(c) => {
                while self.peek().is_some_and(is_name_byte) {
                    self.pos += 1;
                }
            }
            Some(b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-') if !length => self.pos += 1,
            _ => {}
        }
        if self.pos == name_start {
            return self.skip_braced(b);
        }
        if self.peek() == Some(b'[') {
            let from = self.pos + 1;
            let end = self.s[from..].iter().position(|&c| c == b']').ok_or(())? + from;
            let sub = &self.s[from..end];
            if !(sub == b"@"
                || sub == b"*"
                || (!sub.is_empty() && sub.iter().all(u8::is_ascii_digit)))
            {
                self.out.unparsed = true;
            }
            self.pos = end + 1;
        }
        match self.peek() {
            Some(b'}') => {
                self.pos += 1;
                b.dynamic(length);
                return Ok(());
            }
            Some(b':') if matches!(self.at(1), Some(b'-' | b'=' | b'?' | b'+')) => self.pos += 2,
            Some(b':') => {
                // `${x:2}`, `${x: -1:3}`: only number offsets; others are arithmetic on names.
                let from = self.pos + 1;
                let end = self.s[from..].iter().position(|&c| c == b'}').ok_or(())? + from;
                if !self.s[from..end]
                    .iter()
                    .all(|c| c.is_ascii_digit() || b" -:".contains(c))
                {
                    self.out.unparsed = true;
                }
                self.pos = end + 1;
                b.dynamic(false);
                return Ok(());
            }
            Some(b'-' | b'=' | b'?' | b'+' | b'#' | b'%' | b'/' | b'^' | b',') if !length => {
                self.pos += 1
            }
            _ => return self.skip_braced(b),
        }
        b.dynamic(false);
        // The operator's word, up to the closing brace: its substitutions run.
        let mut tmp = Builder::default();
        loop {
            let c = self.peek().ok_or(())?;
            match c {
                b'}' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'\\' => self.pos += 2,
                b'\'' if !in_dq => {
                    let from = self.pos + 1;
                    let end = self.s[from..].iter().position(|&c| c == b'\'').ok_or(())? + from;
                    self.pos = end + 1;
                }
                b'"' => {
                    self.pos += 1;
                    self.dquote(&mut tmp)?;
                }
                b'$' => self.dollar(&mut tmp, in_dq)?,
                b'`' => self.backtick(&mut tmp, in_dq)?,
                _ => self.pos += 1,
            }
        }
    }

    /// A `${…}` form this parser doesn't follow: unparsed, skipped to its closing brace.
    fn skip_braced(&mut self, b: &mut Builder) -> R<()> {
        self.out.unparsed = true;
        b.dynamic(false);
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'{' => depth += 1,
                b'}' if depth == 0 => return Ok(()),
                b'}' => depth -= 1,
                _ => {}
            }
        }
        Err(())
    }

    /// `$'…'`, decoded as bash does.
    fn ansi_c(&mut self, b: &mut Builder) -> R<()> {
        self.pos += 2;
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or(())?;
            self.pos += 1;
            match c {
                b'\'' => break,
                b'\\' => {
                    let e = self.peek().ok_or(())?;
                    self.pos += 1;
                    let simple = match e {
                        b'a' => Some(7),
                        b'b' => Some(8),
                        b'e' | b'E' => Some(27),
                        b'f' => Some(12),
                        b'n' => Some(b'\n'),
                        b'r' => Some(b'\r'),
                        b't' => Some(b'\t'),
                        b'v' => Some(11),
                        b'\\' | b'\'' | b'"' | b'?' => Some(e),
                        _ => None,
                    };
                    if let Some(v) = simple {
                        out.push(v);
                        continue;
                    }
                    match e {
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(d - b'0');
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xff) as u8);
                        }
                        b'x' | b'u' | b'U' => {
                            let max = match e {
                                b'x' => 2,
                                b'u' => 4,
                                _ => 8,
                            };
                            let mut v = 0u32;
                            let mut n = 0;
                            while n < max {
                                match self.peek().and_then(|d| (d as char).to_digit(16)) {
                                    Some(d) => {
                                        v = v.wrapping_mul(16).wrapping_add(d);
                                        self.pos += 1;
                                        n += 1;
                                    }
                                    None => break,
                                }
                            }
                            if n == 0 {
                                out.extend_from_slice(&[b'\\', e]);
                            } else if e == b'x' {
                                out.push(v as u8);
                            } else {
                                let ch = char::from_u32(v).ok_or(())?;
                                out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                            }
                        }
                        b'c' => {
                            let x = self.peek().ok_or(())?;
                            self.pos += 1;
                            out.push(x & 0x1f);
                        }
                        _ => out.extend_from_slice(&[b'\\', e]),
                    }
                }
                _ => out.push(c),
            }
        }
        b.quoted(&out);
        Ok(())
    }

    fn backtick(&mut self, b: &mut Builder, in_dq: bool) -> R<()> {
        let mut i = self.pos + 1;
        let mut content = Vec::new();
        loop {
            let c = *self.s.get(i).ok_or(())?;
            match c {
                b'`' => break,
                b'\\' => match self.s.get(i + 1) {
                    Some(&n) if n == b'$' || n == b'`' || n == b'\\' || (in_dq && n == b'"') => {
                        content.push(n);
                        i += 2;
                    }
                    _ => {
                        content.push(b'\\');
                        i += 1;
                    }
                },
                _ => {
                    content.push(c);
                    i += 1;
                }
            }
        }
        self.pos = i + 1;
        if self.nest >= MAX_NEST {
            return Err(());
        }
        let nest = self.nest + 1;
        let mut sub = Parser {
            s: &content,
            pos: 0,
            out: &mut *self.out,
            nest,
            pending: Vec::new(),
        };
        sub.list(End::Eof)?;
        sub.read_heredocs()?;
        b.dynamic(false);
        Ok(())
    }
}
