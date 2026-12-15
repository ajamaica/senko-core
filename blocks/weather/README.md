# Senko `weather` block contract (v1)

Native data card. Produced by `apple-weather report --block [--lat L --lng N] [--label NAME]`
(iOS) and `android-weather report --block [--lat L --lon N] [--label NAME]` (Android) as the
`weather_block` field of the report output: a complete fenced block ready to paste verbatim.
`weather_block` is `""` when no block could be built. `--block` only affects `report`.
Without coordinates both commands use the device location (Android since v1 of this block,
through the same `android-location current` flow as `android-maps`).
Listed in [../README.md](../README.md) ("Registered fences").

```json
{"v":1,"location":{"name":"Mexico City","lat":19.43,"lon":-99.13},
 "current":{"time":"2026-10-01T09:00:00-06:00","condition":"partly_cloudy",
            "temp_c":18.2,"feels_c":17.5,"humidity":0.62,"wind_kmh":9.0,
            "wind_deg":120,"uv":4,"is_day":true},
 "hourly":[{"time":"2026-10-01T10:00:00-06:00","temp_c":19.0,"precip_chance":0.1,"condition":"partly_cloudy"}],
 "daily":[{"date":"2026-10-01","high_c":23.0,"low_c":12.0,"precip_chance":0.4,
           "condition":"rain","sunrise":"2026-10-01T06:58:00-06:00","sunset":"2026-10-01T18:55:00-06:00"}],
 "alerts":[{"summary":"Heavy rain warning","severity":"moderate"}]}
```

## Parsing rules

Parsers are lenient per element and strict at the top. Every rule below applies identically on iOS
and Android.

**Top level.** The body must be one complete JSON object (no trailing text; a body that is partial,
unparsable, not an object, or longer than `maxBytes` renders as a code block). `maxBytes` is 16384
UTF-8 bytes of the body; exactly 16384 is accepted, 16385 is not. Unknown keys are ignored at every
level. `v` must be a JSON number equal to `1` (`1` and `1.0` are accepted; strings, booleans, null,
missing, `0`, `1.5`, `2` and any other value make the block invalid). Booleans are not numbers:
platforms whose JSON API merges them (iOS `NSNumber`) must check for booleans explicitly.

**Renderable.** After all element validation below, the block is renderable only when `current`
survived or at least one `daily` entry survived. Otherwise the whole body renders as a code block
(`hourly` or `alerts` alone, or `location` alone, are not enough).

**Types.** A number is a JSON number (strings are not coerced; booleans are not numbers) that is
finite. A bool is a JSON boolean. A field of the wrong type, `null`, or a missing field is treated
as missing. `location`, `current` and every array element must be JSON objects; an array field that is
not an array is treated as an empty array; array elements that are not objects are dropped.

**Dropping.** The words below are exact: *absent* means the field is dropped but its object kept;
*dropped* means the whole element is discarded. A required field that is missing or invalid drops the
element. An optional field that is missing or invalid (wrong type, out of range, bad date-time) is
absent. Out-of-range values are never clamped.

**Text.** "Trimmed" removes Unicode `White_Space` characters (including NBSP U+00A0, U+2003, U+3000
and newlines) from both ends. A trimmed string that is empty is missing. "Cut to N characters" counts
grapheme clusters on iOS and Unicode code points on Android (identical for text without combining
sequences; never cut inside a code point or a surrogate pair). Truncation happens after trimming and the
result is not re-trimmed, so a cut text may end with whitespace. Non-string text is missing; text is
never coerced.

**Date-time** (`current.time`, `hourly[].time`, `sunrise`, `sunset`): a string using exactly the `time`
grammar of the chart contract ([../chart/README.md](../chart/README.md), "Point `x` by `x.type`", `time`
bullet) with one difference: the date-only form `YYYY-MM-DD` is **not** a date-time here. That is:
`YYYY-MM-DDTHH:MM[:SS[.fraction]]` followed by `Z` or `±HH:MM`, or the same without an offset (device
local time). Uppercase `T` and `Z` only, ASCII digits only, no spaces anywhere, `fraction` 1–9 digits
(truncated to milliseconds, only after seconds), years 1000–9999, real calendar day (leap years
honoured), hour ≤ 23, minute ≤ 59, second ≤ 59 (no leap second), offset magnitude ≤ 18:00 with
minutes ≤ 59. The offset is `±HH:MM` with the colon. The instant is what matters; the card shows it in
the device's time zone.

**Date** (`daily[].date`): exactly `YYYY-MM-DD`, ASCII digits, years 1000–9999, a real calendar day. It
is a calendar date with no time zone: it is displayed as that day, never shifted. Producers write the
forecast location's calendar day, not the device's: Android asks Open-Meteo with `timezone=auto`; iOS
formats WeatherKit's day start (the location's midnight) plus 12 h in the location's zone (the device
zone for the device location, else the reverse-geocoded placemark's zone, else one estimated from the
longitude), since WeatherKit's metadata carries no time zone.

**Numeric ranges.** Ranges are inclusive and checked on the value as written, before any rounding.

