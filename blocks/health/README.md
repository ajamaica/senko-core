# `health` block contract (v1)

Current availability: iOS only. Android Health Connect access, its command and
its dashboard renderer were removed on 2026-10-26. Android-specific rules below
are retained as historical contract documentation, not a supported integration.

Native, read-only data block. Produced by `apple-healthkit dashboard --block [--days N]` (iOS) and
`android-health dashboard --block [--days N]` (Android) as the `health_block` field of the command
output; the model pastes it verbatim. The card never writes health data.
Listed in [../README.md](../README.md) ("Registered fences").
Parsing follows the shared rules of the [weather contract](../weather/README.md) (top-level
strictness, numbers, dropping, text trimming and cutting), the [agenda contract](../agenda/README.md)
("Parsing rules", `Date value`, `Order and caps`) and the [chart contract](../chart/README.md) (`time`
grammar, DST handling). This file states only what differs and every per-field rule, so a parser written
from it alone behaves identically on iOS and Android.

```json
{"v":1,"range":{"start":"2026-09-25T00:00:00-06:00","end":"2026-10-01T23:59:59-06:00"},
 "metrics":[{"key":"steps","total":61234,"series":[["2026-09-25",8012],["2026-09-26",10450]]},
            {"key":"resting_heart_rate","latest":58,"series":[["2026-09-30",59],["2026-10-01",58]]}],
 "rings":{"move":[420,600],"exercise":[24,30],"stand":[9,12]}}
```

## Parsing rules

**Top level.** The body must be one complete JSON object: no trailing text, and a partial, unparsable,
non-object or longer-than-`maxBytes` body renders as a code block. `maxBytes` is 32768 UTF-8 bytes of
the body; exactly 32768 is accepted, 32769 is not (the parser enforces it, as for weather and agenda).
Leading and trailing JSON whitespace is allowed. Unknown keys are ignored at every level.
`v` is **required** (unlike agenda): a JSON number equal to `1` (`1`, `1.0`, `1e0`). Missing, `null`,
a string, a boolean, `2`, `0`, `1.5` or an array make the block invalid. Booleans are not numbers (iOS
`NSNumber` must check explicitly). A *number* is a finite JSON number; text is never coerced.

**Dropping** has the weather meaning: *absent* = the field is discarded, the object kept; *dropped* =
the whole element is discarded. A field of the wrong type, `null` or missing is missing. Out-of-range or
invalid optional values are absent, never clamped. Array elements of the wrong type are dropped; a field
that must be an array or object but is not is treated as empty / absent.

**Order and caps.** Elements are processed in document order, never sorted or de-duplicated (a day may
repeat in a series). Each element is validated first and only then are the caps applied: the first 31
*valid* series points and the first 8 *valid, distinct-key* metrics are kept, so an invalid element never
uses a cap slot.

| Field | Type | Rules |
|---|---|---|
| `v` | number | See above. |
| `range` | object | Optional; any other type → both ends absent. |
| `range.start` / `range.end` | string | Optional. Text rule of the weather contract: trim Unicode `White_Space` from both ends, empty → absent, cut to 40 (graphemes iOS / code points Android), no re-trim (a cut text may end with whitespace). Otherwise kept as written, not validated; only its first 10 bytes matter to `days` (below). Non-strings → absent. |
| `metrics` | array | **Required**, must be an array; not an array → code block. Non-object elements are dropped. |
| `metrics[].key` | string | **Required**: one of the keys below, matched exactly (case-sensitive, no trimming); else dropped. |
| `metrics[].total` | number | Read only for cumulative keys (others: ignored, as if absent). Must be in the key's *total range*; else absent. Then rounded. |
| `metrics[].latest` | number | Read only for non-cumulative keys (cumulative keys: ignored). Must be in the key's *value range*; else absent. Then rounded. |
| `metrics[].series` | array | Optional; not an array → empty. Elements are pairs (below). |
| `rings` | object | Optional; any other type (including an array) → no rings. `move`, `exercise`, `stand` as below. |

