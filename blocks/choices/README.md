# `choices` block (v1)

Model-authored quick replies. Listed in [../README.md](../README.md) ("Registered fences").

```json
{"prompt":"Which flight should I book?",
 "options":[{"label":"8:05 AM · $120","send":"Book the 8:05 flight"},
            {"label":"1:30 PM · $95"}],
 "multi":false}
```

| Field | Type | Rules |
|---|---|---|
| `prompt` | string, optional | Trimmed; empty or not a string → omitted; cut to 200 characters. |
| `options` | array, required | Elements that are not usable options are dropped; the first 6 usable options are kept. |
| `options[].label` | string, required | Trimmed; empty or not a string → option dropped; cut to 40 characters. |
| `options[].send` | string, optional | Trimmed; missing, empty or not a string → the (cut) label; cut to 500 characters. |
| `multi` | bool, optional | Anything but `true` → `false`. |

- `maxBytes` 4096 (UTF-8 bytes of the body). Larger, partial or unparsable bodies, a top level that is
  not an object, and blocks with no usable option render as a code block.
- Single select: tapping an option sends its `send` text with `sendPrompt`. On success the card locks
  and highlights the chosen option; the other options dim.
- Multi select: options toggle; "Send" sends the selected options' `send` values in option order,
  joined with `"; "`, then locks.
- A rejected send (for example while a reply is streaming) leaves the card unlocked, keeps the
  selection and shows the rejection text on the card.
- Lock state is kept in memory per card instance (message id + block body) for the app session,
  at most 200 cards (oldest dropped).
- The card runs no commands: no allowlist entry and no "Enable actions" control.
- Card height is fixed from the block: padding 12 top and bottom, prompt lines
  (`ceil(characters / 36)`, 1–3, 20 pt each), one row per option (44 pt iOS / 48 dp Android),
  a 40 pt "Send" row when `multi`, an 18 pt error line, 6 pt between items.

## Fixtures (`fixtures/`, tested on iOS and Android)

| File | Expect |
|---|---|
| `valid.json` | prompt, 2 options, second `send` = its label, `multi` false |
| `multi.json` | `multi` true, sends `Umbrella`, `Add sunscreen`, `Jacket` |
| `too_many_options.json` | 6 options (`Option one with a label that is far too `, `Two`…`Six`); prompt cut to 200; `Two`'s send cut to 500; empty / non-string send → label; `"multi":"yes"` → false |
| `partial.txt` | invalid (streaming) |
| `malformed.json` | invalid (no usable option) |
| `oversize.json` | invalid (> 4096 bytes) |
