//! The direction of right-to-left text in the paragraphs Senko writes.
//!
//! WordCraft lays text out from its characters alone, but a saved `.docx` says the direction of
//! each run: WordCraft's writer splits a run that doesn't say it where the direction changes and
//! writes the right-to-left pieces `w:rtl`, with the language of their script, so Word orders them
//! the same way. A paragraph written without that would read back with other runs than it was
//! made with, and so with another id (SPEC A.3). Senko's import therefore marks its paragraphs as
//! the writer would: the same split (the Unicode Bidirectional Algorithm's levels), the same
//! languages.
use std::ops::Range;

use unicode_bidi::{Level, ParagraphBidiInfo};
use wordcraft_doc::{Block, CharProps, Paragraph, StyleSheet};

use super::MAX_DEPTH;

/// The language Word expects for right-to-left text of `c`'s script.
fn script_language(c: char) -> Option<&'static str> {
    match u32::from(c) {
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => Some("he-IL"),
        0x0600..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => Some("ar-SA"),
        0x0700..=0x074F => Some("syr-SY"),
        0x0780..=0x07BF => Some("dv-MV"),
        _ => None,
    }
}

fn text_language(text: &str) -> Option<&'static str> {
    text.chars().find_map(script_language)
}

fn is_rtl_language(tag: &str) -> bool {
    let primary = tag.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
    matches!(primary.as_str(), "he" | "iw" | "yi" | "ar" | "fa" | "ur" | "ps" | "sd" | "ug" | "ckb" | "syr" | "dv" | "ku")
}

/// The right-to-left pieces of the runs that don't say their direction, with the language each
/// takes (`None` when the run, its style or the paragraph's style names one).
fn pieces(styles: &StyleSheet, p: &Paragraph) -> Vec<(Range<usize>, Option<String>)> {
    let level = if styles.resolve_para(&p.props).bidi { Level::rtl() } else { Level::ltr() };
    let info = ParagraphBidiInfo::new(&p.text, Some(level));
    let rtl = |at: usize| info.levels.get(at).is_some_and(|l| l.is_rtl());
    let paragraph_names = styles.para_style_props(p.props.style.as_deref().unwrap_or("Normal")).1.lang_bidi.is_some();
    let paragraph_language = text_language(&p.text);
    let mut out = Vec::new();
    for (range, props) in p.run_ranges() {
        let Some(run) = p.text.get(range.clone()).filter(|_| props.rtl.is_none()) else { continue };
        let named = props.lang_bidi.is_some()
            || paragraph_names
            || props.style.as_deref().is_some_and(|s| styles.chain(s).iter().any(|style| style.chr.lang_bidi.is_some()));
        let mut piece = |r: Range<usize>| {
            let language = if named {
                None
            } else {
                let own = props.lang.clone().filter(|l| is_rtl_language(l));
                own.or_else(|| p.text.get(r.clone()).and_then(text_language).or(paragraph_language).map(str::to_string))
            };
            out.push((r, language));
        };
        let mut start = range.start;
        let mut current: Option<bool> = None;
        for (i, _) in run.char_indices() {
            let at = range.start + i;
            let now = rtl(at);
            if let Some(was) = current
                && was != now
            {
                if was {
                    piece(start..at);
                }
                start = at;
            }
            current = Some(now);
        }
        if current == Some(true) {
            piece(start..range.end);
        }
    }
    out
}

fn direct(c: &mut CharProps, language: Option<&String>) {
    c.rtl.get_or_insert(true);
    if let Some(language) = language
        && c.lang_bidi.is_none()
    {
        c.lang_bidi = Some(language.clone());
    }
}

/// Marks the right-to-left text of a paragraph as WordCraft's writer saves it.
pub fn mark_paragraph(styles: &StyleSheet, p: &mut Paragraph) {
    if !wordcraft_doc::bidi::has_rtl(&p.text) {
        return;
    }
    for (range, language) in pieces(styles, p) {
        let _ = p.format(range.start, range.end, &|c| {
            direct(c, language.as_ref());
            if let Some(change) = c.fmt_change.as_mut() {
                direct(&mut change.old, language.as_ref());
            }
        });
    }
}

fn mark_block(styles: &StyleSheet, block: &mut Block, depth: usize) {
    match block {
        Block::Para(p) => mark_paragraph(styles, p),
        Block::Table(t) if depth < MAX_DEPTH => {
            for cell in t.rows.iter_mut().flat_map(|r| &mut r.cells) {
                for b in &mut cell.blocks {
                    mark_block(styles, std::sync::Arc::make_mut(b), depth + 1);
                }
            }
        }
        Block::Table(_) => {}
    }
}

/// [`mark_paragraph`] for every paragraph of new blocks, table cells included.
pub fn mark(styles: &StyleSheet, blocks: &mut [Block]) {
    for block in blocks {
        mark_block(styles, block, 0);
    }
}
