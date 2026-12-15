//! Measures WordCraft through `senko-docs-engine` the way `WD_OPEN`, `WD_PAGE` and `WD_SAVE_AS`
//! run it. D1a's limits and D1c's quality report (`docs/design/docs-wordcraft/quality-report.md`)
//! come from this tool; `scripts/quality_report.py` runs it over every file.
//!
//!     measure <file> [stage] [password]        one stage, for `/usr/bin/time -l` (peak memory)
//!     measure <file> audit [password]          one JSON line: package, text and timings
//!     measure <file> encrypt <password> <out>  writes an encrypted copy to measure
//!     measure <file> roundtrip <out> [password] writes what WordCraft saves after opening it, in
//!                                              the format of `<out>`'s extension (.docx, .pdf, ...)
//!     measure generate <dir>                   writes the generated documents (documents.rs)
//!
//! Stages, each in a fresh process so the peak memory `/usr/bin/time -l` reports is that stage's:
//! - `base`: reads the file and stops (the process's own footprint);
//! - `open`: the open checks and WordCraft's reader;
//! - `pages`: also lays out every page;
//! - `display`: also builds page 1's display list;
//! - `raster`: also draws a 1,000 x 1,000 pixel raster of page 1 (500 x 500 points at scale 2);
//! - `layout`: the same as `raster` (D1a's name for it);
//! - `save`: D1a's stage, unchanged: everything `raster` does, then a `.docx` save;
//! - `docx`, `pdf`, `md`, `odt`, `rtf`, `html`, `txt`: open, lay out every page, then save in
//!   that format (no display list or raster first).
//!
//! D1a's stages (`open`, `layout`, `save`) do the same work as before. Their printed lines
//! changed: the layout is now timed alone (`pages`), and D1a's `layout` line (layout plus the
//! display list) is now the `display` line (the display list alone).
//!
//! `audit` opens the file 5 times in one process and times each step on the newly opened document
//! (the first run is cold, the others reuse the fonts loaded by the first), then compares the package before and after an open and `.docx` save, and the text
//! after one and two round trips (`audit.rs`).
mod audit;
mod documents;

use std::time::Instant;

use senko_docs_engine::{DocsDocument, ErrorCode, PageOutput, PageRequest};

pub const RASTER: &str = r#"{"page": 0, "raster": {"x": 0, "y": 0, "width": 500, "height": 500, "scale": 2}}"#;

/// Lays out every page and nothing else: the page request fails after the layout is built
/// (no page has this index), so no display list is made. Without a raster, the only `invalid`
/// answer `page` gives is that missing page; a failed layout is `engine`.
pub fn layout_every_page(document: &mut DocsDocument) -> Result<(), String> {
    match document.page(&PageRequest { page: usize::MAX, raster: None }) {
        Err(e) if e.code == ErrorCode::Invalid => Ok(()),
        Err(e) => Err(e.message),
        Ok(_) => Err("a page past the end".into()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let usage = "usage: measure <file> [stage|audit] [password] | measure generate <dir>";
    let path = args.get(1).ok_or(usage)?;
    if path == "generate" {
        return documents::write_all(std::path::Path::new(args.get(2).ok_or(usage)?));
    }
    let stage = args.get(2).map(String::as_str).unwrap_or("save");
    let bytes = std::fs::read(path)?;
    let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).ok_or("name")?;
    let password = args.get(3).map(String::as_str);
    match stage {
        "encrypt" => {
            let (password, out) = (password.ok_or("password")?, args.get(4).ok_or("out")?);
            std::fs::write(out, wordcraft_docx::encrypt(&bytes, password)?)?;
            return Ok(());
        }
        "roundtrip" => {
            let out = args.get(3).ok_or("out")?;
            let mut document =
                DocsDocument::open(name, &bytes, args.get(4).map(String::as_str)).map_err(|e| format!("{:?}: {}", e.code, e.message))?;
            let format = senko_docs_engine::policy::extension(out);
            std::fs::write(out, document.save_as(&format).map_err(|e| e.message)?.bytes)?;
            return Ok(());
        }
        "audit" => {
            println!("{}", audit::audit(name, &bytes, password));
            return Ok(());
        }
        "base" => {
            println!("read {} bytes", bytes.len());
            return Ok(());
        }
        "open" | "pages" | "display" | "raster" | "layout" | "save" => {}
        other if senko_docs_engine::document::SAVE_FORMATS.contains(&other) => {}
        other => return Err(format!("unknown stage '{other}'. {usage}").into()),
    }
    if name.ends_with(".docx") && password.is_none() {
        let counts = senko_docs_engine::policy::package_counts(&bytes, false).map_err(|e| e.message)?;
        println!(
            "markup {} elements, {} bytes of text, {} paragraphs, {} runs, {} cells, {} units",
            counts.elements,
            counts.text,
            counts.paragraphs,
            counts.runs,
            counts.cells,
            counts.units()
        );
    }
    let start = Instant::now();
    let mut document = DocsDocument::open(name, &bytes, password).map_err(|e| format!("{:?}: {}", e.code, e.message))?;
    drop(bytes);
    println!("open {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
    if stage == "open" {
        return Ok(());
    }
    // MEASURE_PROOFING=off lays out without spelling and grammar marks (Check Spelling as You
    // Type off), to tell their cost apart.
    if std::env::var("MEASURE_PROOFING").is_ok_and(|v| v == "off") {
        document.run(1, "review.proofing", serde_json::json!({})).map_err(|e| e.message)?;
    }
    let start = Instant::now();
    layout_every_page(&mut document)?;
    println!("pages {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
    if senko_docs_engine::document::SAVE_FORMATS.contains(&stage) {
        return save(&mut document, stage);
    }
    if stage == "pages" {
        return Ok(());
    }
    let start = Instant::now();
    let PageOutput::Display(list) = document.page(&PageRequest { page: 0, raster: None }).map_err(|e| e.message)? else {
        return Err("no list".into());
    };
    println!("display {:.0} ms, {} pages", start.elapsed().as_secs_f64() * 1000.0, list["pages"]);
    if stage == "display" {
        return Ok(());
    }
    let start = Instant::now();
    document.page(&serde_json::from_str(RASTER)?).map_err(|e| e.message)?;
    println!("raster {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
    if stage == "save" {
        return save(&mut document, "docx");
    }
    Ok(())
}

fn save(document: &mut DocsDocument, format: &str) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let saved = document.save_as(format).map_err(|e| e.message)?;
    println!("save {format} {:.0} ms, {} bytes", start.elapsed().as_secs_f64() * 1000.0, saved.bytes.len());
    Ok(())
}
