# `clock` block contract (v1)

Model-authored card showing the current time here and/or in other places ("What time is it in Tokyo?").
No native command emits it. Listed in [../README.md](../README.md) ("Registered fences"). Platforms: iOS,
Android. `maxBytes` 4096.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules").

```json
{"title":"Team clocks","places":[{"label":"Here"},{"label":"Tokyo office","tz":"Asia/Tokyo"},{"tz":"America/Mexico_City"}]}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | Optional. Trimmed, empty → absent, cut to 80 |
| `places` | array | **Required** array, else block invalid. Non-objects dropped; each place validated; then the first 6 kept. At least one place, else block invalid |
| `places[].tz` | string | Optional. Absent (missing, `null`, wrong type) → the device time zone (a **local** place). Present: see "Time zone"; invalid → the place is **dropped** |
| `places[].label` | string | Optional. Trimmed, empty → absent, cut to 40 |

**Time zone.** Not trimmed. At most 64 characters matching `^[A-Za-z]+(/[A-Za-z0-9_+-]+){0,2}$`.
`UTC` and `GMT` always mean offset 0. Anything else must be a zone the platform knows (Android
`ZoneId.getAvailableZoneIds()`, iOS `TimeZone.knownTimeZoneIdentifiers`); rare legacy ids may differ
between the two tz databases, so prompts should use common `Area/City` ids.

**Label shown.** `label` when present; else, for a zone, its last `/`-separated component with `_` replaced
by a space (`America/Mexico_City` → `Mexico City`, `UTC` → `UTC`); else (a local place) "Here" (localized).

## Card

- Fixed height from the place count: optional title row, then one row per place: label, the current time
  (short localized time, updated every second while visible), the day relative to the device ("Yesterday",
  "Today", "Tomorrow" when it differs; nothing when the same day) and the offset from the device zone.
- **Offset text** from `d` = (zone offset − device offset) in minutes at the current instant: `0` → none;
  otherwise sign (`+` or `-`), then `{h}h` when `|d| ≥ 60`, then `{m}m` when the minutes are non-zero, joined
  by a space (`+9h`, `-3h`, `+5h 30m`, `-45m`). Pinned by `fixtures/offset_cases.json` (`[minutes, text or null]`).
- **Day delta**: calendar date in the place zone minus the calendar date in the device zone, at the current
  instant (−1, 0 or +1). Pinned by `fixtures/day_cases.json` (`[now, device_tz, tz, delta]`).
- No actions, no full-screen view.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `title`
(null = absent) and `places`: `[{"tz" (null = local), "label" (null = absent), "display" (label shown, null
for a local place without a label, which shows the localized "Here")}]`.
