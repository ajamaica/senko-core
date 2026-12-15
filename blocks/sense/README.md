# `sense` block contract (v1)

Native, read-only data block: one snapshot of the phone's motion and environment sensors. Produced by
`apple-sensors snapshot --block` (iOS) and `android-sensors snapshot --block` (Android) as the
`sense_block` field of the command output; the model pastes it verbatim. The card never runs commands.
Listed in [../README.md](../README.md) ("Registered fences").
Parsing follows the shared rules of the [weather contract](../weather/README.md) (top-level
strictness, numbers, dropping). This file states every per-field rule, so a parser written from it
alone behaves identically on iOS and Android.

```json
{"v":1,"time":"2026-10-10T14:05:00-06:00","activity":"walking","motion":"moving",
 "orientation":"portrait","heading_deg":182,"pressure_hpa":781.4,"altitude_m":2241,
 "light_lux":320,"proximity":"far"}
```

## Parsing rules

**Top level.** The body must be one complete JSON object: no trailing text, and a partial, unparsable,
non-object or longer-than-`maxBytes` body renders as a code block. `maxBytes` is 4096 UTF-8 bytes of the
body; exactly 4096 is accepted, 4097 is not. Unknown keys are ignored. `v` is **required**: a JSON number
equal to `1` (`1`, `1.0`). Missing, `null`, a string, a boolean, `0`, `1.5` or `2` make the block invalid.
Booleans are not numbers (iOS `NSNumber` must check explicitly). A *number* is a finite JSON number;
text is never coerced.

**Renderable.** The block is renderable only when `time` is valid and at least one reading (every field
below except `v` and `time`) survived. Otherwise the whole body renders as a code block.

**Readings are optional.** A reading of the wrong type, `null`, missing, out of range or not one of its
enum values is *absent*; it is never clamped. Enum values match exactly and case-sensitively, with no
trimming (`"Walking"` and `"walking "` are absent).

| Field | Type | Rule |
|---|---|---|
| `v` | number | required, must be `1`; anything else → code block |
| `time` | date-time | **required**: the weather contract's date-time grammar (no date-only form); invalid → code block. When the snapshot was taken |
| `activity` | enum | `stationary`, `walking`, `running`, `cycling`, `automotive`. iOS only (Core Motion activity, the most recent in the last 10 minutes) |
| `motion` | enum | `still`, `moving`, `vigorous`: how much the phone itself moved during the sampling window (see "Classification") |
| `orientation` | enum | `face_up`, `face_down`, `portrait`, `portrait_upside_down`, `landscape_left`, `landscape_right` (see "Classification") |
| `heading_deg` | number | [0, 360] checked as written, then rounded half away from zero to an int, 360 → 0. Magnetic heading of the phone's top edge |
| `pressure_hpa` | number | [300, 1100] hPa, barometric pressure |
| `altitude_m` | number | [-500, 9000] m. iOS: Core Motion absolute altitude; Android: altitude from pressure with the standard atmosphere (1013.25 hPa at sea level), so weather moves it by tens of metres |
| `light_lux` | number | [0, 200000] lux, ambient light. Android only |
| `proximity` | enum | `near`, `far`: something covers the proximity sensor (pocket, ear, face-down on a table). Android only |

Producers round `pressure_hpa` to 1 decimal and `heading_deg`, `altitude_m` and `light_lux` to integers,
and write `time` as `yyyy-MM-dd'T'HH:mm:ss±HH:MM` in the device's time zone. They omit readings the
device cannot provide; the command output lists them in `unavailable`.

## Classification

Shared by both producers and pinned by `fixtures/classify.json`.

**Orientation** comes from the *up vector* `u`: the direction opposite to gravity, in device
coordinates (x to the right edge, y to the top edge, z out of the screen). Android's gravity sensor
already reports it; iOS uses the negated `CMDeviceMotion.gravity`. Normalise `u` (a zero or non-finite
vector gives no orientation). Then: `|z| ≥ 0.8` → `face_up` when `z > 0`, else `face_down`; otherwise
`|y| ≥ |x|` → `portrait` when `y > 0`, else `portrait_upside_down`; otherwise `landscape_left` when
`x > 0` (top edge pointing left, iOS naming), else `landscape_right`.

**Motion** comes from the RMS magnitude of user acceleration (gravity removed) over the sampling
window, in m/s²: below 0.2 → `still`; below 4.0 → `moving`; otherwise `vigorous`. A negative or
non-finite value gives no motion.

**Compass point** (display only): `heading_deg` → one of `N`, `NE`, `E`, `SE`, `S`, `SW`, `W`, `NW`,
index `floor((h + 22.5) / 45) mod 8`.

## Rendering

- Inline (fixed height, like the health card: 108 pt/dp body + 28 footer): title "Sensors", and up to
  four tiles: the first four readings present, in this order: `activity`, `motion`, `orientation`,
  `heading_deg`, `altitude_m`, `pressure_hpa`, `light_lux`, `proximity`.
- Footer: the snapshot time ("As of 14:05", device time zone) and "↻ Refresh", which sends the prompt
  `Refresh my sensor readings.` (card action `sendPrompt`).
- Full screen: every reading present, in the same order, with its label.
- Altitude follows the locale (feet in the US, Liberia and Myanmar, else metres); heading shows the
  degrees and the compass point (`182° S`); pressure shows whole hPa; light whole lux.

## Fixtures (`fixtures/`, tested on iOS and Android, local date-times parsed in UTC)

| File | Expect |
|---|---|
| `valid.json` | every reading: walking, moving, portrait, heading 182, pressure 781.4, altitude 2241, light 320, near; time 2026-10-10T20:05:00Z |
| `at_limit.json` | exactly 4096 bytes; valid (same readings as `valid.json`, unknown `pad` key ignored) |
| `oversize.json` | 4097 bytes → invalid |
| `partial.txt`, `future_version.json` | invalid (code block) |
| `malformed.json` | well-formed JSON whose readings all have the wrong type → no reading survives → invalid |
| `cases.json` | `cases`: `{name, block, valid, expect, time_ms}`; `expect` holds every reading (null = absent), `time_ms` the parsed `time`; invalid cases have neither |
| `classify.json` | `orientation`: `[[x, y, z], result or null]`; `motion`: `[rms, result or null]`; `compass`: `[heading, point]` |
