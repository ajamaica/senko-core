//! Which fonts a document still needs (D2a, design §7.2): the host feeds Latin, Greek, Cyrillic
//! and the scripts of the user's languages at startup, and the rest on demand. After an open (and
//! after text arrives from elsewhere, a paste or an agent edit) it asks which scripts the document
//! uses that no loaded face covers, feeds fonts for them, and lays out again.
//!
//! Also the host's preferred languages (`WD_SET_LANGUAGES`), which pick the CJK face for Han
//! characters in runs without a language and the language typed East Asian and right-to-left
//! text is marked with (Senko patch 0003).
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use wordcraft_doc::{Document, StoryRef};
use wordcraft_fonts::FontDb;

use crate::{Error, Result};

/// Most characters checked per call (each distinct character is checked once).
pub const MAX_DISTINCT_CHARS: usize = 20_000;
/// Most preferred languages kept.
pub const MAX_LANGUAGES: usize = 32;

/// ISO 15924 code of the script a host feeds fonts for, or `None` for characters every
/// document font covers (ASCII, Latin, symbols) and those of no script (spaces, controls).
/// Kana is `Jpan`, hangul `Kore`, Han and shared CJK punctuation `Hani`.
pub fn script_of(c: char) -> Option<&'static str> {
    use wordcraft_fonts::EastAsian;
    if c.is_ascii() || c.is_whitespace() || c.is_control() {
        return None;
    }
    if wordcraft_fonts::cjk::is_cjk(c) {
        return Some(match EastAsian::of_char(c) {
            Some(EastAsian::Japanese) => "Jpan",
            Some(EastAsian::Korean) => "Kore",
            Some(EastAsian::TraditionalChinese) => "Bopo",
            _ => "Hani",
        });
    }
    let u = c as u32;
    Some(match u {
        0x0370..=0x03FF | 0x1F00..=0x1FFF => "Grek",
        0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => "Cyrl",
        0x0530..=0x058F => "Armn",
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => "Hebr",
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => "Arab",
        0x0700..=0x074F => "Syrc",
        0x0780..=0x07BF => "Thaa",
        0x0900..=0x097F | 0xA8E0..=0xA8FF => "Deva",
        0x0980..=0x09FF => "Beng",
        0x0A00..=0x0A7F => "Guru",
        0x0A80..=0x0AFF => "Gujr",
        0x0B00..=0x0B7F => "Orya",
        0x0B80..=0x0BFF => "Taml",
        0x0C00..=0x0C7F => "Telu",
        0x0C80..=0x0CFF => "Knda",
        0x0D00..=0x0D7F => "Mlym",
        0x0D80..=0x0DFF => "Sinh",
        0x0E00..=0x0E7F => "Thai",
        0x0E80..=0x0EFF => "Laoo",
        0x0F00..=0x0FFF => "Tibt",
        0x1000..=0x109F => "Mymr",
        0x10A0..=0x10FF => "Geor",
        0x1200..=0x139F => "Ethi",
        0x1780..=0x17FF | 0x19E0..=0x19FF => "Khmr",
        // Latin extensions, general punctuation, symbols and the rest: the document's own fonts
        // or the bundled ones normally have them; reported as `Zyyy` when nothing covers them.
        _ => "Zyyy",
    })
}

/// The scripts of `doc`'s text that no face covers (`covered` says whether a loaded face covers
/// a character in a run of a language), with how many distinct characters each misses, and the
/// East Asian and other languages of the runs those characters are in (so the host can pick a
/// Japanese or a Chinese font for `Hani`). A character counts once per East Asian tradition: Han
/// in a Japanese run and in a Chinese run are two needs (review M-2).
/// `{"scripts": [{"script","chars"}], "languages": [...], "checked": n}`.
pub fn needs_with(doc: &Document, covered: &dyn Fn(char, Option<&str>) -> bool) -> Value {
    let mut seen: BTreeSet<(char, u8)> = BTreeSet::new();
    let mut missing: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut languages: BTreeSet<String> = BTreeSet::new();
    let mut stories = vec![StoryRef::Body];
    stories.extend(doc.parts.keys().map(|id| StoryRef::Part(*id)));
    'stories: for story in stories {
        for path in doc.para_paths(story) {
            let Some(para) = doc.para(story, &path) else { continue };
            for (range, props) in para.run_ranges() {
                let Some(text) = para.text.get(range) else { continue };
                let lang = props.lang_ea.as_deref().or(props.lang.as_deref()).or(doc.styles.default_chr.lang_ea.as_deref());
                for c in text.chars() {
                    let Some(script) = script_of(c) else { continue };
                    let tradition = wordcraft_fonts::cjk::tradition_for(c, lang).map_or(0, |t| 1 + t as u8);
                    if !seen.insert((c, tradition)) {
                        continue;
                    }
                    if seen.len() > MAX_DISTINCT_CHARS {
                        break 'stories;
                    }
                    if covered(c, lang) {
                        continue;
                    }
                    *missing.entry(script).or_insert(0) += 1;
                    for tag in [&props.lang_ea, &props.lang, &doc.styles.default_chr.lang_ea].into_iter().flatten() {
                        languages.insert(tag.clone());
                    }
                }
            }
        }
    }
    let scripts: Vec<Value> = missing.into_iter().map(|(script, chars)| json!({"script": script, "chars": chars})).collect();
    json!({"scripts": scripts, "languages": languages.into_iter().collect::<Vec<_>>(), "checked": seen.len().min(MAX_DISTINCT_CHARS)})
}

