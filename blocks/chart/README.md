# `chart` block (v1)

Model-authored numeric chart. Listed in [../README.md](../README.md) ("Registered fences").
The `weather` and `health` cards reuse the same renderer (`RichChartView` / `RichChart`) with specs
they build in code.

```json
{"title":"Daily steps","kind":"bar",
 "x":{"type":"time","label":"Day"},
 "y":{"label":"Steps","unit":"steps"},
 "series":[{"name":"Steps","points":[["2026-09-25",8012],["2026-09-26",10450]]}]}
```

| Field | Type | Rules |
|---|---|---|
| `title` | string, optional | Trimmed; empty / not a string → omitted; cut to 80 characters. |
| `kind` | string, optional | `line`, `bar`, `area`, `point` (case-insensitive); anything else → `line`. |
| `x.type` | string, optional | `time`, `category`, `number` (case-insensitive). Missing or unknown → inferred (see below). |
| `x.label`, `y.label` | string, optional | Trimmed, cut to 40. |
| `y.unit` | string, optional | Trimmed, cut to 16. |
| `series` | array, required | Objects only. A series with no valid point is dropped. The first 4 remaining series are kept. |
| `series[].name` | string, optional | Trimmed, cut to 40; missing or empty → `Series N` (N = position among kept series). Repeats: see below. |
| `series[].points` | array | Each point is exactly `[x, y]`; `y` must be a finite JSON number (not a string or bool). |

**Text.** "Trimmed" removes Unicode whitespace and newlines from both ends. "Cut to N characters" counts
grapheme clusters on iOS and Unicode code points on Android (identical for text without combining sequences). Truncation happens after trimming and the result is not
re-trimmed, so a cut name may end with whitespace.

A point is an array of exactly two elements `[x, y]`; `x` must be a JSON number or string (null, bool, array or
object `x` makes the element invalid, and it is skipped for inference too).

**x-type inference** (when `x.type` is absent or unknown): take the first element, across all series in document
order, that is an array `[x, y]` with a finite numeric `y`. A number `x` → `number`; a string `x` → `time` if it
parses as a time string (grammar below), else `category`. No such element → `category`.

Point `x` by `x.type`:
- `time`: a string, exactly one of
  - `YYYY-MM-DD` (local midnight in the device's time zone);
  - `YYYY-MM-DDTHH:MM[:SS[.fraction]]` followed by `Z` or `±HH:MM`;
  - the same without an offset (device local time).

  Uppercase `T` and `Z` only, no space separator, ASCII digits, `fraction` is 1–9 digits and is truncated to
  milliseconds. Years 1000–9999; month 1–12; day within the month (leap years honoured); hour ≤ 23; minute ≤ 59;
  second ≤ 59; offset magnitude ≤ 18:00 (minutes ≤ 59). Anything else makes the point invalid. A local time that
  falls inside a DST gap is valid and resolves forward (02:30 in a 02:00→03:00 jump is 03:30; a missing local midnight is the first instant of that day after the gap). A local time that occurs twice (clocks fall back) resolves to the first occurrence.
- `category`: a non-empty string (trimmed, cut to 40).
- `number`: a finite JSON number.
Points of the wrong type are dropped.

Limits: ≤ 4 series, ≤ 500 points in total, `maxBytes` 32768. Cap order: series are taken in document order and
non-object elements are dropped first. Within a series, points are first filtered for validity, then cut to the
remaining budget of the 500 (document order), before any sorting. A series left with 0 points is dropped and does
not use one of the 4 slots; parsing stops once 4 series are kept or the budget is spent.

Series names are compared case-sensitively after trimming and cutting to 40. A repeated name gets the first suffix
` 2`, ` 3`, … that is not already used by an earlier (final) name; the suffix may push the name past 40.
Bigger data must be aggregated or downsampled by the agent. A body that is partial, unparsable, larger
than `maxBytes`, or has no valid series renders as a code block.

## Plotting (both platforms, `ChartPlot`)

- Every x becomes a number: time → days since 1970-01-01T00:00Z (`epoch ms / 86 400 000`); category →
  index in first-appearance order across all series; number → itself. Points are sorted by x per series; the sort is stable (equal x keep document order).
- `step`: categories → 1; fewer than 2 distinct x → 1; else the smallest gap between distinct x values,
  but at least (max − min) / 500.
- Domain: min − step/2 … max + step/2. Time labels show the time of day when step < 0.9 days.
- Max x zoom: domain length / (4 × step), at least 1.
- Selection (scrub): the distinct x nearest the touch, with each series' y at exactly that x.
- Data table: one row per distinct x, one column per series (blank when a series has no point there).
- Formatting (tooltip, data table, axis labels): numbers use the device locale with 0–2 fraction digits; y values
  are followed by `" " + unit` when a unit exists (tooltip and table). Time labels are the abbreviated month and day in the
  device locale (e.g. `Sep 25`, no year), plus hour and minute in the device locale when the x step is < 0.9 days. Category labels are the category text. Tooltip: x label, then one line
  per series at that x (`"<name>: <value>"`; just `"<value>"` for a single series).
- Bars: all series at an x share 80% of the step, side by side in series order, centered on x.
- Axis caption: `"<y label> (<unit>) · <x label>"`, dropping missing parts.

## Card

- Inline: title (one line), chart, legend when > 1 series; not interactive; tapping opens full screen.
- Full screen: title, axis caption, chart with scrub tooltip (x label + each series' value) and pinch
  zoom on the x axis, then the data table.
- Card height (pt / dp): 12 + (22 with a title) + 160 + (20 with > 1 series) + 12.
- Series colors (both platforms): `#3B82F6`, `#F59E0B`, `#10B981`, `#EF4444`.

## Fixtures (`fixtures/`, tested on iOS and Android, parsed in UTC)

| File | Expect |
|---|---|
| `valid.json` | bar, time, 1 series of 3 days; caption `Steps (steps) · Day`; step 1 |
| `multi_series.json` | line, category Q1–Q5, 2 series; `2026` has no Q4, `2025` has no Q5 |
| `number_x.json` | point, x inferred `number`, name `Series 1`, 3 of 4 points kept |
| `wrong_x_type.json` | time; 4 of 15 elements kept (y 1, 4, 6, 7) |
| `limits.json` | title cut to 80, x label to 40, unit to 16, names to 40; 4 of 5 series; points 150/150/150/50 |
| `dup_names.json` | names `A`, `A 2`, `A 2 2`, `a` (3rd is `A 2` and already taken; matching is case-sensitive) |
| `cap_order.json` | number x; series `Invalid` (no valid point) is dropped without using a slot; `Alpha` keeps 300 of 302 elements (2 invalid); `Beta` is cut to its first 200 points (x 0–199); `Gamma` gets no budget and is dropped. Result: `Alpha`, `Beta`, counts 300/200 |
| `partial.txt`, `malformed.json`, `oversize.json` | invalid |
