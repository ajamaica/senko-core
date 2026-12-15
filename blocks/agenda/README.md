# `agenda` block (v1)

Calendar events as a native card. Produced by native commands (never written by the model).
Listed in [../README.md](../README.md) ("Registered fences").
Parsing follows the shared rules of the [weather contract](../weather/README.md) (top-level
strictness, text trimming and cutting, date-time grammar) and the [chart contract](../chart/README.md)
(`time` grammar, DST handling); this file states only what differs and every per-field rule, so a
parser written from it alone behaves identically on iOS and Android.

## Commands

| Platform | Saved events | Draft (nothing saved) |
|---|---|---|
| iOS | `apple-calendar list [--today \| --days N \| --start S --end E] [--calendar NAME] --block` | `apple-calendar create --title T --start S --end E [--location L] [--calendar NAME] [--all-day] --dry-run --block` |
| Android | `android-calendar list [same flags] --block` | `android-calendar create [same flags] --dry-run --block` |

- `--block` adds `agenda_block` to the output: the whole fenced block, to paste verbatim.
- `--dry-run` validates the arguments with the same parser as `create`, resolves the calendar,
  and saves nothing. It needs calendar read access (iOS: full access, as `list`). Without
  `--block` it only reports the validated event (`dry_run: true`).
- `--all-day`: `--start` / `--end` name the first and last day (inclusive, `YYYY-MM-DD`).
- `list` output gains `calendar_color` (`#RRGGBB` or null) per event, and Android `calendars` gains `color`, only with `--block`; plain output without `--block` is unchanged.

## Schema

```json
{"v":1,"title":"Today",
 "events":[{"id":"ABC123","title":"Dentist","start":"2026-10-01T15:00:00-06:00",
            "end":"2026-10-01T16:00:00-06:00","all_day":false,
            "location":"Av. Reforma 222","calendar":"Personal","color":"#3B82F6"}],
 "draft":false}
```

## Parsing rules

**Top level.** The body must be one complete JSON object (no trailing text; a partial, unparsable,
non-object or longer-than-`maxBytes` body renders as a code block). `maxBytes` is 16384 UTF-8 bytes
of the body; exactly 16384 is accepted, 16385 is not. Unknown keys are ignored at every level.
`v` is absent, or a JSON number equal to `1` (`1` and `1.0` accepted). Present with any other value
(`2`, `0`, `1.5`, `"1"`, `true`, `null`) the block is invalid. Booleans are not numbers (iOS
`NSNumber` must check explicitly). A *number* is a finite JSON number; text is never coerced.

**Dropping** has the weather meaning: *absent* = the field is discarded, the object kept; *dropped* =
the whole element is discarded. A field of the wrong type, `null` or missing is missing. Out-of-range
or invalid optional values are absent, never clamped.

**Text.** Trimmed / cut exactly as in the weather contract: trim Unicode `White_Space` from both
ends, empty → missing, then cut to N (graphemes on iOS, code points on Android), no re-trim (a cut
text may end with whitespace). Fixtures contain no combining sequences.