/// [`needs_with`] against WordCraft's loaded faces. An East Asian character in a run whose tradition
/// (Japanese, Simplified or Traditional Chinese, Korean) has no loaded face made for it counts as
/// missing even when another tradition's face has its glyph, so the host feeds the right font and
/// the language-aware fallback can choose it (review M-2).
pub fn needs(doc: &Document) -> Value {
    let db = FontDb::global();
    needs_with(doc, &|c, lang| match wordcraft_fonts::cjk::tradition_for(c, lang) {
        Some(tradition) => {
            db.fallback_styled_lang(c, u32::MAX, false, false, lang).is_some_and(|face| tradition.rank(&face.family) < tradition.rank(""))
        }
        None => db.fallback_for(c, u32::MAX).is_some(),
    })
}

/// `WD_SET_LANGUAGES`: the host's preferred languages, in order (BCP 47 tags, `["ja-JP","en"]`).
/// Process-wide, like the fonts. -> `{"languages": n}`.
pub fn set_languages(json: &[u8]) -> Result<Value> {
    let tags: Vec<String> = serde_json::from_slice(json).map_err(|e| Error::invalid(format!("Send a JSON array of language tags: {e}")))?;
    let tags: Vec<String> = tags.into_iter().filter(|t| !t.trim().is_empty() && t.len() < 64).take(MAX_LANGUAGES).collect();
    wordcraft_fonts::cjk::set_preferred_languages(&tags);
    Ok(json!({"languages": tags.len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordcraft_doc::props::CharProps;
    use wordcraft_doc::{Paragraph, para_block};

    fn doc(paras: &[(&str, CharProps)]) -> Document {
        let mut d = Document::new();
        d.body = paras.iter().map(|(t, p)| para_block(Paragraph::with_text(t, p.clone()))).collect();
        d
    }

    #[test]
    fn scripts_are_named_by_their_iso_codes() {
        assert_eq!(script_of('a'), None);
        assert_eq!(script_of(' '), None);
        assert_eq!(script_of('語'), Some("Hani"));
        assert_eq!(script_of('か'), Some("Jpan"));
        assert_eq!(script_of('한'), Some("Kore"));
        assert_eq!(script_of('ก'), Some("Thai"));
        assert_eq!(script_of('ع'), Some("Arab"));
        assert_eq!(script_of('ש'), Some("Hebr"));
        assert_eq!(script_of('я'), Some("Cyrl"));
        assert_eq!(script_of('é'), Some("Zyyy"));
    }

    #[test]
    fn only_uncovered_scripts_are_reported_with_their_languages() {
        let ja = CharProps { lang_ea: Some("ja-JP".into()), ..Default::default() };
        let d = doc(&[("Hello 日本語です", ja), ("สวัสดี", CharProps::default()), ("Привет", CharProps::default())]);
        // Everything but Han, kana and Thai is covered.
        let covered = |c: char, _: Option<&str>| !(wordcraft_fonts::cjk::is_cjk(c) || ('\u{0E00}'..='\u{0E7F}').contains(&c));
        let out = needs_with(&d, &covered);
        let scripts: Vec<(String, u64)> = out["scripts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["script"].as_str().unwrap().to_string(), s["chars"].as_u64().unwrap()))
            .collect();
        assert_eq!(scripts, vec![("Hani".into(), 3), ("Jpan".into(), 2), ("Thai".into(), 5)]);
        assert_eq!(out["languages"], json!(["ja-JP"]));
        // A document whose scripts are all covered needs nothing.
        assert_eq!(needs_with(&d, &|_, _| true)["scripts"], json!([]));
    }

    /// Review M-2: Han in a Japanese run and in a Chinese run are two needs, each with its run's language, so a host
    /// with only one tradition's face still feeds the other's.
    #[test]
    fn han_counts_once_per_tradition() {
        let ja = CharProps { lang_ea: Some("ja-JP".into()), ..Default::default() };
        let zh = CharProps { lang_ea: Some("zh-CN".into()), ..Default::default() };
        let d = doc(&[("日本", ja), ("日本", zh)]);
        // Only the Japanese run's Han is covered (a Japanese face is loaded, no Chinese one).
        let covered = |_: char, lang: Option<&str>| lang.is_some_and(|l| l.starts_with("ja"));
        let out = needs_with(&d, &covered);
        assert_eq!(out["scripts"], json!([{"script": "Hani", "chars": 2}]));
        assert_eq!(out["languages"], json!(["zh-CN"]));
        assert_eq!(out["checked"], 4);
    }

    #[test]
    fn languages_are_a_json_array_of_tags() {
        assert_eq!(set_languages(br#"["ja-JP","en-US",""]"#).unwrap()["languages"], 2);
        assert_eq!(wordcraft_fonts::cjk::preferred_east_asian_tag().as_deref(), Some("ja-JP"));
        assert!(set_languages(b"{}").is_err());
        assert_eq!(set_languages(b"[]").unwrap()["languages"], 0);
    }
}
