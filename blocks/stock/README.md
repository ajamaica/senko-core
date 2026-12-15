# `stock` block contract (v1)

Model-authored card for one quote (a stock, crypto coin, index, fund or currency pair) the agent looked up
with tools it already has. No native command emits it and there is no market-data backend. Listed in
[../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android. `maxBytes` 16384.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting, the **instant**
grammar and the "Source URL" rules follow the [track contract](../track/README.md). "Number" below means a
JSON number that is not a boolean.

```json
{"kind":"stock","symbol":"AAPL","name":"Apple Inc.","exchange":"NASDAQ","currency":"USD","price":227.52,
 "change":-1.84,"change_percent":-0.80,"market":"open","range":"1D",
 "points":[["2026-10-12T09:30:00-04:00",229.36],["2026-10-12T12:00:00-04:00",227.52]],
 "stats":[{"label":"Open","value":"229.10"}],
 "source_url":"https://finance.example.com/AAPL","checked_at":"2026-10-12T12:00:00-04:00"}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `kind` | string | Exactly `stock`, `crypto`, `index`, `fund` or `fx` (lowercase, no trimming). Anything else → `stock` |
| `symbol` | string | **Required**. Trimmed, empty → block invalid, cut to 12 |
| `name` | string | Optional. Trimmed, empty → absent, cut to 60 |
| `exchange` | string | Optional. Trimmed, empty → absent, cut to 20 |
| `currency` | string | Optional. 3 ASCII uppercase letters (no trimming), else absent |
| `price` | number | **Required**, `0 ≤ price < 1e12`, else block invalid |
| `change` | number | Optional, `|change| < 1e12`, else absent |
| `change_percent` | number | Optional, `|change_percent| ≤ 10000`, else absent |
| `market` | string | Exactly `open`, `closed`, `pre` or `post`, else absent |
| `range` | string | Optional label of the chart span (`1D`, `5D`, `1M`, `1Y`). Trimmed, empty → absent, cut to 8 |
| `points` | array | Optional (not an array → none). Each entry must be a 2-element array `[instant, number]` with `0 ≤ number < 1e12`, else dropped. Then sorted by time, oldest first (stable), and the **last** 200 kept |
| `stats` | array | Optional. Each entry an object with `label` (trimmed, non-empty, cut to 24) and `value` (trimmed, non-empty, cut to 24), else dropped; then the first 8 kept |
| `source_url` | string | Optional. Track "Source URL" rules; invalid → absent |
| `checked_at` | string | **Required** instant; missing or invalid → block invalid |

## Display

- **Direction**: from `change` when present (> 0 up, < 0 down, 0 flat), else from `change_percent` the same
  way, else flat. Up is green with ▲, down red with ▼, flat grey.
- **Decimals** for `price` and `change`: 2 when `price ≥ 1`, else 6 (small coins). `change_percent` always 2.
  Numbers use the device locale; the price shows the currency when present; changes show an explicit sign.
- **Sparkline** only with at least 2 points: a line scaled between the lowest and highest point values (a flat
  line when they are equal), tinted by direction.
- Refresh sends (`sendPrompt`): `Check the latest price of <symbol> and show it as a stock card.`

## Card

- Inline (fixed height): kind icon, `symbol`, `name`, market chip; price; change line; sparkline (when it has
  2 points) with the `range` label; footer "As of <checked_at>" and "↻ Refresh".
- Full screen: the same header and price, a taller chart, `stats` as label and value rows, `exchange`,
  "Open quote page" (`source_url` via `openURL`), Refresh. No commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `kind`,
`symbol`, `name`, `exchange`, `currency`, `range`, `market`, `source_url` (null = absent), `price`, `change`,
`change_percent` (numbers or null), `checked_at_ms`, `points` (`[ms, value]`), `stats` (`[label, value]`),
`direction` (`up`, `down`, `flat`), `decimals` and `refresh`.
