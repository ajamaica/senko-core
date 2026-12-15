# `contact` block contract (v1)

Model-authored card for one person or place (a business, venue or address the agent looked up), with
Call, Email, Directions and Website buttons. No native command emits it. Listed in
[../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android. `maxBytes` 4096.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules"); `url` uses its "Source URL" rules.

```json
{"kind":"place","name":"Café Tacuba","subtitle":"Mexican restaurant","phone":"+52 55 5521 2048",
 "address":"Tacuba 28, Centro, Mexico City","hours":"Open today 08:00–23:30",
 "url":"https://cafetacuba.com.mx","lat":19.4361,"lon":-99.1379}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `kind` | string | Exactly `person` or `place` (lowercase, no trimming). Anything else, wrong type or missing → `place` |
| `name` | string | **Required**. Trimmed, empty → block invalid, cut to 80 |
| `subtitle` | string | Optional (role, company, category). Trimmed, empty → absent, cut to 80 |
| `phone` | string | Optional. See "Phone"; invalid → absent |
| `email` | string | Optional. See "Email"; invalid → absent |
| `address` | string | Optional. Trimmed, empty → absent, cut to 200 |
| `hours` | string | Optional. Trimmed, empty → absent, cut to 120 |
| `url` | string | Optional. Track "Source URL" rules; invalid → absent |
| `lat`, `lon` | number | Optional. JSON numbers (not booleans or strings), `lat` in [-90, 90], `lon` in [-180, 180]. Both must be valid, else both are absent |

**Phone.** Trimmed, at most 32 characters, only ASCII digits, space, `-`, `.`, `(`, `)`, and `+` as the
first character only; 3–20 digits. Shown as written (trimmed). Dial URL: `tel:` + `+` (when the phone
starts with `+`) + its digits.

**Email.** Trimmed, at most 254 characters, exactly one `@`. Local part 1–64 characters of
`A-Z a-z 0-9 . _ + -`. Domain: at least two dot-separated labels, each non-empty and using only
`A-Z a-z 0-9 -`. URL: `mailto:` + the email.

## Directions

Shown when `address` or coordinates are present. `ENC(x)` percent-encodes the UTF-8 bytes of `x`,
keeping only `A-Z a-z 0-9 - . _ ~` (uppercase hex). `LAT`/`LON` are written with exactly 6 decimals,
`.` separator (`19.436100`, `-99.137900`).

| Case | iOS | Android |
|---|---|---|
| address, no coordinates | `maps://?q=ENC(address)` | `geo:0,0?q=ENC(address)` |
| address and coordinates | `maps://?q=ENC(address)&ll=LAT,LON` | `geo:LAT,LON?q=ENC(address)` |
| coordinates only | `maps://?ll=LAT,LON&q=ENC(name)` | `geo:0,0?q=LAT,LON(ENC(name))` |

## Card

- Fixed height from the parsed block: icon (person or pin), name and subtitle; address (up to two lines),
  hours; then one row of buttons in this order, each only when its data exists: Call (dial URL), Email
  (`mailto:`), Directions, Website (`url`). Every button is an `openURL` action; a failure shows in the
  error line.
- No full-screen view, no commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise
`kind`, `name`, `subtitle`, `phone`, `email`, `address`, `hours`, `url` (null = absent), `dial`, `mailto`,
`maps_ios`, `maps_android` (null = no button).