| Field | Type | Rules |
|---|---|---|
| `title` | string | Optional. Trimmed, empty → absent, cut to 80. Commands omit it. |
| `events` | array | **Required**, must be an array (missing, `null`, object, string → code block). |
| `events[]` | object | Non-object elements are dropped. |
| `events[].id` | string | Saved events only. A non-empty string is kept as written (not trimmed). Empty or non-string → absent (the event is kept; the producer converts Android's numeric ids to strings). |
| `events[].title` | string | **Required**: trimmed, non-empty, cut to 120; else dropped. |
| `events[].start` | date value | **Required**; invalid → dropped. |
| `events[].end` | date value | Optional. Invalid or non-string → absent. Parsed `end` earlier than `start` (instants) → set to `start`. Equal is kept. |
| `events[].all_day` | bool | Non-boolean or missing → `false`. Parsers do not alter `start`/`end` for it. |
| `events[].location` | string | Trimmed, empty → absent, cut to 200. |
| `events[].calendar` | string | Trimmed, empty → absent, cut to 60. |
| `events[].color` | string | Exactly `#` + 6 ASCII hex digits (either case), no padding or trimming; kept upper-cased. Anything else → absent. |
| `draft` | bool | Non-boolean or missing → `false`. |

**Date value** (`start`, `end`, and `due` in the checklist contract): a string that is exactly one of
- `YYYY-MM-DD`: a real calendar day in years 1000–9999, ASCII digits; it means the **local
  midnight** of that day in the device's time zone (instant);
- a **date-time** with the weather contract's grammar: `YYYY-MM-DDTHH:MM[:SS[.fraction]]` followed by
  `Z` or `±HH:MM`, or the same without an offset (device local time). Uppercase `T` and `Z` only, no
  spaces, ASCII digits, `fraction` 1–9 digits (truncated to milliseconds, only after seconds), years
  1000–9999, real calendar day, hour ≤ 23, minute ≤ 59, second ≤ 59, offset magnitude ≤ 18:00
  (minutes ≤ 59, colon required). An offset-less local time inside a DST gap resolves forward (02:30
  in a 02:00→03:00 jump is 03:30; a missing local midnight is the first instant of that day after
  the gap); a local time that occurs twice resolves to its first occurrence.

Anything else is invalid. Pinned by `fixtures/date_cases.json`.

**Order and caps.** Elements are processed in document order, never sorted or de-duplicated.
Non-objects are dropped, then each remaining element is validated, and only then are the first 50
valid events kept: an invalid event never uses a cap slot (`limits.json`).

**Draft.** With `draft: true` the raw `events` array must have **exactly one** element and it must be
a valid event; otherwise (0 elements, 2 or more even if only one is valid, or the single one
invalid) the whole block renders as a code block. The draft event's `id` is ignored (dropped).

**Renderable.** A raw `events` array with at least one element and no valid event → code block. An
empty `events` array (`draft: false`) is valid: the card shows "No events".

## Card

- Heading: `title`; else "New event" (draft); else the event day(s) ("Today", "Tomorrow" or the
  date; "first – last" when they span days); else "Calendar".
- Inline: ≤ 8 rows (color bar, time or "All day", title, location) and "N more", which opens the
  full list. The height is fixed from the row count (capped at 8), or the fixed draft layout.
- Saved events: tapping a row opens it in the calendar app. iOS opens
  `calshow:<whole seconds since 2001-01-01T00:00:00Z of start>`; Android starts `ACTION_VIEW` on
  `content://com.android.calendar/events/<id>` (rows without an id are not tappable). These are
  card-local intents, not card actions (they write nothing).
- Draft: "Add to Calendar" runs `runCommand` (`apple-calendar` / `android-calendar`, subcommand
  `create`) with arguments built from the displayed event (below). Success → "Added ✓" plus
  "Open in Calendar" (iOS: the start date; Android: the returned id). Failure → the error text
  on the card; the button stays. Cards from history show "Enable actions" in place of the button.
  A success is persisted per draft, keyed by the lower-case hex SHA-256 of the block body (iOS
  `UserDefaults`, Android `SharedPreferences`; at most 500 drafts, least recently used dropped
  first) with the returned id when there is one, so the same draft shows "Added ✓" after the chat is
  reopened or the app restarts instead of offering a duplicate.

Producers write date-times as `yyyy-MM-dd'T'HH:mm:ss±HH:MM` in the device's offset (`Z` for UTC).
All-day events: `start` and `end` are the local midnights of the first and last day (inclusive).
iOS normalizes EventKit's `00:00 … 23:59:59`; Android converts the provider's UTC midnights with an
exclusive end.

## `create` arguments built by the card

Built from the parsed draft event in this order; each value is an argv element as written (iOS
quoting happens later). `D(x)` = the calendar date `YYYY-MM-DD` of instant `x` in the device's time
zone; `T(x)` = `yyyy-MM-dd'T'HH:mm:ss` of `x` in the device's zone at that instant followed by `Z`
when the offset is 0 and `±HH:MM` otherwise (no fraction).

| Field | iOS argv | Android argv |
|---|---|---|
| (subcommand) | `create` | `create` |
| title | `--title`, `<title>` | `--title=<title>` |
| start | `--start`, `T(start)` (all-day: `D(start)`) | `--start=…` |
| end | `--end`, `T(end)` (all-day: `D(end)`; no end: non-all-day `T(start + 1 h)`, all-day `D(start)`) | `--end=…` |
| location | `--location`, `<location>` (only when present) | `--location=…` |
| calendar | `--calendar`, `<name>` (only when present) | `--calendar=…` |
| all_day | `--all-day` (last, only when true) | `--all-day` (last) |

Android uses `--key=value` so a value starting with `-` is never read as a flag; iOS passes the
value as the next element. The created id is read from the command output: `data.id` (iOS
envelope) or `id` (Android); a non-empty string or a positive number.

## Fixtures (`fixtures/`, tested on iOS and Android, local times parsed in UTC)

| File | Expect |
|---|---|
| `valid.json` | title "Today"; 4 events: (1) `ABC123` Dentist 2026-10-01T21:00:00Z–22:00:00Z, location "Av. Reforma 222", calendar Personal, color `#3B82F6`; (2) `DEF456` Team sync 23:30Z–2026-10-02T00:00Z, Work, color absent (`blue`); (3) `HOL1` Holiday all-day 2026-10-02T06:00:00Z, end equal, Holidays, color `#22C55E`; (4) "Numeric id" start 2026-10-02T01:00:00Z, id absent, no end. Five elements dropped (no start, no title, bad date, blank title, non-object). draft false |
| `lenient.json` | top `title` absent (7). 8 events: "End before start" end = start (15:00Z); "Bad end" no end; "Equal end" end = start; "Flags" (start 2026-10-02T00:00Z) all_day false (`"true"` string), location / calendar / color absent (`#12345`); "Color" color `#ABCDEF`, calendar "Work", location "Room 1"; "Padded color" color absent; "Empty id" id absent, start 2026-10-03T10:00:00Z, end 11:30:00.900Z; "Typed" (id `true`) id absent, start 2026-10-03T14:00:00Z (`+18:00`), end / location / calendar / color absent. Dropped: array title, null start, numeric start |
| `text.json` | title = 79 × `a` + one space (trimmed, 83 → cut to 80, trailing space kept). 3 events: (1) title 119 × `t` + 😀 (121 → 120), location 200 × `l` (201 → 200), calendar 59 × `c` + `d` (61 → 60); (2) 119 × `s` + one space (124 → 120, trailing space kept); (3) "Short" (trailing NBSP trimmed). Whitespace-only title dropped |
| `limits.json` | 56 events; entry 0 (empty title) and 5 (no start) invalid: kept are entries 1–4 and 6–51 (50 events, last "Event 51", id `id51`) |
| `at_limit.json` | exactly 16384 bytes, valid (1 event "Dentist" 2026-10-01T15:00:00Z, unknown `pad` key ignored) |
| `oversize.json` | > 16384 bytes → code block |
| `draft.json` | draft; 1 event "Lunch with Ana" 2026-10-03T19:00:00Z–20:30:00Z, location "Café de Tacuba", Personal, `#3B82F6`, id absent |
| `draft_all_day.json` | draft; "Conference" all-day 2026-10-05T06:00:00Z–2026-10-06T06:00:00Z, Work |
| `draft_no_end.json`, `draft_all_day_no_end.json`, `draft_utc.json`, `draft_dash.json` | valid drafts used by `create_args.json` (no end, all-day no end, UTC input shown in the device offset, values starting with `-`) |
| `draft_two_events.json` | invalid (2 events with `draft: true`) |
| `empty.json` | valid, 0 events |
| `future_version.json`, `malformed.json`, `partial.txt` | invalid (code block) |

Table-driven:

| File | Shape |
|---|---|
| `date_cases.json` | `cases`: `[input, epoch_ms or null]` for a date value (null = invalid; local inputs parsed in UTC; fractions truncate to ms) |
| `top_level.json` | `cases`: `[body, renderable]`: `v` forms, `events` shapes, trailing garbage, draft counts |
| `create_args.json` | `{"offset_seconds": Int, "cases": [{"fixture", "ios": [String], "android": [String]}]}`: the expected argv per platform for each draft fixture, with the device offset fixed at `offset_seconds` (UTC−06:00) |
