# `countdown` block contract (v1)

Model-authored card that counts down to a moment: an event ("Flight to Lisbon") or a timer the
user asked for ("Pasta, 9 minutes"). No native command emits it. Listed in [../README.md](../README.md)
("Registered fences"). Platforms: iOS, Android. `maxBytes` 4096.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules"); the **instant** grammar (seconds and offset
required) and the **day** grammar (`YYYY-MM-DD`) are the track ones too.

```json
{"title":"Flight to Lisbon","target":"2026-10-24T07:45:00-06:00","kind":"event","note":"Gate closes 07:15"}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | **Required**. Trimmed, empty → block invalid, cut to 80 |
| `target` | string | **Required**. An instant, or a day meaning **local midnight** at the start of that day in the device time zone. Anything else → block invalid |
| `kind` | string | Exactly `event` or `timer` (lowercase, no trimming). Anything else, wrong type or missing → `event` |
| `note` | string | Optional. Trimmed, empty → absent, cut to 120 |

The parsed block records whether `target` was a day (`targetIsDay`), so the card shows a date without a time.

## Remaining time

`ms = target − now` in milliseconds and `s = ceil(ms / 1000)` (so 0.5 s left shows `1s`). When `s ≤ 0`
the countdown is **finished**. Otherwise the remaining text is (unit letters are not localized;
`hh`, `mm`, `ss` are two digits, `d`, `h`, `m` are not padded):

| Remaining | Text |
|---|---|
| `s ≥ 86400` | `{d}d {h}h {m}m` (seconds dropped, never rounded up) |
| `s ≥ 3600` | `{h}h {mm}m {ss}s` |
| `s ≥ 60` | `{m}m {ss}s` |
| otherwise | `{s}s` |

Pinned by `fixtures/remaining_cases.json` (`[ms, text or null]`, null = finished).

## Card

- Fixed height from the parsed block: icon (calendar for `event`, timer for `timer`) and title,
  the remaining text in large monospaced digits (updates every second while visible), the target as a
  date and time (date only when `targetIsDay`), and `note` when present.
- When finished the large text is "Started" (`event`) or "Time's up" (`timer`).
- No full-screen view, no actions, no commands.

## Fixtures (`fixtures/`, tested on iOS and Android, device zone UTC)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = renders as a code block; otherwise
`title`, `kind`, `note` (null = absent), `target_ms` (epoch ms) and `target_is_day`.
