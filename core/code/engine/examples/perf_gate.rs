//! Performance gate (spec §5): measures the engine on a real project and prints one JSON line per
//! scenario. Times are wall-clock milliseconds on the machine it runs on.
//!
//! Usage: `perf_gate <project> <scratch> [identifier] [fixture source]`
//!
//! `scratch` is a writable folder outside the project; it holds the trash folder and the
//! generated 5,000- and 20,000-line files (made by repeating `fixture source`, a path relative to
//! the project, default `src/shared/core/runtime/src/linux.rs`). `identifier` is the search
//! pattern, default `ChatStore`.
//!
//! Scenarios:
//! - `open_tree`: `Workspace::open`, then `list_dir` of the root and of every folder 3 levels
//!   below it (ignored folders are listed but not opened).
//! - `first_search_result`: one project search for the identifier. The engine returns all
//!   matches at once, so this is the time to the complete result, an upper bound for the first.
//! - `type_5000`: 200 single-character `Origin::User` edits in the middle of a 5,000-line file,
//!   each followed by `styled_lines` of the 60 visible lines.
//! - `highlight_20000`: open a 20,000-line file and `styled_lines` of its last screen (the first,
//!   full parse), then 50 keystrokes there. Calls run one at a time on the engine's worker, so the
//!   longest single call is the longest an edit can wait.
//! - `highlight_20000_sliced`: the same file through `styled_lines_within` with the bridge's
//!   8 ms slice, a keystroke before every call while the first parse is under way: the longest
//!   single call (what a queued edit can wait for now), the calls and time until the screen is
//!   styled, then 50 keystrokes there.
//! - `first_search_result_stream`: the identifier search as a `SearchJob`, polled every
//!   millisecond: time to the first matches and to the end.
//! - `lock_held_20000`: open, save and in-file find of the 20,000-line file in their steps:
//!   the time spent in the steps that need the workspace against the step that does not.
#![forbid(unsafe_code)]

