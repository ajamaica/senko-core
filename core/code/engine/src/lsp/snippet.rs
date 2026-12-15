//! A completion's snippet (LSP `InsertTextFormat.Snippet`) as the plain text both hosts insert,
//! written for Senko. Tab stops and placeholders become their text (a choice its first option,
//! a variable its default or nothing: no variable is ever resolved, so nothing about the device
//! or the file reaches the text); `\$`, `\}` and `\\` are their characters. What the person
//! lands on is the first placeholder (the lowest positive tab stop), else `$0`, else the end.
//! Nested tab stops are not navigated. Anything that does not parse is kept as written.
//!
//! Bounded and linear (4a/5a review I1): placeholders nest at most `MAX_DEPTH` deep; once a
//! placeholder runs to the end of the text unclosed, no enclosing one can close either, so the
//! rest is kept as written at once instead of being parsed again level by level (at most
//! `MAX_DEPTH` copies of the tail). Every character step is paid from a budget the caller
//! shares across a whole answer (`plain_within`); a snippet the budget cannot pay for is not
//! made plain at all (`None`).

const MAX_DEPTH: usize = 16;
/// The budget of one `plain` call (tests).
#[cfg(test)]
const MAX_STEPS: usize = 1_000_000;

/// The plain text and the UTF-16 range in it to select after inserting.
#[derive(Debug, Clone, PartialEq)]
pub struct Plain {
    pub text: String,
    pub select: (u32, u32),
}

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Top,
    /// Inside `${n:...}` or `${var:...}`: ends at `}`.
    Inner,
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    out: String,
    units: u32,
    /// (tab stop, start, end) in UTF-16 units of `out`.
    stops: Vec<(u32, u32, u32)>,
    /// Steps left of the caller's budget.
    left: usize,
    /// A placeholder ran to the end of the text without its `}`: nothing after its `$` can
    /// parse any more, so every level keeps the rest as written.
    unclosed: bool,
}

struct Saved {
    at: usize,
    len: usize,
    units: u32,
    stops: usize,
}

impl Parser {
    fn save(&self) -> Saved {
        Saved {
            at: self.at,
            len: self.out.len(),
            units: self.units,
            stops: self.stops.len(),
        }
    }

