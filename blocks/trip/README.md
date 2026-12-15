# `trip` block contract (v1)

Model-authored itinerary: days with plans (flights, trains, hotels, meals, activities). No native command
emits it. Listed in [../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android. `maxBytes` 16384.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting, the **day**
grammar (`YYYY-MM-DD`, a real calendar day, years 1000–9999) and the "Source URL" rules follow the
[track contract](../track/README.md).

```json
{"title":"Lisbon long weekend","days":[
 {"date":"2026-10-24","label":"Arrival","items":[
  {"kind":"flight","time":"07:45","end":"23:10","title":"MEX → LIS · AM 1","detail":"Terminal 2, seat 23A"},
  {"kind":"hotel","title":"Memmo Alfama","detail":"Check-in from 15:00","address":"Travessa das Merceeiras 27, Lisboa"}]},
 {"date":"2026-10-25","items":[{"kind":"food","time":"13:00","title":"Lunch at Time Out Market","url":"https://www.timeoutmarket.com/lisboa/"}]}]}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | Optional. Trimmed, empty → absent, cut to 80 |
| `days` | array | **Required** array, else block invalid. Non-objects dropped; each day validated (below); then the first 14 kept. At least one day, else block invalid |
| `days[].date` | string | **Required** day; invalid → the day is dropped |
| `days[].label` | string | Optional. Trimmed, empty → absent, cut to 40 |
| `days[].items` | array | Non-objects dropped; each item validated; then the first 15 kept. A day with no valid item is dropped |
| `items[].kind` | string | Exactly `flight`, `train`, `bus`, `car`, `hotel`, `food`, `activity` or `event` (lowercase, no trimming); anything else → `note` |
| `items[].title` | string | **Required**: trimmed, non-empty, cut to 80; else the item is dropped |
| `items[].time`, `items[].end` | string | Optional local wall-clock time `HH:MM` (24 h, two digits each, hour ≤ 23, minute ≤ 59, no trimming); else absent. Shown as written, never converted between zones |
| `items[].detail` | string | Optional. Trimmed, empty → absent, cut to 120 |
| `items[].address` | string | Optional. Trimmed, empty → absent, cut to 200 |
| `items[].url` | string | Optional. Track "Source URL" rules; invalid → absent |

Days and items keep document order (never sorted).

## Display

- **Date range**: first day's date – last day's date (one date when equal), device locale.
- **Shown day** inline: the first day whose date is on or after today (device calendar date), else the first
  day. Pinned by `fixtures/shown_day_cases.json` (`[today, dates, index]`).
- **Directions** for an item with `address`: the contact contract's address URLs (iOS `maps://?q=ENC(address)`,
  Android `geo:0,0?q=ENC(address)`), via `openURL`. **Link**: `url` via `openURL`.

## Card

- Inline (fixed height from the parsed block): suitcase icon, `title` (else "Trip"), date range, "Days: N ·
  Plans: M"; the shown day's label (date and `label`) and its first items, as many rows as the longest day
  has items, at most 3 (time, kind icon, title); "See full itinerary". Tapping opens the full screen.
- Full screen: one section per day (date and `label`), every item with kind icon, `time`–`end`, title, detail,
  and Directions / Link buttons when present. No commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `title`
(null = absent) and `days`: `[{"date", "label", "items": [[kind, time, end, title, detail, address, url]]}]`
(null = absent), plus `maps_ios` / `maps_android` for the first item that has an address (null when none).