| Field | Type | Rule |
|---|---|---|
| `v` | number | required, must be `1`; anything else → code block |
| `location` | object | optional; absent when neither `name` nor the `lat`/`lon` pair is kept |
| `location.name` | string | trimmed, empty → absent, cut to 80 characters. From `--label`, else reverse geocoding, else absent |
| `location.lat` / `lon` | number | kept only as a pair: both numbers, lat ∈ [-90, 90], lon ∈ [-180, 180]; if either is missing or out of range both are absent. Producers round to 2 decimals |
| `current` | object | optional; the whole object is dropped when `temp_c` is not a number in range |
| `current.time` | date-time | optional; invalid → absent |
| `current.condition` | enum | see below; missing/invalid → `unknown` |
| `current.temp_c`, `feels_c` | number | [-100, 100] °C. `temp_c` required for `current`; `feels_c` out of range → absent |
| `current.humidity` | number | fraction [0, 1]; out of range → absent |
| `current.wind_kmh` | number | [0, 500] km/h; out of range → absent |
| `current.wind_deg` | number | [0, 360] checked as written (direction the wind comes from), then rounded half away from zero to an int, 360 → 0. `359.5` → 0; `360.5` and `-5` → absent |
| `current.uv` | number | [0, 20] checked as written, then rounded half away from zero to an int. `19.5` → 20; `20.5` → absent |
| `current.is_day` | bool | optional; non-boolean → absent |
| `hourly[]` | array | element drop rules below |
| `hourly[].time` | date-time | **required**; invalid → element dropped |
| `hourly[].temp_c` | number | **required**, [-100, 100]; else element dropped |
| `hourly[].precip_chance` | number | fraction [0, 1]; out of range → absent |
| `hourly[].condition` | enum | missing/invalid → `unknown` |
| `daily[]` | array | element drop rules below |
| `daily[].date` | date | **required**; invalid → element dropped |
| `daily[].high_c`, `low_c` | number | **both required**, each [-100, 100], and `high_c ≥ low_c`; else element dropped |
| `daily[].precip_chance` | number | fraction [0, 1]; out of range → absent |
| `daily[].condition` | enum | missing/invalid → `unknown` |
| `daily[].sunrise`, `sunset` | date-time | optional; invalid → absent (no ordering check) |
| `alerts[].summary` | string | **required**: trimmed, non-empty, cut to 200 characters; else element dropped |
| `alerts[].severity` | enum | `minor`, `moderate`, `severe`, `extreme`, `unknown`; anything else (wrong case, non-string, missing) → `unknown` |

**Caps and order.** Arrays are processed in document order and are never sorted or de-duplicated.
Non-object elements are dropped first, then each remaining element is validated (required fields), and
only then is the cap applied to the valid elements: the first 24 valid `hourly`, first 10 valid `daily`,
first 5 valid `alerts` are kept. An invalid element therefore never uses a cap slot.

Numbers are never rounded by the parser except `wind_deg` and `uv` as stated above. Producers (not
parsers) write date-times as `yyyy-MM-dd'T'HH:mm:ss±HH:MM` in the **device's** time zone (`Z` for UTC),
round temperatures and wind to 1 decimal and fractions to 2, and start `hourly` at the hour containing
`current.time` (entries with `time > current.time - 1h`). Open-Meteo (Android) has no alerts, so
Android always emits `"alerts":[]`.

## `condition`

`clear`, `mostly_clear`, `partly_cloudy`, `cloudy`, `fog`, `drizzle`, `rain`, `heavy_rain`,
`sleet`, `snow`, `hail`, `thunderstorm`, `windy`, `unknown`.

In a block, `condition` is matched exactly and case-sensitively, with no trimming: `"Rain"`, `"RAIN"`,
`"rain "`, numbers and `null` are all `unknown`. The sources below map to it in the producers:

| Source | Mapping (anything else → `unknown`) |
|---|---|
| WMO code (Android, Open-Meteo `weather_code`) | 0 clear; 1 mostly_clear; 2 partly_cloudy; 3 cloudy; 45, 48 fog; 51–57 drizzle; 61, 63, 80, 81 rain; 65, 82 heavy_rain; 66, 67 sleet; 71–77, 85, 86 snow; 95 thunderstorm; 96, 99 hail |
| WeatherKit `WeatherCondition.rawValue` (iOS) | clear, hot → clear; mostlyClear → mostly_clear; partlyCloudy → partly_cloudy; mostlyCloudy, cloudy → cloudy; foggy, haze, smoky → fog; drizzle → drizzle; rain, sunShowers → rain; heavyRain → heavy_rain; sleet, freezingRain, freezingDrizzle, wintryMix → sleet; snow, flurries, heavySnow, blizzard, blowingSnow, sunFlurries → snow; hail → hail; thunderstorms, isolatedThunderstorms, scatteredThunderstorms, strongStorms, tropicalStorm, hurricane → thunderstorm; windy, breezy, blowingDust → windy |

WMO codes are matched as the integer value only; WeatherKit names are matched case-sensitively.
Both tables are pinned by `fixtures/conditions_wmo.json` and `fixtures/conditions_weatherkit.json`.

## Rendering

