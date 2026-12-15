# `recipe` block contract (v1)

Model-authored card for a recipe or any how-to with things to gather and steps to follow. Ingredients
and steps tick off locally. No native command emits it. Listed in [../README.md](../README.md)
("Registered fences"). Platforms: iOS, Android. `maxBytes` 16384.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules"); `source_url` uses its "Source URL" rules.

```json
{"title":"Weeknight chili","servings":"4 servings","time":"45 min",
 "ingredients":["500 g ground beef","1 onion, diced","2 cans kidney beans"],
 "steps":["Brown the beef with the onion.","Add the beans and simmer 30 minutes."],
 "source_url":"https://example.com/chili"}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | **Required**. Trimmed, empty → block invalid, cut to 80 |
| `servings`, `time` | string | Optional. Trimmed, empty → absent, cut to 40 each |
| `ingredients` | array | Optional (not an array → none). Non-strings dropped; each string trimmed, empty dropped, cut to 120; then the first 40 kept |
| `steps` | array | Optional (not an array → none). Same, cut to 500; then the first 30 kept |
| `source_url` | string | Optional. Track "Source URL" rules; invalid → absent |

The block is renderable only when `title` is valid and at least one ingredient or step is kept.

## Ticking

Like local checklist ticks ([checklist contract](../checklist/README.md), "Ticking"): every item starts
unticked; the stored tick wins. Store key = SHA-256 of the body's UTF-8 bytes (64 lower-case hex digits);
value = tick index → bool plus a last-used counter; at most 500 blocks (LRU). Tick index: ingredient `i`
→ `i`, step `j` → `1000 + j` (positions in the kept lists). iOS `UserDefaults` key `senko.recipe.ticks.v1`,
Android `SharedPreferences` `senko_recipe_ticks` / `ticks_v1`.

## Card

- Inline (fixed height from the parsed block): icon, title, `servings · time` when present;
  "Ingredients: N · Steps: M"; when there are steps, the next unticked step ("Step k of M") or "All steps done".
  Tapping opens the full screen.
- Full screen: ingredients and numbered steps with checkboxes, the done count, and "Open recipe page"
  (`source_url` via `openURL`).
- No commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `title`,
`servings`, `time`, `source_url` (null = absent), `ingredients` and `steps` (arrays of strings).