use senko_code_engine::workspace::{
    MAX_SEARCH_MATCHES, Origin, PARSE_SLICE, Pos, Query, SearchJob, TextEdit, Workspace,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

const SCREEN: u32 = 60;
const TREE_DEPTH: usize = 3;
const RUNS: usize = 5;

type Fail = Box<dyn std::error::Error>;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn round(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Nearest-rank percentile.
fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn stats(samples: &[f64]) -> serde_json::Value {
    let mut s = samples.to_vec();
    s.sort_by(f64::total_cmp);
    json!({
        "runs": s.len(),
        "median_ms": round(pct(&s, 50.0)),
        "p95_ms": round(pct(&s, 95.0)),
        "max_ms": round(s.last().copied().unwrap_or(0.0)),
    })
}

fn emit(scenario: &str, mut v: serde_json::Value) {
    v["scenario"] = json!(scenario);
    println!("{v}");
}

fn open_tree(project: &Path, trash: &Path) -> Result<(), Fail> {
    let mut samples = Vec::new();
    let mut entries = 0;
    let mut folders = 0;
    for _ in 0..RUNS {
        let t = Instant::now();
        let ws = Workspace::open(project.to_path_buf(), trash.to_path_buf())?;
        let mut level = vec![String::new()];
        entries = 0;
        folders = 0;
        for depth in 0..=TREE_DEPTH {
            let mut next = Vec::new();
            for dir in &level {
                let list = ws.list_dir(dir)?;
                folders += 1;
                entries += list.len();
                if depth < TREE_DEPTH {
                    next.extend(
                        list.into_iter()
                            .filter(|e| e.dir && !e.ignored)
                            .map(|e| e.path),
                    );
                }
            }
            level = next;
        }
        samples.push(ms(t));
    }
    let mut v = stats(&samples);
    v["first_ms"] = json!(round(samples[0]));
    v["folders_listed"] = json!(folders);
    v["entries"] = json!(entries);
    emit("open_tree", v);
    Ok(())
}

fn first_search_result(project: &Path, trash: &Path, pattern: &str) -> Result<(), Fail> {
    let ws = Workspace::open(project.to_path_buf(), trash.to_path_buf())?;
    let query = Query {
        pattern: pattern.into(),
        case_sensitive: true,
        ..Query::default()
    };
    let mut samples = Vec::new();
    let mut found = 0;
    let mut files = 0;
    let mut truncated = false;
    for _ in 0..RUNS {
        let t = Instant::now();
        let (matches, more) = ws.search(&query, &AtomicBool::new(false))?;
        samples.push(ms(t));
        found = matches.len();
        let mut paths: Vec<&str> = matches.iter().map(|m| m.path.as_str()).collect();
        paths.dedup();
        files = paths.len();
        truncated = more;
    }
    let mut v = stats(&samples);
    v["first_ms"] = json!(round(samples[0]));
    v["pattern"] = json!(pattern);
    v["matches"] = json!(found);
    v["files"] = json!(files);
    v["truncated"] = json!(truncated);
    emit("first_search_result", v);
    Ok(())
}

/// Writes `lines` lines made by repeating `source`, and returns its name in `dir`.
fn fixture(dir: &Path, source: &Path, lines: usize) -> Result<String, Fail> {
    let text = std::fs::read_to_string(source)?;
    let src: Vec<&str> = text.lines().collect();
    if src.is_empty() {
        return Err("fixture source is empty".into());
    }
    let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("txt");
    let name = format!("fixture_{lines}.{ext}");
    let mut out = String::new();
    for i in 0..lines {
        out.push_str(src[i % src.len()]);
        out.push('\n');
    }
    std::fs::write(dir.join(&name), out)?;
    Ok(name)
}

/// Types `keys` characters at the end of `line`, each followed by `styled_lines` of the screen
/// that holds it; returns the per-keystroke and per-call times.
fn type_at(
    ws: &mut Workspace,
    buffer: u64,
    line: u32,
    keys: usize,
) -> Result<(Vec<f64>, Vec<f64>, bool), Fail> {
    let mut rev = ws.info(buffer)?.revision;
    let start = ws.text(buffer, line, 1)?[0].encode_utf16().count() as u32;
    let first = line.saturating_sub(SCREEN / 2);
    let typed = b"let senko = 1; ";
    let mut per_key = Vec::new();
    let mut per_call = Vec::new();
    let mut styled = false;
    for (i, col) in (0..keys).zip(start..) {
        let ch = typed[i % typed.len()] as char;
        let at = Pos { line, col };
        let t = Instant::now();
        rev = ws.edit(
            buffer,
            rev,
            vec![TextEdit {
                start: at,
                end: at,
                text: ch.to_string(),
            }],
            Origin::User,
        )?;
        let edit_ms = ms(t);
        let t2 = Instant::now();
        let lines = ws.styled_lines(buffer, first, SCREEN)?;
        per_call.push(edit_ms);
        per_call.push(ms(t2));
        per_key.push(ms(t));
        styled |= lines.iter().any(|(_, spans)| !spans.is_empty());
    }
    Ok((per_key, per_call, styled))
}

fn type_5000(fixtures: &Path, trash: &Path, source: &Path) -> Result<(), Fail> {
    let name = fixture(fixtures, source, 5000)?;
    let mut ws = Workspace::open(fixtures.to_path_buf(), trash.to_path_buf())?;
    let info = ws.open_file(&name)?;
    // Parse once, as the editor does when it first shows the file.
    ws.styled_lines(info.id, 2500 - SCREEN / 2, SCREEN)?;
    let (keys, _, styled) = type_at(&mut ws, info.id, 2500, 200)?;
    let mut v = stats(&keys);
    v["file"] = json!(name);
    v["lines"] = json!(info.line_count);
    v["highlighted"] = json!(styled);
    emit("type_5000", v);
    Ok(())
}

fn highlight_20000(fixtures: &Path, trash: &Path, source: &Path) -> Result<(), Fail> {
    let name = fixture(fixtures, source, 20000)?;
    let mut ws = Workspace::open(fixtures.to_path_buf(), trash.to_path_buf())?;
    let mut open_ms = Vec::new();
    let mut first_ms = Vec::new();
    let mut lines = 0;
    let mut highlighted = false;
    for _ in 0..RUNS {
        let t = Instant::now();
        let info = ws.open_file(&name)?;
        open_ms.push(ms(t));
        lines = info.line_count;
        let last = info.line_count.saturating_sub(SCREEN);
        let t = Instant::now();
        let screen = ws.styled_lines(info.id, last, SCREEN)?;
        first_ms.push(ms(t));
        highlighted = screen.iter().any(|(_, spans)| !spans.is_empty());
        ws.close_file(info.id)?;
    }
    // Keystrokes after the first parse, on the last screen.
    let info = ws.open_file(&name)?;
    let line = info.line_count.saturating_sub(SCREEN / 2);
    let t = Instant::now();
    ws.styled_lines(info.id, info.line_count.saturating_sub(SCREEN), SCREEN)?;
    let parse_ms = ms(t);
    let (keys, calls, styled) = type_at(&mut ws, info.id, line, 50)?;
    let worst_call = calls.iter().copied().fold(parse_ms, f64::max);
    let mut first = first_ms.clone();
    first.sort_by(f64::total_cmp);
    let mut open = open_ms.clone();
    open.sort_by(f64::total_cmp);
    let mut v = json!({
        "file": name,
        "lines": lines,
        "open_median_ms": round(pct(&open, 50.0)),
        "first_highlight_median_ms": round(pct(&first, 50.0)),
        "first_highlight_max_ms": round(first.last().copied().unwrap_or(0.0)),
        "highlighted": highlighted && styled,
        "keystroke": stats(&keys),
        "longest_call_ms": round(worst_call),
    });
    // The gate's number: the longest an edit queued on the worker can wait.
    v["median_ms"] = json!(round(pct(&first, 50.0)));
    v["p95_ms"] = json!(round(pct(&first, 95.0)));
    emit("highlight_20000", v);
    Ok(())
}

fn key(ws: &mut Workspace, buffer: u64, line: u32, col: u32) -> Result<f64, Fail> {
    let rev = ws.info(buffer)?.revision;
    let at = Pos { line, col };
    let t = Instant::now();
    ws.edit(
        buffer,
        rev,
        vec![TextEdit {
            start: at,
            end: at,
            text: "x".into(),
        }],
        Origin::User,
    )?;
    Ok(ms(t))
}

fn highlight_20000_sliced(fixtures: &Path, trash: &Path, source: &Path) -> Result<(), Fail> {
    let name = fixture(fixtures, source, 20000)?;
    let mut ws = Workspace::open(fixtures.to_path_buf(), trash.to_path_buf())?;
    let mut longest = Vec::new();
    let mut longest_key = Vec::new();
    let mut calls = Vec::new();
    let mut until_styled = Vec::new();
    for _ in 0..RUNS {
        let info = ws.open_file(&name)?;
        let last = info.line_count.saturating_sub(SCREEN);
        let line = info.line_count.saturating_sub(SCREEN / 2);
        let start = ws.text(info.id, line, 1)?[0].encode_utf16().count() as u32;
        let began = Instant::now();
        let (mut worst, mut worst_key, mut n) = (0f64, 0f64, 0u32);
        loop {
            // A keystroke lands between every two slices of the first parse.
            worst_key = worst_key.max(key(&mut ws, info.id, line, start + n)?);
            let t = Instant::now();
            let got = ws.styled_lines_within(info.id, last, SCREEN, Some(PARSE_SLICE))?;
            worst = worst.max(ms(t));
            n += 1;
            if got.styled {
                break;
            }
        }
        until_styled.push(ms(began));
        longest.push(worst);
        longest_key.push(worst_key);
        calls.push(f64::from(n));
        ws.close_file(info.id)?;
    }
    // Keystrokes once the tree is there: an edit, then the screen with the same slice.
    let info = ws.open_file(&name)?;
    let last = info.line_count.saturating_sub(SCREEN);
    let line = info.line_count.saturating_sub(SCREEN / 2);
    while !ws
        .styled_lines_within(info.id, last, SCREEN, Some(PARSE_SLICE))?
        .styled
    {}
    let start = ws.text(info.id, line, 1)?[0].encode_utf16().count() as u32;
    let mut keys = Vec::new();
    let mut unstyled = 0;
    for i in 0..50 {
        let t = Instant::now();
        key(&mut ws, info.id, line, start + i)?;
        let got = ws.styled_lines_within(info.id, last, SCREEN, Some(PARSE_SLICE))?;
        keys.push(ms(t));
        if !got.styled {
            unstyled += 1;
        }
    }
    let mut v = stats(&longest);
    v["file"] = json!(name);
    v["slice_ms"] = json!(PARSE_SLICE.as_millis() as u64);
    v["longest_call"] = stats(&longest);
    v["longest_edit_during_parse"] = stats(&longest_key);
    v["calls_until_styled"] = stats(&calls);
    v["until_styled"] = stats(&until_styled);
    v["keystroke_after"] = stats(&keys);
    v["keystrokes_answered_unstyled"] = json!(unstyled);
    emit("highlight_20000_sliced", v);
    Ok(())
}

fn first_search_result_stream(project: &Path, trash: &Path, pattern: &str) -> Result<(), Fail> {
    let ws = Workspace::open(project.to_path_buf(), trash.to_path_buf())?;
    let query = Query {
        pattern: pattern.into(),
        case_sensitive: true,
        ..Query::default()
    };
    let mut first = Vec::new();
    let mut whole = Vec::new();
    let mut found = 0;
    let mut first_batch = 0;
    for _ in 0..RUNS {
        let t = Instant::now();
        let job = SearchJob::start(ws.project_search(), &query, MAX_SEARCH_MATCHES)?;
        let mut total = 0;
        let mut first_at = None;
        loop {
            let batch = job.poll(500)?;
            if !batch.matches.is_empty() && first_at.is_none() {
                first_at = Some(ms(t));
                first_batch = batch.matches.len();
            }
            total += batch.matches.len();
            if batch.done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        whole.push(ms(t));
        first.push(first_at.unwrap_or_else(|| ms(t)));
        found = total;
    }
    let mut v = stats(&first);
    v["first_ms"] = json!(round(first[0]));
    v["to_first_matches"] = stats(&first);
    v["to_the_end"] = stats(&whole);
    v["pattern"] = json!(pattern);
    v["matches"] = json!(found);
    v["first_batch"] = json!(first_batch);
    emit("first_search_result_stream", v);
    Ok(())
}

fn lock_held_20000(fixtures: &Path, trash: &Path, source: &Path) -> Result<(), Fail> {
    let name = fixture(fixtures, source, 20000)?;
    let mut ws = Workspace::open(fixtures.to_path_buf(), trash.to_path_buf())?;
    let files = ws.project_search();
    let (mut open_held, mut open_free) = (Vec::new(), Vec::new());
    let (mut save_held, mut save_free) = (Vec::new(), Vec::new());
    let (mut find_held, mut find_free) = (Vec::new(), Vec::new());
    let query = Query {
        pattern: "fn".into(),
        ..Query::default()
    };
    for _ in 0..RUNS {
        let t = Instant::now();
        let path = files.resolve(&name)?;
        let loaded = files.load_file(path.clone())?;
        open_free.push(ms(t));
        let t = Instant::now();
        ws.opened(&path)?;
        let info = ws.adopt(loaded)?;
        open_held.push(ms(t));
        key(&mut ws, info.id, 0, 0)?;
        let t = Instant::now();
        let ticket = ws.save_begin(info.id, false)?;
        let mut held = ms(t);
        let t = Instant::now();
        let written = ticket.write()?;
        save_free.push(ms(t));
        let t = Instant::now();
        ws.save_end(ticket, written)?;
        held += ms(t);
        save_held.push(held);
        let t = Instant::now();
        let snapshot = ws.snapshot(info.id)?;
        find_held.push(ms(t));
        let t = Instant::now();
        snapshot.find(&query)?;
        find_free.push(ms(t));
        ws.close_file(info.id)?;
    }
    let mut v = stats(&save_free);
    v["file"] = json!(name);
    v["open"] = json!({"with_workspace": stats(&open_held), "without": stats(&open_free)});
    v["save"] = json!({"with_workspace": stats(&save_held), "without": stats(&save_free)});
    v["find"] = json!({"with_workspace": stats(&find_held), "without": stats(&find_free)});
    emit("lock_held_20000", v);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: perf_gate <project> <scratch> [identifier] [fixture source]");
        std::process::exit(2);
    }
    let project = PathBuf::from(&args[0]);
    let scratch = PathBuf::from(&args[1]);
    let pattern = args.get(2).map_or("ChatStore", String::as_str);
    let source = project.join(
        args.get(3)
            .map_or("src/shared/core/runtime/src/linux.rs", String::as_str),
    );
    let result = (|| -> Result<(), Fail> {
        let trash = scratch.join("trash");
        let fixtures = scratch.join("fixtures");
        std::fs::create_dir_all(&trash)?;
        std::fs::create_dir_all(&fixtures)?;
        let trash = trash.canonicalize()?;
        let fixtures = fixtures.canonicalize()?;
        open_tree(&project, &trash)?;
        first_search_result(&project, &trash, pattern)?;
        type_5000(&fixtures, &trash, &source)?;
        highlight_20000(&fixtures, &trash, &source)?;
        highlight_20000_sliced(&fixtures, &trash, &source)?;
        first_search_result_stream(&project, &trash, pattern)?;
        lock_held_20000(&fixtures, &trash, &source)?;
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("perf_gate: {e}");
        std::process::exit(1);
    }
}