- Temperatures and wind speed are shown in the user's locale units (°C/°F, km/h/mph); the block
  is always metric.
- Inline (fixed height: 168 pt/dp body + footer, 96 body when `hourly` is empty): location
  (or "My location"), current temperature + condition icon, feels-like, today's high/low
  (`daily[0]`), and an hourly strip of every third hour (8 cells covering 24 h).
- Full screen: hourly temperature chart and precipitation-chance chart (chart renderer),
  10-day range bars, wind, UV, humidity, sunrise/sunset, alerts.
- "↻ Refresh" sends the prompt `Refresh the weather for <location.name>.` or, without a name,
  `Refresh the weather for my location.` (card action `sendPrompt`; no commands run from the card).

## Fixtures (`fixtures/`, tested on iOS and Android, local date-times parsed in UTC)

Block fixtures and their expected parse:

| File | Expect |
|---|---|
| `valid.json` | location "Mexico City" (19.43, -99.13); current partly_cloudy 18.2 °C, feels 17.5, humidity 0.62, wind 9.0 km/h from 120°, uv 4, is_day true, time 2026-10-01T15:00:00Z; 3 hourly (last `rain`); 2 daily (first sunrise 2026-10-01T12:58:00Z); 1 alert ("Heavy rain warning", moderate) |
| `lenient.json` | name cut to 80 characters, lat/lon absent (lat 200 drops the pair); current condition unknown, temp 18.2, humidity / wind_deg / is_day / time absent; 2 hourly (10:00 with condition unknown; 12:00 with precip_chance absent); 1 daily (2026-10-01); 1 alert "Heat advisory" with severity `unknown` |
| `ranges_in.json` | every boundary value kept. location (-90, 180) with no name; current time = 2026-10-01T09:00+18:00, condition `unknown` (`"Rain"`), temp -100, feels 100, humidity 1, wind 500, wind_deg 0 (359.5 rounds to 360 → 0), uv 20 (19.5), is_day false; 2 hourly (temp 100 / precip 0 / condition `unknown` (`"RAIN"`); then -100 / precip 1 / local time 11:00, condition `unknown`); 2 daily (1000-01-01, 0/0, precip 1, condition `unknown` (`"rain "`), sunrise instant 2026-10-02T00:58:00.500Z (-18:00 offset), sunset local 18:55; then 9999-12-31 with high 100 / low -100); 3 alerts: "A" extreme, "B" `unknown` (`"Severe"`), "C" `unknown` (non-string) |
| `ranges_out.json` | just-outside values. location absent (lat -90.01 drops the pair, no name); current kept with temp 18, condition clear and everything else absent (time offset +18:01, feels -100.01, humidity -0.01, wind -0.1, wind_deg 360.5, uv 20.5, is_day null); hourly: only the 11:00Z entry (temp 1, precip_chance absent for 1.01, condition `unknown` for `5`) — dropped: temp 100.01, offset +19:00, temp `true`; daily: only 2026-02-28 (5/5, precip_chance absent for -0.01, sunrise absent for the space separator) — dropped: 0999-12-31, 10000-01-01, 2026-02-29, and 2026-03-01 (high 100.01); alerts empty |
| `limits.json` | cap order. 30 hourly where entries 0 and 5 have a non-number `temp_c`: the 24 kept are entries 1–4 and 6–25 (temps 1,2,3,4,6…25), not 0–23. 13 daily (high_c = i+10, low_c = i) where entry 0 has high < low and entry 3 has date `2026-10-4`: the 10 kept are entries 1, 2, 4–11 (last low_c 11; entry 12 is cut). 7 alerts where entry 0 is blank: the 5 kept are "Alert 1" … "Alert 5" with severities moderate, severe, extreme, unknown, minor. current temp 20 |
| `text.json` | text rules. location name = 79 × `a` followed by a single space (leading whitespace trimmed, 81 → cut to 80, trailing space kept). 3 alerts (the all-whitespace one is dropped): (1) 199 × `a` + one 😀 (cut to 200 inside the emoji run: 201 → 200), (2) 199 × `b` + one space (NBSP/U+3000 trimmed from the start and U+2003 from the end, then `"…b c"` is cut to 200 characters, which keeps the space and drops the `c`), severity severe, (3) `Short` (trailing NBSP trimmed), severity extreme. |
| `at_limit.json` | exactly 16384 bytes; valid (same content as `valid.json`, unknown `pad` key ignored) |
| `oversize.json` | > 16384 bytes → invalid |
| `partial.txt`, `malformed.json`, `future_version.json` | invalid (code block) |

Table-driven fixtures:

| File | Shape |
|---|---|
| `time_cases.json` | `datetime`: `[input, epoch_ms or null]` for date-time fields (null = invalid; offset inputs resolve to the instant; no-offset inputs are parsed in UTC; fractions truncate to ms); `date`: `[input, valid]` for `daily[].date` |
| `top_level.json` | `cases`: `[body, renderable]`: top-level strictness (`v` forms, renderable rule, trailing garbage, non-object body) |
| `conditions_wmo.json`, `conditions_weatherkit.json` | `cases`: `[input, condition]` (Int for WMO, String for WeatherKit) |
