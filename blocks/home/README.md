# `home` block contract (v1, iOS only)

Native card produced by `apple-homekit list --block [--room NAME]` as `data.home_block`
(paste verbatim; `""` when there is nothing to show). Android never emits, renders or advertises
`home`. Listed in [../README.md](../README.md) ("Registered fences"). `maxBytes` 16384.

The body is parsed with the shared rules of the [agenda contract](../agenda/README.md) (top level,
"Dropping", "Text") and the [weather contract](../weather/README.md) (what a number and a bool
are). This file states every per-field rule, so a parser written from it alone is unambiguous.

```json
{"v":1,"home":"Home","room":"Living Room",
 "accessories":[{"name":"Floor Lamp","room":"Living Room","category":"light","reachable":true,
                 "power":true,"brightness":70,"writable":["power","brightness"]},
                {"name":"Thermostat","category":"thermostat","reachable":true,
                 "current_temp_c":21.5,"target_temp_c":22,"writable":["target_temperature"]},
                {"name":"Front Door","category":"lock","reachable":true,"lock":"locked","writable":["lock_target"]}],
 "scenes":["Good Night","Movie"]}
```

## Parsing rules

**Top level.** The body must be one complete JSON object (no trailing text). A partial, unparsable,
non-object or longer-than-`maxBytes` body renders as a code block; `maxBytes` is 16384 UTF-8 bytes
of the body (exactly 16384 is accepted, 16385 is not). Unknown keys are ignored at every level.
`v` is **required** and must be a JSON number equal to `1` (`1` and `1.0`); missing, `null`, `"1"`,
`true`, `0`, `2` or any other value makes the block invalid. The block is renderable only when,
after all validation below, at least one accessory or one scene survived; otherwise it is a code
block.

**Dropping, types, text.** *Absent* = the field is discarded and the element kept; *dropped* = the
whole element is discarded. A field of the wrong type, `null` or missing is missing; nothing is
coerced (`"yes"` is not a bool, `"22"` is not a number, `1` is not a bool). A *number* is a finite
JSON number that is not a boolean; a *bool* is a JSON boolean. Out-of-range numbers are absent,
never clamped. Text is trimmed of Unicode `White_Space` at both ends, an empty result is missing,
then cut to N characters (grapheme clusters), with no re-trim. All caps and cuts apply **after**
validation, so an invalid element never uses a slot. A field that must be an array and is not
(missing, `null`, object, string) is an empty array.

| Field | Rules |
|---|---|
| `home`, `room` | Optional text, cut to 60 |
| `accessories` | Elements that are not objects are dropped; valid ones are capped at 24 (the first 24 in input order) |
| `accessories[].name` | **Required** text cut to 60; missing or blank → element dropped |
| `accessories[].room` | Optional text, cut to 60 |
| `accessories[].category` | Exactly one of `light`, `fan`, `thermostat`, `lock`, `door`, `sensor`, `switch`, `outlet`, `camera`, `speaker`, `blind`, `sprinkler`, `other` (lowercase, no trimming). Anything else, wrong type or missing → `other` |
| `accessories[].reachable` | bool; wrong type or missing → `false` |
| `accessories[].power` | bool; otherwise absent |
| `accessories[].brightness` | number in 0…100 inclusive (range checked on the value as written, so `100.4` is out of range), then rounded to the nearest integer, halves away from zero (`0.5` → 1, `49.5` → 50); out of range → absent |
| `accessories[].current_temp_c`, `target_temp_c` | number in −50…100 inclusive (°C), then rounded to 0.1 as `round(v × 10) / 10` in IEEE double, halves away from zero (`21.25` → `21.3`, `19.04` → `19.0`); out of range → absent |
| `accessories[].lock` | Exactly `locked`, `unlocked`, `jammed` or `unknown`; anything else → absent |
| `accessories[].writable` | Array; elements that are not strings or not one of `power`, `brightness`, `target_temperature`, `lock_target` (case-sensitive) are ignored. The result is the **canonical order** `power`, `brightness`, `target_temperature`, `lock_target`, without duplicates, containing a key only when its value is present on that accessory (`power`, `brightness`, `target_temp_c`, `lock` respectively). Not an array → `[]` |
| `scenes` | Elements that are not strings are dropped; each is trimmed and cut to 60, blank → dropped. Case-insensitive duplicates (after trim and cut) keep the first. Then capped at 8 |

Order of operations: drop non-objects, validate fields, derive `writable`, cap accessories to 24,
apply the same-name rule below, then decide whether the block is renderable.

### Names are the address

HomeKit output has no accessory ids, and `apple-homekit set --name N` resolves `N` as a
case-insensitive exact match, searching **every** home in HomeKit order and taking the first hit
(it falls back to a substring match only when nothing matches exactly). A name is therefore a safe
control address only when it is unique. The rule, applied by both producer and parser:

- **Same-name rule (parser).** After the cap, two accessories whose names are equal ignoring case
  have `writable` forced to `[]`. They are both still shown (with their `room`, which is how a user
  tells them apart) but are read-only; the card gives no control for them.
- **Producer.** `apple-homekit list --block` also clears `writable` for an accessory whose name
  matches another accessory in any home (not just the ones in the block), or whose name was trimmed
  or cut (the shown name is no longer what `set` would match).
- `set` has no room argument; the card never guesses. Scenes work the same way: `trigger --name`
  takes the first exact match across all homes, so the producer leaves out a scene whose name also
  exists in another home, and a scene whose name was trimmed or cut. The 8-scene cap applies after
  that cleaning and de-duplication.