    fn restore(&mut self, s: Saved) {
        self.at = s.at;
        self.out.truncate(s.len);
        self.units = s.units;
        self.stops.truncate(s.stops);
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn push(&mut self, c: char) {
        self.out.push(c);
        self.units += c.len_utf16() as u32;
    }

    /// Too much work: give up on the whole snippet.
    fn spent(&mut self) -> bool {
        if self.left == 0 {
            return true;
        }
        self.left -= 1;
        false
    }

    /// Writes the rest of the text as it is (paid for, step by step).
    fn rest_as_written(&mut self) -> bool {
        while let Some(c) = self.peek(0) {
            if self.spent() {
                return false;
            }
            self.push(c);
            self.at += 1;
        }
        true
    }

    /// Elements until the end (`Top`) or an unescaped `}` (`Inner`, left unread). `false`
    /// when out of steps.
    fn elements(&mut self, depth: usize, level: Level) -> bool {
        while let Some(c) = self.peek(0) {
            if self.spent() {
                return false;
            }
            match c {
                '}' if level == Level::Inner => return true,
                '\\' => match self.peek(1) {
                    Some(e @ ('$' | '}' | '\\')) => {
                        self.push(e);
                        self.at += 2;
                    }
                    _ => {
                        self.push('\\');
                        self.at += 1;
                    }
                },
                '$' => {
                    let saved = self.save();
                    match self.dollar(depth) {
                        Some(true) => {}
                        Some(false) => {
                            self.restore(saved);
                            if self.unclosed {
                                // No `}` is left to close anything: no backtracking.
                                return self.rest_as_written();
                            }
                            self.push('$');
                            self.at += 1;
                        }
                        None => return false,
                    }
                }
                c => {
                    self.push(c);
                    self.at += 1;
                }
            }
        }
        true
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.at;
        while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        if self.at == start {
            return None;
        }
        let digits: String = self.chars[start..self.at].iter().collect();
        // A huge tab stop number is still a tab stop, ranked last.
        Some(digits.parse().unwrap_or(u32::MAX))
    }

    fn name(&mut self) -> bool {
        if !self
            .peek(0)
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        {
            return false;
        }
        while self
            .peek(0)
            .is_some_and(|c| c == '_' || c.is_ascii_alphanumeric())
        {
            self.at += 1;
        }
        true
    }

    /// At a `$`: `Some(true)` when it began a tab stop, placeholder, choice or variable (read
    /// and written), `Some(false)` when it did not (the caller writes `$`), `None` when out of
    /// steps.
    fn dollar(&mut self, depth: usize) -> Option<bool> {
        self.at += 1;
        let start = self.units;
        if let Some(n) = self.number() {
            self.stops.push((n, start, start));
            return Some(true);
        }
        if self.name() {
            return Some(true);
        }
        if self.peek(0) != Some('{') {
            return Some(false);
        }
        self.at += 1;
        if let Some(n) = self.number() {
            match self.peek(0) {
                Some('}') => {
                    self.at += 1;
                    self.stops.push((n, start, start));
                    Some(true)
                }
                Some(':') if depth < MAX_DEPTH => {
                    self.at += 1;
                    if !self.elements(depth + 1, Level::Inner) {
                        return None;
                    }
                    if self.peek(0) != Some('}') {
                        self.unclosed |= self.peek(0).is_none();
                        return Some(false);
                    }
                    self.at += 1;
                    self.stops.push((n, start, self.units));
                    Some(true)
                }
                Some('|') => {
                    self.at += 1;
                    let ok = self.choice();
                    if ok {
                        self.stops.push((n, start, self.units));
                    }
                    Some(ok)
                }
                _ => Some(false),
            }
        } else if self.name() {
            match self.peek(0) {
                Some('}') => {
                    self.at += 1;
                    Some(true)
                }
                Some(':') if depth < MAX_DEPTH => {
                    self.at += 1;
                    if !self.elements(depth + 1, Level::Inner) {
                        return None;
                    }
                    if self.peek(0) != Some('}') {
                        self.unclosed |= self.peek(0).is_none();
                        return Some(false);
                    }
                    self.at += 1;
                    Some(true)
                }
                // A transform (`${var/regex/format/options}`): nothing is written.
                Some('/') => Some(self.skip_transform()),
                _ => Some(false),
            }
        } else {
            Some(false)
        }
    }

    /// `a,b,c|}` after `${n|`: writes the first option.
    fn choice(&mut self) -> bool {
        let mut first = true;
        while let Some(c) = self.peek(0) {
            if self.spent() {
                return false;
            }
            match c {
                '\\' if matches!(self.peek(1), Some('$' | '}' | '\\' | ',' | '|')) => {
                    if first {
                        let e = self.peek(1).unwrap_or('\\');
                        self.push(e);
                    }
                    self.at += 2;
                }
                ',' => {
                    first = false;
                    self.at += 1;
                }
                '|' => {
                    if self.peek(1) == Some('}') {
                        self.at += 2;
                        return true;
                    }
                    return false;
                }
                c => {
                    if first {
                        self.push(c);
                    }
                    self.at += 1;
                }
            }
        }
        // Unclosed to the end: nothing after can close (no rescan from each later `$`).
        self.unclosed = true;
        false
    }

    /// Past `/regex/format/options}`, braces in the format counted.
    fn skip_transform(&mut self) -> bool {
        let mut depth = 0usize;
        while let Some(c) = self.peek(0) {
            if self.spent() {
                return false;
            }
            match c {
                '\\' => self.at += 2,
                '{' => {
                    depth += 1;
                    self.at += 1;
                }
                '}' if depth == 0 => {
                    self.at += 1;
                    return true;
                }
                '}' => {
                    depth -= 1;
                    self.at += 1;
                }
                _ => self.at += 1,
            }
        }
        self.unclosed = true;
        false
    }
}

/// `snippet` as plain text, and what to select in it; past `MAX_STEPS` kept as written.
#[cfg(test)]
fn plain(snippet: &str) -> Plain {
    let mut budget = MAX_STEPS;
    plain_within(snippet, &mut budget).unwrap_or_else(|| {
        let end = snippet.encode_utf16().count() as u32;
        Plain {
            text: snippet.to_string(),
            select: (end, end),
        }
    })
}

/// `plain`, paying each character step from `budget` (shared by every snippet of an answer);
/// `None` when the budget runs out (it is then 0).
pub fn plain_within(snippet: &str, budget: &mut usize) -> Option<Plain> {
    let mut p = Parser {
        chars: snippet.chars().collect(),
        at: 0,
        out: String::with_capacity(snippet.len()),
        units: 0,
        stops: Vec::new(),
        left: *budget,
        unclosed: false,
    };
    let done = p.elements(0, Level::Top);
    *budget = p.left;
    if !done {
        *budget = 0;
        return None;
    }
    let first = p
        .stops
        .iter()
        .filter(|(n, ..)| *n > 0)
        .min_by_key(|(n, ..)| *n)
        .or_else(|| p.stops.iter().find(|(n, ..)| *n == 0));
    let select = first.map_or((p.units, p.units), |&(_, a, b)| (a, b));
    Some(Plain {
        text: p.out,
        select,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(snippet: &str, text: &str, select: (u32, u32)) {
        assert_eq!(
            plain(snippet),
            Plain {
                text: text.into(),
                select
            },
            "{snippet:?}"
        );
    }

    #[test]
    fn snippets_become_plain_text() {
        check("print($1)$0", "print()", (6, 6));
        check("for ${1:i} in ${2:xs} {$0}", "for i in xs {}", (4, 5));
        check("${2:b} ${1:a}", "b a", (2, 3));
        check("f($0)", "f()", (2, 2));
        check("no stops", "no stops", (8, 8));
        check("${1:outer ${2:inner}}", "outer inner", (0, 11));
        check("${1|one,two|}", "one", (0, 3));
        check("${1|a\\,b,c|}", "a,b", (0, 3));
        check("\\$1 \\} \\\\ \\x", "$1 } \\ \\x", (9, 9));
        check("${TM_FILENAME} ${HOME:~} $USER.", " ~ .", (4, 4));
        check("${TM_FILENAME/(.*)/${1:/upcase}/}x", "x", (1, 1));
        check("😀${1:é}", "😀é", (2, 3));
        // What does not parse is kept as written.
        check("$", "$", (1, 1));
        check("${", "${", (2, 2));
        check("${1:open", "${1:open", (8, 8));
        check("${1|a,b", "${1|a,b", (7, 7));
        check("cost: $ 5", "cost: $ 5", (9, 9));
        check("${99999999999}", "", (0, 0));
    }

    #[test]
    fn hostile_snippets_are_bounded() {
        // Deep nesting past MAX_DEPTH: the deepest part is kept as written, no overflow.
        let deep = "${1:".repeat(200) + &"}".repeat(200);
        let p = plain(&deep);
        assert!(p.text.len() < deep.len());
        // Unclosed nesting everywhere: much backtracking, still answers (as written, or plain).
        let unclosed = "${1:".repeat(4000);
        let p = plain(&unclosed);
        assert!(p.text.starts_with("${1:") || p.text.is_empty());
        let many = "$".repeat(16 << 10);
        assert_eq!(plain(&many).text, many);
    }

    /// 4a/5a review I1: unclosed nested placeholders cost linear work, not a backtrack per
    /// level, and the budget is shared: a hostile snippet uses little of it.
    #[test]
    fn unclosed_placeholders_are_linear() {
        let hostile = "${1:".repeat(20);
        let mut budget = MAX_STEPS;
        let p = plain_within(&hostile, &mut budget).unwrap();
        assert_eq!(p.text, hostile);
        assert!(
            MAX_STEPS - budget < 40 * hostile.len(),
            "{}",
            MAX_STEPS - budget
        );
        // A closed placeholder after an unclosed one stays as written too.
        check("${1:a ${2:b}", "${1:a ${2:b}", (12, 12));
        let mut budget = MAX_STEPS;
        let choices = "${1|a".repeat(4000);
        assert_eq!(plain_within(&choices, &mut budget).unwrap().text, choices);
        assert!(MAX_STEPS - budget < 4 * choices.len());
        let mut none = 3;
        assert_eq!(plain_within("abcdef", &mut none), None);
        assert_eq!(none, 0);
    }
}
