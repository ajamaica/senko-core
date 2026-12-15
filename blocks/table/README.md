# `table` block contract (v1)

Model-authored card for a small comparison table (products, plans, options). No native command emits
it. Listed in [../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android. `maxBytes` 16384.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules").

```json
{"title":"Phones compared","columns":["Model","Price","Battery"],
 "rows":[["Pixel 10","799 USD","24 h"],["iPhone 17","829 USD",22]],"highlight":0}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | Optional. Trimmed, empty → absent, cut to 80 |
| `columns` | array | **Required** array, else block invalid. Only the first 8 entries count. Each entry is a header: a string trimmed and cut to 40; a non-string or empty string is the empty header `""` (the position is kept). At least one non-empty header, else block invalid |
| `rows` | array | **Required** array, else block invalid. Non-array entries dropped. Each row has exactly one cell per column: entry `i` of the row array (missing → `""`, extra entries ignored). A row whose cells are all `""` is dropped. Then the first 50 rows are kept. At least one row, else block invalid |
| `highlight` | number | Optional row index into the kept rows: a JSON number equal to an integer in `[0, rows)`. Anything else → absent |

**Cells.** A string is trimmed and cut to 80 (empty → `""`). A JSON number (not a boolean) is shown by
"Numbers". A boolean, `null`, object or array is `""`.

**Numbers.** Non-finite or `|n| ≥ 1e15` → `""`. An integral value → its integer digits (`-0` → `0`).
Otherwise the shortest round-trip decimal form of the double, rounded half-even to at most 4 fraction
digits, with trailing zeros (and a trailing `.`) removed and a result of zero written `0`, never in exponent form (`0.1`, `2.5`, `3.1416`,
`0.0001`, `0.00005` → `0`). Pinned by `fixtures/number_cases.json` (`[number, text]`).

## Card

- Inline (fixed height from the parsed block): table icon and `title` (else "Table"); the header row and
  the first 5 rows of the first 4 columns, the highlighted row tinted; a "more" line when rows or columns
  are hidden. Tapping opens the full screen.
- Full screen: every row and column, scrollable both ways, highlighted row tinted.
- No actions, no commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `title`
(null = absent), `columns`, `rows` (arrays of cell strings) and `highlight` (null = absent).
