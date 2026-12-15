# `track` block contract (v1)

Model-authored card for a parcel or flight status the agent looked up with tools it already
has (web search, managed tools). No native command emits it and there is no tracking backend.
Listed in [../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android.
`maxBytes` 16384.

The body is **untrusted**. Parsing follows the shared rules of the [agenda contract](../agenda/README.md)
(top level, "Dropping", "Text", date grammar), the [weather contract](../weather/README.md) and the
[chart contract](../chart/README.md) (`time` grammar). This file states every per-field rule and each
place it differs, so a parser written from it alone behaves identically on iOS and Android.

```json
{"kind":"parcel","carrier":"DHL","id":"JD014600006281230704",
 "status":"in_transit","eta":"2026-10-03",
 "from":"Leipzig, DE","to":"Mexico City, MX",
 "events":[{"time":"2026-09-30T22:10:00+02:00","text":"Departed facility","place":"Leipzig"}],
 "source_url":"https://www.dhl.com/…","checked_at":"2026-10-01T09:12:00-06:00"}
```

## Parsing rules

**Top level.** The body must be one complete JSON object (leading and trailing JSON whitespace is
fine, other trailing text is not). A partial, unparsable, non-object or longer-than-`maxBytes` body
renders as a code block. `maxBytes` is 16384 UTF-8 bytes of the body; exactly 16384 is accepted,
16385 is not. Unknown keys are ignored at every level. `v` is absent, or a JSON number equal to `1`
(`1` and `1.0`); present with any other value (`2`, `"1"`, `true`, `null`) the block is invalid
(same as agenda). The block is renderable only when `id` and `checked_at` are both valid (below);
nothing else can make it invalid.

**Dropping, types, text.** As in the agenda contract: *absent* = field discarded, object kept;
*dropped* = whole element discarded. A field of the wrong type, `null` or missing is missing; text
is never coerced. Text is trimmed of Unicode `White_Space` at both ends, an empty result is missing,
then cut to N characters (graphemes on iOS, code points on Android), with no re-trim, so a cut text
may end with whitespace. All caps and cuts are applied **after** validation.

| Field | Type | Rules |
|---|---|---|
| `kind` | string | Exactly `parcel` or `flight` (lowercase, no trimming). Anything else, wrong type or missing → `parcel` |
| `carrier` | string | Optional. Trimmed, empty → absent, cut to 40 |
| `id` | string | **Required**. Trimmed, empty → block invalid, cut to 64 |
| `status` | string | Exactly one of `scheduled`, `in_transit`, `out_for_delivery`, `delivered`, `departed`, `landed`, `delayed`, `cancelled`, `exception`, `unknown` (lowercase, no trimming). Anything else, wrong type or missing → `unknown` |
| `eta` | string | Optional. A **day** (`YYYY-MM-DD`) or an **instant** (below). Anything else → absent |
| `from`, `to` | string | Optional. Trimmed, empty → absent, cut to 80 each |
| `events` | array | Optional. Not an array (missing, `null`, object, string) → no events. See "Events" |
| `source_url` | string | Optional. See "Source URL"; invalid → absent (the card still renders) |
| `checked_at` | string | **Required** instant (below); missing or invalid → block invalid |

**Instant** (`checked_at`, `events[].time`, an `eta` with a time): the date-time grammar of the agenda
"Date value" with the offset **required** and the seconds **required**:
`YYYY-MM-DDTHH:MM:SS[.fraction]` followed by `Z` or `±HH:MM`. Uppercase `T` and `Z` only, ASCII digits,
no spaces, `fraction` 1–9 digits (truncated to milliseconds), years 1000–9999, real calendar day (leap
years honoured), hour ≤ 23, minute ≤ 59, second ≤ 59, offset magnitude ≤ 18:00 (minutes ≤ 59, colon
required). A date-only value and an offset-less (local) date-time are **not** instants here, so the
DST-gap and repeated-hour rules of the agenda contract never apply: a lookup done elsewhere must say
which zone it means. Pinned by `fixtures/instant_cases.json`.

**ETA day.** `YYYY-MM-DD`, ASCII digits, years 1000–9999, a real calendar day. It is a calendar date with no
time zone, shown as that day and never shifted. Pinned by `fixtures/eta_cases.json`.

### Events

`events[]` elements that are not objects are dropped. An event is **dropped** unless `time` is a valid
instant and `text` is a non-empty string after trimming. `text` is cut to 200; `place` is optional
(trimmed, empty → absent, cut to 80). Events without a valid time ("undated") are therefore dropped,
never kept.

The parser **sorts**: the valid events are ordered by instant, **newest first**; events with the same
instant (after truncation to milliseconds, including the same instant written in different offsets)
keep their input order (stable sort); duplicates are not removed. Then the first 30 are kept, so the cap
keeps the 30 newest and an invalid event never uses a slot. Order of operations: drop non-objects,
validate, sort, cap. Pinned by `events_order.json` and `events_cap.json`.

### Source URL

Applied to the trimmed string (as for text; empty → absent), kept **as written** (scheme case is not
changed). It is valid only when all of these hold; otherwise it is absent:

1. At most 2048 characters (rejected, never cut) and every character is printable ASCII
   (U+0021–U+007E): no whitespace, controls or non-ASCII (internationalized hosts and paths must be
   written in punycode / percent-encoded form).
2. Starts with `http://` or `https://`, scheme **case-insensitive**.
3. The authority is everything after `://` up to the first `/`, `?` or `#` (or the end). It must not
   contain `@` (userinfo is rejected; an `@` later in the path or query is fine).
4. The authority is `host` or `host:port`. `port`, when present, is 1–5 ASCII digits with value
   ≤ 65535 (an empty port, `host:`, is invalid).
5. `host` is non-empty and made of dot-separated labels, each non-empty and using only `A-Z a-z 0-9 -`.
   No IPv6 brackets, underscores or empty labels (no leading, trailing or doubled `.`). IPv4 literals
   are ordinary labels and pass.
6. Everything after the authority (path, query, fragment) uses only `A-Z a-z 0-9` and
   `- . _ ~ : / ? # ! $ & ' ( ) * + , ; = @ %`, with every `%` followed by two hex digits, and at most one `#`.

Pinned by `fixtures/source_url_cases.json`.

## Card

- Inline (fixed height from the parsed block): kind icon, carrier and id, status chip, route
  (`from → to`; `→ to` or `from` when only one is known), ETA, latest event (the first after sorting),
  **"As of <checked_at>" (always shown)**, "↻ Refresh".
- Full screen: timeline of all events (newest first), "Open tracking page" (`source_url` via
  `openURL`), Refresh.
- Refresh sends (`sendPrompt`):
  `Check the latest status of <carrier> <id> and show it as a track card.` (carrier left out when absent;
  `<carrier>` and `<id>` are the parsed, trimmed, cut values).
- The card runs no commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

| File | Expectation |
|---|---|
| `valid.json` | parcel, carrier DHL, id `JD014600006281230704`, `in_transit`, eta day 2026-10-03, route `Leipzig, DE → Mexico City, MX`, 3 events in order "Departed facility" (place Leipzig, 2026-09-30T20:10:00Z = 1790799000 s), "Processed at hub", "Picked up" (no place), source host `www.dhl.com`, `checked_at` 2026-10-01T15:12:00Z = 1790867520 s |
| `flight.json` | flight, `delayed`, eta instant 2026-10-02T00:40:00Z = 1790901600 s, route `MEX → MAD`, no events, no source, `checked_at` 1790845920.250 s (fraction kept to ms) |
| `lenient.json` | kind → `parcel`, status → `unknown`, carrier `An extremely long carrier name that goes` (cut to 40), id `ABC123`, eta absent, `from` absent, route `→ Berlin`, events "Newest" (place Berlin), "Middle" (place absent: number), "Oldest"; bad time, empty text and the string element dropped; source absent (`javascript:`) |
| `text.json` | carrier = 39 × `c` + `d` (cut 41 → 40 after trimming); id = 63 × `a` + 😀 (65 → 64); `from` absent (only NBSP, U+2003, space, newline); `to` = `Berlin` (NBSP and U+3000 trimmed). Event 1 (newest) text = 199 × `t` + one space (201 → 200, trailing space kept), place = 79 × `p` + 😀 (81 → 80); event 2 text = 200 × `s`, place absent (whitespace only) |
| `events_order.json` | events in order `later`, `tie-1`, `tie-2`, `tie-3`, `sub-ms`, `oldest` (`later` is .001 s after; tie-1/2/3 are the same instant in `Z`, `+02:00`, `-06:00`; `sub-ms` is `.0009Z`, truncated to the same instant as the ties, so it follows them by input order) |
| `events_cap.json` | 3 invalid elements first, then `e0`…`e39` oldest-first: 30 events kept, first `e39`, last `e10` |
| `at_limit.json` | exactly 16384 bytes, valid (id `X1`, unknown `pad` key ignored) |
| `oversize.json` | > 16384 bytes → code block |
| `partial.txt` | invalid (streaming) |
| `malformed.json` | invalid (`id` is a number) |
| `missing_checked_at.json` | invalid |
| `checked_at_no_offset.json` | invalid (no offset) |

Table-driven (each `cases` entry is an array):

| File | Shape |
|---|---|
| `instant_cases.json` | `[input, epoch_ms or null]` for an instant (null = invalid) |
| `eta_cases.json` | `[input, expected]`: a `YYYY-MM-DD` string = day; a number = instant epoch ms; null = absent |
| `source_url_cases.json` | `[input, valid]`; when valid the result is the input trimmed, as written |
| `enums_cases.json` | `[kind, status, expected_kind, expected_status]`; `null` = key omitted |
| `top_level.json` | `[body, renderable]`: `v` forms, `id` and `checked_at` shapes, `events` shapes, trailing garbage |
