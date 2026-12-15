//! What a project gets with no language server (Task 4a): `SE_WORD_COMPLETE` (73) and
//! `SE_OUTLINE` (74), from the engine's `fallback`. Each takes the workspace lock only to look
//! the buffer up and copy what it reads (a rope copy shares its storage), then works without
//! it, so typing never waits on one.

use crate::{Failure, HANDLE, locked, lsp::with_project, parse_clone, to_bytes};
use senko_code_engine::fallback;
use senko_code_engine::workspace::{Code, Error, Pos};
use serde::Deserialize;

pub(crate) const WORD_COMPLETE: u32 = 73;
pub(crate) const OUTLINE: u32 = 74;

/// Largest input to either action.
pub(crate) const MAX_FALLBACK_INPUT_BYTES: usize = 16 << 10;
/// Room held for a word completion's answer: 50 words of at most 128 bytes, escaped.
const WORDS_OUTPUT_BYTES: usize = 64 << 10;
/// Room held for an outline's answer: 2,000 symbols with names of at most 128 bytes.
const OUTLINE_OUTPUT_BYTES: usize = 4 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WordRequest {
    buffer: u64,
    revision: u64,
    pos: Pos,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlineRequest {
    buffer: u64,
    revision: u64,
}

/// The engine's id of host buffer `buffer`, under the workspace lock.
fn engine_buffer(open: &crate::Open, buffer: u64) -> Result<u64, Failure> {
    open.buffers
        .get(&buffer)
        .copied()
        .ok_or_else(|| Failure::new(HANDLE, format!("no buffer {buffer}")).with(Code::NoBuffer))
}

/// A stale revision answers `SE_STALE` with the buffer's revision now as the result's.
fn failure(e: Error) -> Failure {
    let actual = match &e {
        Error::Stale { actual, .. } => Some(*actual),
        _ => None,
    };
    let mut failure = Failure::from(e);
    failure.revision = actual;
    failure
}

pub(crate) fn call(action: u32, id: u64, input: &[u8]) -> crate::SeResult {
    match action {
        WORD_COMPLETE => with_project(id, WORDS_OUTPUT_BYTES, |ctx| {
            let r: WordRequest = parse_clone(
                input,
                r#"{"buffer":n,"revision":n,"pos":{"line":n,"col":n}}"#,
            )?;
            let words = {
                let open = locked(&ctx.open)?;
                let buffer = engine_buffer(&open, r.buffer)?;
                open.workspace
                    .word_input(buffer, r.revision, r.pos)
                    .map_err(failure)?
            };
            to_bytes(fallback::word_complete(&words).to_json())
        }),
        _ => with_project(id, OUTLINE_OUTPUT_BYTES, |ctx| {
            let r: OutlineRequest = parse_clone(input, r#"{"buffer":n,"revision":n}"#)?;
            // One outline of a project at a time (4a/5a review m6): each parses afresh and
            // holds a tree of its own.
            let _turn = ctx.outline_turn()?;
            let text = {
                let open = locked(&ctx.open)?;
                let buffer = engine_buffer(&open, r.buffer)?;
                open.workspace
                    .outline_input(buffer, r.revision)
                    .map_err(failure)?
            };
            to_bytes(fallback::outline(&text).to_json())
        }),
    }
}