A metric with no `total`, no `latest` and no valid point after the rules above is dropped. A repeated key
is dropped when an earlier metric with that key survived (so the first *valid* one wins; an invalid first
duplicate does not block a later valid one). Metrics keep document order (not the table order). **Renderable:**
no surviving metric → code block (rings alone are not enough).

**Series pair** `[day, value]`: a JSON array of exactly two elements (any other length or type is
dropped); `day` a string that is a strict day (below); `value` a number in the key's value range, then
rounded. Anything else drops the pair.

**Day.** Exactly `YYYY-MM-DD`: ASCII digits only, years 1000–9999, a real calendar day (leap years;
`2026-02-30` invalid), nothing before or after (no whitespace, no time part, no `Z`). A day is a zone-less
calendar date. Pinned by `fixtures/day_cases.json`. Its instant (for charts) is the first instant of that
local day in the device's time zone: local midnight, or, when the zone skips that midnight, the first
instant after the gap (`fixtures/chart_days.json`, same rule as a date-only agenda value).

**Value ranges** (inclusive; checked on the number as written, **before** rounding; out of range is never
clamped):

| Key | Value range (`latest` and points) | Total range (`total`) |
|---|---|---|
| `steps` | 0 – 200000 | 0 – 6200000 |
| `active_energy` | 0 – 20000 | 0 – 620000 |
| `exercise_minutes` | 0 – 1440 | 0 – 44640 |
| `sleep_hours` | 0 – 24 | (not cumulative) |
| `resting_heart_rate`, `heart_rate` | 0 – 300 | (not cumulative) |
| `hrv` | 0 – 1000 | (not cumulative) |
| `weight` | 0 – 700 | (not cumulative) |

**Rounding.** To the key's decimals (table below), half away from zero (all kept values are ≥ 0, so
this equals round-half-up). `23.96` hours is in range and becomes `24.0`; `24.04` is out of range.

**Rings.** Each of `move`, `exercise`, `stand` is a JSON array of exactly two numbers `[value, goal]`,
each in 0 – 1000000, rounded to whole numbers; otherwise that ring is absent. `progress` = `value / goal`
when `goal > 0`, else `0` (not clamped; the card clamps for drawing). No valid ring → no rings. Rings are
produced by iOS only but parsed on both platforms.

**Derived values** (both platforms, from the parsed block):
- `headline` of a metric (the tile value): cumulative key → `total`, else the sum of its series values
  when it has points, else none; other keys → `latest`, else the value of its last series point (document
  order), else none.
- `days`: when `range.start` and `range.end` both survive, both begin (first 10 UTF-8 bytes) with a strict
  day, and the end day is not before the start day → the number of calendar days between those two days
  plus 1 (offsets and times are ignored: the day is read as written), clamped to 1–31. Otherwise the
  longest surviving series length (at most 31) when it is > 0, else 7.
- `refreshPrompt`: `Refresh my health dashboard for the last N days.`, or `… for the last 1 day.` when
  `days` is 1. Not localized (it is a prompt for the model).

## Metric keys

| Key | Unit | Field | Decimals | iOS source | Android source |
|---|---|---|---|---|---|
| `steps` | count | `total` | 0 | StepCount daily sum | `StepsRecord.COUNT_TOTAL` per day |
| `active_energy` | kcal | `total` | 0 | ActiveEnergyBurned daily sum | — |
| `exercise_minutes` | min | `total` | 0 | AppleExerciseTime daily sum | `ExerciseSessionRecord.EXERCISE_DURATION_TOTAL` per day |
| `sleep_hours` | h | `latest` | 1 | asleep sleep-analysis samples, overlaps across sources merged | stage-based read of `SleepSessionRecord` (asleep stages merged across sources, 18:00–18:00 window), not `SLEEP_DURATION_TOTAL` |
| `resting_heart_rate` | bpm | `latest` | 0 | RestingHeartRate daily average; latest sample | — |
| `heart_rate` | bpm | `latest` | 0 | HeartRate daily average; latest sample | `HeartRateRecord.BPM_AVG` per day; latest = last day's average |
| `hrv` | ms | `latest` | 0 | HeartRateVariabilitySDNN daily average; latest sample | — |
| `weight` | kg | `latest` | 1 | BodyMass daily average; latest sample | — |

