//! `edit.fillSeries` bounds, checked before GridCraft runs (`fill::series`). GridCraft walks a
//! `weekday` series one day at a time, so a huge step (`1e20` is `i64::MAX` days) never ends, and
//! a walk past the last date (31 December 9999) or before the first never ends either: no day
//! there counts as a weekday. A `growth` series can overflow to infinity. Senko replays the
//! series' arithmetic first, without writing anything, and refuses with `invalid` and a
//! `reason`:
//!
//! - `series_too_long`: the range holds more than [`MAX_SERIES_CELLS`] cells (one full column),
//!   or the weekday walk would take more than [`MAX_WEEKDAY_DAYS`] days in all;
//! - `series_out_of_range`: a value would pass Excel's largest number (±9.99999999999999E+307),
//!   or a weekday series would leave Excel's dates.
//!
//! What the check can't resolve (a bad range or sheet) is left to GridCraft, which refuses it.
use gridcraft_core::date::datetime_from_serial;
use gridcraft_core::{CellRef, RangeRef};
use gridcraft_model::Workbook;
use serde_json::Value;

use crate::{Error, Reason, Result};

/// The most cells one series may fill: a full column (1,048,576 rows).
pub const MAX_SERIES_CELLS: u64 = 1 << 20;
/// The most days a weekday series may walk, over every lane.
pub const MAX_WEEKDAY_DAYS: u64 = 4_000_000;
/// Excel's largest number.
const MAX_NUMBER: f64 = 9.999_999_999_999_99e307;

fn refuse(detail: &'static str, message: &str) -> Error {
    let mut error = Error::invalid(message).because(Reason::Series);
    error.detail = Some(detail);
    error
}

fn too_long() -> Error {
    refuse("series_too_long", "This series is too long for Senko to fill. Fill a smaller range, or use a smaller step.")
}

fn out_of_range() -> Error {
    refuse("series_out_of_range", "This series goes past the numbers or dates Excel can hold. Use a smaller step or add a stop value.")
}

/// The sheet and range GridCraft's `edit.fillSeries` would use: `sheet` (an index or a name),
/// else a `Sheet!` prefix on `range` or `cell`, else the active sheet; the first range of
/// `range` or `cell`, else `selection`.
fn target(wb: &Workbook, params: &Value, selection: Option<RangeRef>) -> Option<(usize, RangeRef)> {
    let text = params.get("range").or_else(|| params.get("cell")).and_then(Value::as_str);
    let (prefix, body) = match text.map(|t| t.rsplit_once('!')) {
        Some(Some((sheet, body))) => (Some(sheet.trim_matches('\'').replace("''", "'")), Some(body)),
        Some(None) => (None, text),
        None => (None, None),
    };
    let sheet = match params.get("sheet") {
        Some(Value::Number(n)) => usize::try_from(n.as_u64()?).ok().filter(|i| *i < wb.sheets.len())?,
        Some(Value::String(name)) => wb.sheet_index(name)?,
        _ => match prefix {
            Some(name) => wb.sheet_index(&name)?,
            None => wb.active_sheet(),
        },
    };
    let range = match body {
        Some(body) => RangeRef::parse(body.split(',').next()?)?,
        None => selection.unwrap_or_default(),
    };
    Some((sheet, range))
}

/// Refuses a `edit.fillSeries` that would hang or overflow; any other command passes.
pub fn check(wb: &Workbook, id: &str, params: &Value, selection: Option<RangeRef>) -> Result<()> {
    if id != "edit.fillSeries" {
        return Ok(());
    }
    let Some((sheet, r)) = target(wb, params, selection) else { return Ok(()) };
    if r.count() > MAX_SERIES_CELLS {
        return Err(too_long());
    }
    let Some(sh) = wb.sheet(sheet) else { return Ok(()) };
    let rows = params.get("direction").and_then(Value::as_str).map_or(r.width() > r.height(), |d| d == "rows");
    let kind = params.get("type").and_then(Value::as_str).unwrap_or("linear");
    let step = params.get("step").and_then(Value::as_f64).unwrap_or(1.0);
    let stop = params.get("stop").and_then(Value::as_f64);
    let unit = params.get("dateUnit").and_then(Value::as_str).unwrap_or("day");
    let sys = wb.date_system;
    let (lanes, len) = if rows { (r.start.row..=r.end.row, r.width()) } else { (r.start.col..=r.end.col, r.height()) };
    let mut walked: u64 = 0;
    for lane in lanes {
        let first = if rows { CellRef::new(lane, r.start.col) } else { CellRef::new(r.start.row, lane) };
        let Some(mut v) = sh.value(first).as_f64() else { continue };
        for _ in 1..len {
            let date = kind == "date" && datetime_from_serial(sys, v).is_some();
            v = match (kind, unit) {
                ("growth", _) => v * step,
                // GridCraft adds months to the first date and keeps the date when it can't: the
                // value stays a date.
                ("date", "month" | "year") if date => v,
                ("date", "weekday") if date => {
                    let days = step.abs();
                    // Each weekday is at least one day on, and at most three.
                    if days * 3.0 > MAX_WEEKDAY_DAYS.saturating_sub(walked) as f64 {
                        return Err(too_long());
                    }
                    let mut n = v;
                    let mut left = days as i64;
                    while left > 0 {
                        n += step.signum();
                        walked += 1;
                        match datetime_from_serial(sys, n) {
                            None => return Err(out_of_range()),
                            Some(d) if d.weekday != 0 && d.weekday != 6 => left -= 1,
                            Some(_) => {}
                        }
                    }
                    n
                }
                _ => v + step,
            };
            if let Some(s) = stop
                && ((step >= 0.0 && v > s) || (step < 0.0 && v < s))
            {
                break;
            }
            if !v.is_finite() || v.abs() > MAX_NUMBER {
                return Err(out_of_range());
            }
        }
    }
    Ok(())
}
