# `score` block contract (v1)

Model-authored card for one game (soccer, baseball, basketball, American football, ice hockey, rugby) the
agent looked up with tools it already has (web search, managed tools). No native command emits it and there
is no sports backend. Listed in [../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android.
`maxBytes` 8192.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting, the **instant**
grammar and the "Source URL" rules follow the [track contract](../track/README.md).

```json
{"sport":"soccer","league":"Liga MX","status":"live","clock":"67'",
 "home":{"name":"Club América","abbr":"AME","score":2},"away":{"name":"Chivas","abbr":"CHI","score":1},
 "venue":"Estadio Azteca","periods":[{"label":"1st","home":1,"away":0},{"label":"2nd","home":1,"away":1}],
 "events":[{"time":"23'","team":"home","text":"Goal: Henry Martín"}],
 "source_url":"https://www.ligamx.net/","checked_at":"2026-10-11T20:07:00-06:00"}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `sport` | string | Exactly one of `soccer`, `baseball`, `basketball`, `football`, `hockey`, `rugby` (lowercase, no trimming). Anything else, wrong type or missing → `other` |
| `league` | string | Optional. Trimmed, empty → absent, cut to 40 |
| `status` | string | Exactly one of `scheduled`, `live`, `halftime`, `final`, `postponed`, `cancelled` (lowercase, no trimming). Anything else → `unknown` |
| `clock` | string | Optional game clock or phase (`67'`, `Q3 4:21`, `Top 7th`). Trimmed, empty → absent, cut to 16 |
| `home`, `away` | object | **Required** objects, else block invalid. See "Team" |
| `start` | string | Optional instant; invalid → absent |
| `venue` | string | Optional. Trimmed, empty → absent, cut to 80 |
| `periods` | array | Optional (not an array → none). Non-objects dropped; each needs `label` (trimmed, non-empty, cut to 6) else dropped; `home`/`away` are "Score" values (absent → no score shown); then the first 20 kept |
| `events` | array | Optional (not an array → none). Non-objects dropped; each needs `text` (trimmed, non-empty, cut to 120) else dropped; `time` optional (trimmed, cut to 10); `team` exactly `home` or `away`, else absent; then the first 20 kept, in document order |
| `source_url` | string | Optional. Track "Source URL" rules; invalid → absent |
| `checked_at` | string | Optional instant; invalid → absent |

**Team.** `name` **required** (trimmed, non-empty, cut to 40; else block invalid); `abbr` optional (trimmed,
empty → absent, cut to 5); `score` optional "Score".

**Score.** A JSON number (not a boolean) equal to an integer in `[0, 999]`; anything else → absent.

**Label shown** for a team: `abbr`, else `name`. **Winner**: only when `status` is `final` and both scores are
present and differ: the side with the higher score.

## Card

- Inline (fixed height from the parsed block): sport icon, `league`, status chip ("Live" shows `clock` when
  present, e.g. "Live · 67'"; other statuses show their label); two rows, away first then home
  (names, scores; the winner in bold); an info line: `start` (date and time) when `status` is `scheduled`,
  else `venue`, when present; footer "As of <checked_at>" (when present) and "↻ Refresh".
- Refresh sends (`sendPrompt`): `Check the latest score of <away name> vs <home name> and show it as a score card.`
  (`name`s as parsed; same text on both platforms).
- Full screen: teams and scores, the period table (one column per period, rows away then home, `-` for a
  missing score), key events (time, team label, text), "Open game page" (`source_url` via `openURL`), Refresh.
- No commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `sport`,
`league`, `status`, `clock`, `venue`, `source_url` (null = absent), `start_ms`, `checked_at_ms` (null =
absent), `home`/`away` (`[name, abbr or null, score or null]`), `periods` (`[label, home or null, away or
null]`), `events` (`[time or null, team or null, text]`), `winner` (`home`, `away` or null) and `refresh`.