- **Card actions always pass `--exact`.** `set --exact` and `trigger --exact` accept only a
  case-insensitive exact name match and never fall back to a substring match; otherwise they fail
  with `No accessory named '<n>'.` / `No scene named '<n>'.`. Without `--exact` both commands keep
  their old behaviour (exact match first, then substring).

## Producer (`apple-homekit list --block [--room NAME]`)

The command does a full, fresh read for up to 24 accessories in scope: the primary home (else the
first), optionally restricted to rooms whose name contains `NAME` case-insensitively. Unreachable
accessories are not read (their values are whatever HomeKit has cached). `room` of the block is the
matched room name when all matched accessories share one room, else `NAME` as typed. `home` is the
home name. `scenes` are that home's scene names (up to 8). Without `--block` the output of `list`
is unchanged; `--block` only adds `home_block`.

Values come from the characteristics: `power`; `brightness`; `current_temperature` and
`target_temperature` (°C); `lock_state` (`0` unlocked, `1` locked, `2` jammed, anything else
`unknown`), falling back to `lock_target` (`1` locked, otherwise unlocked) when there is no
`lock_state`. A key is in `writable` when its characteristic has the HomeKit `writable` property.
If the body would exceed `maxBytes`, trailing accessories are removed until it fits.

## Card (iOS)

- Inline: up to 6 accessories (name, state, power toggle or lock button), scene buttons, "N more".
  Full screen: every accessory with power, brightness and target-temperature sliders (10–38 °C,
  0.5 steps) and lock control, plus scenes.
- Unreachable accessories are greyed out and not controllable. History cards show "Enable actions".
- Controls update optimistically, apply the value the command reports, and revert on failure
  (the rejection text shows on the card).
- Actions (`runCommand`, allowlist `home` → `apple-homekit`: `set`, `trigger`):

| Control | Arguments |
|---|---|
| power | `set --exact --name <n> --characteristic power --value true\|false` |
| brightness | `set --exact --name <n> --characteristic brightness --value <0-100>` |
| target temperature | `set --exact --name <n> --characteristic target_temperature --value <°C>` |
| lock | `set --exact --name <n> --characteristic lock_target --value locked\|unlocked` |
| scene | `trigger --exact --name <scene>` |

## `set` value coercion

`apple-homekit set --value` is converted per characteristic (the readable name that `get` prints).
Whitespace around the value is ignored. Numbers use POSIX syntax independent of the device locale:
`^[+-]?[0-9]+(\.[0-9]+)?$` (`22.5` yes; `22,5`, `1e3`, `0x10`, `.5`, `inf` no).

| Characteristic | Accepted | Sent |
|---|---|---|
| `power`, or any characteristic whose HomeKit format is bool | `true`, `1`, `on` / `false`, `0`, `off` (case-insensitive); anything else is invalid | boolean |
| `lock_target` | `locked`, `secured`, `1` / `unlocked`, `unsecured`, `0` | integer 1 / 0 |
| `door_target` | `open`, `0` / `closed`, `1` | integer 0 / 1 |
| `brightness`, `target_temperature`, `hue`, `saturation` | a number (above); `true`, `false` and text are invalid | number (`1` is the number 1, never a boolean) |
| anything else | `true`/`false` → boolean; a number → number; otherwise the text as given | boolean, number or string |

Before writing, a number is checked against the characteristic's HomeKit metadata: below the
minimum or above the maximum is rejected, and a non-integer for an integer-format characteristic is
rejected. Rejections are `invalid_args` errors (`Value 150 is out of range for 'brightness' (0 to 100).`)
and nothing is written. Pinned by `HomeKitBlockBridgeTests`.

## Fixtures

| File | Expected result |
|---|---|
| `valid.json` | valid; home `Home`, room `Living Room`; accessories `Floor Lamp`, `Thermostat`, `Front Door`, `Porch Light` (unreachable), all `writable` kept (Porch Light `["power"]`); scenes `Good Night`, `Movie` |
| `lenient.json` | valid; `home` absent (blank), room `Kitchen`; accessories `Strip` (category `other`, `reachable` false, no power/brightness, `writable` `[]`), `Back Door` (no `lock`, `writable` `[]`), `Heater` (no target, current `19.0`, `writable` `[]`); `{"name":""}` and the string are dropped; scenes `Morning` and the 60-character cut `A scene name that is much longer than the sixty character li` |
| `ranges.json` | valid; accessory `Edges` keeps brightness 100, current −50, target 100; `Zero` keeps brightness 0, current 100; `Over` has none of the three; `Round` brightness 50, current 21.3, target 22.0; `Half` brightness 1; `Types` has no power, brightness, current temp, and `reachable` false |
| `writable.json` | valid; `Lamp` `["power","brightness"]`, `Thermo` `[]`, `Lock` `["lock_target"]` (lock `jammed`), `Case` `[]` |
| `duplicates.json` | valid; 3 accessories; `Lamp` (Kitchen) and `lamp` (Hall) have `writable` `[]`, `Desk` keeps `["power"]` |
| `text.json` | valid; accessory `Padded` (trimmed), a 60-character cut name, scenes `Movie`, `Night` |
| `partial.txt`, `malformed.json`, `unknown_version.json`, `oversize.json` | invalid (code block) |

`v` and size edge cases (`1.0` accepted, `"1"`, `true`, `null`, missing, `2` rejected, a body of
exactly 16384 bytes accepted and 16385 rejected, trailing text, a top-level array) are unit tests in
`HomeBlockTests`.
