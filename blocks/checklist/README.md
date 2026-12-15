# `checklist` block (v1)

A list the user ticks off. Two sources:

- **Reminders (iOS only):** `apple-reminders list … --block` (also `apple-calendar reminders … --block`)
  adds `checklist_block` with `source: "apple-reminders"` and item ids. Tip: `--incomplete`.
- **Model-authored (both platforms):** e.g. packing lists. No `source`, no ids.

Listed in [../README.md](../README.md) ("Registered fences"). Parsing follows the
[agenda contract](../agenda/README.md) (top-level strictness, `v`, "Dropping", text trimming and
cutting, "Date value") and through it the [weather](../weather/README.md) and
[chart](../chart/README.md) contracts; this file states the per-field rules and what differs.

## Schema

```json
{"v":1,"title":"Groceries","source":"apple-reminders","list":"Groceries",
 "items":[{"id":"x-apple-reminder://1","title":"Milk","done":false,"due":"2026-10-02T09:00:00-06:00"}]}
```

## Parsing rules

**Top level.** As the agenda contract: one complete JSON object, `maxBytes` 16384 UTF-8 bytes
(exactly 16384 accepted), unknown keys ignored, `v` absent or a number equal to `1` (anything else
present → code block).

| Field | Type | Rules |
|---|---|---|
| `title` | string | Optional. Trimmed, empty → absent, cut to 80. Commands set it to the list name when there is one. |
| `source` | string | Exactly `"apple-reminders"` (case-sensitive, no trimming) is recognized; anything else (other string, other case, non-string) → absent (local checklist). |
| `list` | string | Reminders list name. Trimmed, empty → absent, cut to 80. |
| `items` | array | **Required**, must be an array (else code block). Non-objects dropped. |
| `items[].title` | string | **Required**: trimmed, non-empty, cut to 120; else dropped. |
| `items[].id` | string | Reminder id. Non-empty string kept as written (not trimmed); empty or non-string → absent (item kept). |
| `items[].done` | bool | Missing or non-boolean (`1`, `"true"`, `null`) → `false`. |
| `items[].due` | date value | As the agenda "Date value". Invalid or non-string → absent (item kept). The parsed item records the instant and whether the string was date-only (`YYYY-MM-DD`), so cards show a date without time for date-only values. |

**Order and caps (controller ruling).** Items are processed in document order, never sorted or
de-duplicated (two identical items are two items). Non-objects are dropped, each remaining item is
validated (title), and **only then** the first 50 valid items are kept: an invalid item never uses a
cap slot. The block is renderable only if at least one valid item exists (empty `items`, or no valid
item → code block). `fixtures/limits.json`.

Item indices used by ticking and the tick store are 0-based positions in the final kept list
(after dropping invalid items and after the 50 cap), not in the raw array.

## Ticking

- iOS, `source: "apple-reminders"` and the item has an `id`: tapping runs `runCommand`
  `apple-reminders complete --id <id>` (unticking adds `--undo`). The checkbox shows progress
  and reverts on failure (error text on the card). Cards from history show "Enable actions".
- Everything else (all checklists on Android whatever `source` says, model-authored ones on iOS,
  reminder items without an id): ticks are local. The effective state of an item is the stored
  tick when one exists, else the item's `done`; a stored `false` overrides `done: true`.
- Local store, per block: key = SHA-256 of the UTF-8 bytes of the body string exactly as handed to
  the parser (no normalization), as 64 lower-case hex digits (`fixtures/tick_keys.json`); value =
  the map item index → ticked bool plus a last-used counter. iOS `UserDefaults` key
  `senko.checklist.ticks.v1`, Android `SharedPreferences` `senko_checklist_ticks` / `ticks_v1`.
  Reading or writing a block marks it most recently used. At most 500 blocks are kept; when a write
  would exceed that, the least recently read or written block is evicted. Identical blocks in
  different messages share tick state (accepted).
- Successful reminder ticks are also written to the local store, so a re-rendered snapshot keeps them.

## Card

Heading: `title`, else `list`, else "Reminders" (reminders source) or "Checklist"; progress
`done/total` over the kept items using the effective state. Inline: ≤ 12 rows and "N more" (opens
the full list). Fixed height from the row count (capped at 12), plus a status row for
reminders-backed cards.

## Fixtures (`fixtures/`, tested on iOS and Android, local times parsed in UTC)

| File | Expect |
|---|---|
| `valid.json` | title "Groceries", source apple-reminders, list "Groceries"; 5 items: "Milk" (id `x-apple-reminder://1`, not done, due 2026-10-02T15:00:00Z), "Eggs" (id `…://2`, done), "Numeric id" (id absent), "Bread" (done false, `"yes"`), "Bad due" (due absent). Dropped: no title, blank title, non-object |
| `lenient.json` | title absent (7), source absent (`Apple-Reminders`), list absent (whitespace only). 7 items: "Empty id" (id absent, done false for `1`, due 2026-10-02T00:00:00Z date-only); "Local due" (id `a`, done false for `"true"`, due 2026-10-02T09:00:00Z, not date-only); "Null done" (id `b`, done false, due absent for `5`); "Offset due" (id `c`, done, due 2026-10-01T15:00:00Z); "Padded" (title trimmed, due absent for lowercase `z`); "Dup", "Dup" (both kept). Dropped: array title |
| `text.json` | title = 79 × `a` + one space (83 → 80, trailing space kept); list = 80 × `l` (U+2003 trimmed, 81 → 80). 3 items: 119 × `t` + 😀 (121 → 120); 119 × `s` + one space (124 → 120); "Short" (trailing NBSP trimmed). Whitespace-only dropped |
| `limits.json` | source apple-reminders; 56 items, entries 0 (blank), 3 (number) and 7 (no title) invalid: the 50 kept are entries 1, 2, 4–6 and 8–52 (last title "Item 52", id `r52`), not 0–49; their tick indices are 0–49 |
| `at_limit.json` | exactly 16384 bytes, valid (1 item "Milk", `pad` ignored) |
| `oversize.json` | > 16384 bytes → code block |
| `local.json` | no `v`, no source; title "Packing"; 3 items, "Charger" done |
| `unknown_source.json` | valid; source absent (local), item "Call mom" with id `t1` (ticks are local) |
| `empty_items.json`, `future_version.json`, `malformed.json`, `partial.txt` | invalid (code block) |

Table-driven:

| File | Shape |
|---|---|
| `top_level.json` | `cases`: `[body, renderable]`: `v` forms, `items` shapes, trailing garbage, unknown / non-string `source` |
| `tick_keys.json` | `cases`: `[body, sha256_hex]`: the tick-store block key |
| `../agenda/fixtures/date_cases.json` | also pins `items[].due` (same date value grammar) |
