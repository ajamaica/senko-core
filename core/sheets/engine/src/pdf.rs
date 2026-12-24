//! PDF export (`SS_SAVE_AS` with `pdf`, or `{"format":"pdf", …options}`): GridCraft's
//! `file.exportPdf`, which honours each sheet's page setup, run on a scratch copy of the
//! workbook so the options never change the user's sheets or history.
//!
//! Options, all optional (none: every visible sheet with its own page setup, as before R5):
//!
//! - `sheet`: a sheet index; only that sheet. Without it, `sheets` (`all`, the default, or
//!   `active`).
//! - `range`: an A1 range of that sheet (or of the active sheet), only those cells.
//! - `fit`: `page` (each sheet, or the range, on one page) or `width` (all columns on one page
//!   wide, as many pages tall as needed).
//! - `orientation`: `portrait` or `landscape`; `paper`: `Letter`, `Legal`, `A4`, `A3`, `A5`,
//!   `Tabloid`, `Executive`, `Ledger` or `B5`. They replace the sheets' own page setup for this
//!   export only.
//!
//! The answer's metadata carries `pages`, the number of pages GridCraft laid out.
use gridcraft_engine::{DocState, Session, Trust, io};
use gridcraft_model::Workbook;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{Error, Result};

/// `SS_SAVE_AS`'s JSON form for a PDF.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdfOptions {
    pub sheet: Option<usize>,
    pub sheets: Option<String>,
    pub range: Option<String>,
    pub fit: Option<String>,
    pub orientation: Option<String>,
    pub paper: Option<String>,
}

const PAPERS: [&str; 9] = ["Letter", "Legal", "A4", "A3", "A5", "Tabloid", "Executive", "Ledger", "B5"];

impl PdfOptions {
    fn check(&self, wb: &Workbook) -> Result<()> {
        if let Some(i) = self.sheet
            && wb.sheets.get(i).is_none()
        {
            return Err(Error::invalid(format!("There is no sheet {i}.")));
        }
        if self.sheet.is_some() && self.sheets.is_some() {
            return Err(Error::invalid("Send `sheet` or `sheets`, not both."));
        }
        if let Some(s) = self.sheets.as_deref().filter(|s| !matches!(*s, "all" | "active")) {
            return Err(Error::invalid(format!("`sheets` must be all or active, not `{s}`.")));
        }
        if self.range.is_some() && self.sheets.as_deref() == Some("all") {
            return Err(Error::invalid("A `range` exports one sheet: send `sheet` or `sheets: active` with it."));
        }
        if let Some(r) = self.range.as_deref()
            && gridcraft_core::RangeRef::parse(r).is_none()
        {
            return Err(Error::invalid(format!("`range` must be an A1 range, not `{r}`.")));
        }
        if let Some(f) = self.fit.as_deref().filter(|f| !matches!(*f, "page" | "width")) {
            return Err(Error::invalid(format!("`fit` must be page or width, not `{f}`.")));
        }
        if let Some(o) = self.orientation.as_deref().filter(|o| !matches!(*o, "portrait" | "landscape")) {
            return Err(Error::invalid(format!("`orientation` must be portrait or landscape, not `{o}`.")));
        }
        if let Some(p) = self.paper.as_deref().filter(|p| !PAPERS.contains(p)) {
            return Err(Error::invalid(format!("`paper` must be one of {}, not `{p}`.", PAPERS.join(", "))));
        }
        Ok(())
    }
}

/// The PDF and its page count.
pub fn export(wb: &Workbook, name: &str, options: &PdfOptions) -> Result<(Vec<u8>, usize)> {
    options.check(wb)?;
    let copy = wb.clone();
    if let Some(i) = options.sheet {
        copy.set_active_sheet(i);
    }
    let one = options.sheet.is_some() || options.sheets.as_deref() == Some("active") || options.range.is_some();
    let mut session = Session::new();
    session.add_document(DocState::new(copy, None, name.to_string(), Trust::FromFile));
    let targets: Vec<usize> =
        if one { vec![session.doc().map_err(Error::engine)?.wb.active_sheet()] } else { (0..wb.sheets.len()).collect() };
    let mut setup = Map::new();
    if let Some(o) = &options.orientation {
        setup.insert("orientation".into(), json!(o));
    }
    if let Some(p) = &options.paper {
        setup.insert("paper".into(), json!(p));
    }
    if options.fit.as_deref() == Some("width") {
        setup.insert("fitWidth".into(), json!(1));
        setup.insert("fitHeight".into(), json!(0));
        setup.insert("fitToPage".into(), json!(true));
    }
    if !setup.is_empty() {
        for i in targets {
            let mut params = setup.clone();
            params.insert("sheet".into(), json!(i));
            session.execute("pageLayout.pageSetup", Value::Object(params)).map_err(Error::engine)?;
        }
    }
    let mut params = json!({"sheets": if one { "active" } else { "all" }});
    if let Some(r) = &options.range {
        params["range"] = json!(r);
    }
    if options.fit.as_deref() == Some("page") {
        params["fitToPage"] = json!(true);
    }
    let out = session.execute("file.exportPdf", params).map_err(Error::engine)?;
    let pages = out.get("pages").and_then(Value::as_u64).unwrap_or(0) as usize;
    let encoded = out.get("base64").and_then(Value::as_str).ok_or_else(|| Error::engine("GridCraft returned no PDF."))?;
    let bytes = io::base64_decode(encoded).ok_or_else(|| Error::engine("GridCraft returned an unreadable PDF."))?;
    crate::worker::free(session);
    Ok((bytes, pages))
}