Emitters write metrics in this table's order. Day D is local midnight to midnight, except sleep: the
sleep of day D is asleep time between 18:00 on D−1 and 18:00 on D (the night ending that morning
plus daytime naps), on both platforms. Chart axis unit: the Unit column, except `steps` → `steps`.

## Command output

`dashboard` (both platforms) returns `{days, range: {start, end}, metrics, rings?, omitted, health_block?}`:
- `metrics` / `rings`: the same JSON as inside the block.
- `range.start` / `range.end`: ISO 8601 date-times with the device offset (`yyyy-MM-dd'T'HH:mm:ssXXX`,
  `Z` for UTC): local midnight of the first day / last second of the last day.
- `omitted`: `[{key, reason}]` for every platform metric not in the block. `reason`: `permission_denied`
  (Android: permission not granted or revoked), `no_data` (no samples in range; on iOS this also covers
  read access turned off, because HealthKit does not reveal read denials), `read_failed` (store locked,
  timeout).
- `health_block`: only with `--block`; a ```` ```health ```` fenced block, or `""` when no metric has data.
- `--days`: whole number 1–31, default 7; anything else is an invalid-argument error.

## Rendering

- `maxBytes` 32768.
- Inline (fixed height): the first 4 metrics as tiles (`headline`), plus the rings row on iOS when `rings`
  is present; footer "Last N days" and "↻ Refresh".
- Full screen: rings (iOS), then one chart per metric that has points (bar for cumulative keys, line
  for the others; x = day instant, y = the key's chart unit, series name = key). Metrics without points
  show their value only.
- "↻ Refresh" sends `refreshPrompt` with `sendPrompt`.

## Fixtures (`fixtures/`, tested on iOS and Android)

| File | Expect |
|---|---|
| `valid.json` | metrics `steps`, `active_energy`, `sleep_hours`, `resting_heart_rate`, `weight` (series counts 7, 7, 2, 2, 0); range as written; steps total 61234, first point (2026-09-25, 8012); sleep latest 7.5; weight latest 72.4 (headline 72.4); rings move [420, 600] (progress 0.7), exercise [24, 30], stand [9, 12]; days 7, prompt "… last 7 days." |
| `at_limit.json` | exactly 32768 bytes, valid (1 steps metric, 1 point, unknown `pad` key) |
| `oversize.json` | > 32768 bytes → code block |
| `limits.json` | 3 invalid pairs then 40 valid ones (values 1–40): exactly 31 points kept, values 1–31, days 31 |
| `future_version.json`, `malformed.json`, `partial.txt` | invalid (code block) |

Table-driven:

| File | Shape |
|---|---|
| `cases.json` | `cases`: `{name, block, valid, …}`. The block is passed through a JSON library, so it pins *values*, not text forms. For valid cases: `metrics` (keys in order), `series_counts`, and when present `totals` / `latests` / `headlines` (per metric, `null` = absent), `series_values` (per metric), `rings` (names of surviving rings, in the order move, exercise, stand), `ring_values`, `ring_progress`, `range` (`[start, end]` text, `null` = absent), `days` |
| `top_level.json` | `cases`: `[body, renderable]`: raw body text; `v` forms, trailing text, whitespace, `metrics` shapes |
| `day_cases.json` | `cases`: `[input, valid]` for the strict day grammar |
| `chart_days.json` | `cases`: `{zone, day, epoch_ms}`: the chart x of a day in a device zone (includes a skipped-midnight day) |
