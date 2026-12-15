# Senko chat maps contract (v1)

Shared by `apple-maps` (iOS), `android-maps` (Android), backend `/v1/maps/*`,
and both chat renderers. Change it here first, then on every platform.

## Route file — `senko://maps/r_<12 hex>.json`

```json
{"v":1,"id":"r_0123456789ab","mode":"walking",
 "distance_m":1699,"duration_s":435,
 "polyline":"<encoded polyline, precision 6>",
 "from":{"lat":19.4326,"lon":-99.1332,"title":"Zócalo"},
 "to":{"lat":19.4352,"lon":-99.1412,"title":"Bellas Artes"},
 "steps":[{"instruction":"Walk west on the walkway.","distance_m":73}]}
```

iOS stores it at `Library/SenkoChat/senko/<sessionId>/maps/<id>.json`;
Android at `<filesDir>/chat-maps/<id>.json` (`RouteFiles.hostDir`). The Android dir is
app-private and host-side only: it is not inside the PRoot rootfs (readable before PRoot
boots, survives rootfs resets) and not bind-mounted into the sandbox (the agent cannot
rewrite routes). `android-maps` writes it from the host; the chat card reads it.

Renderers must treat `polyline` as untrusted: decoders stop at truncated or over-long
(>11 byte) varints, never overflow-trap, and drop points outside lat [-90,90] / lon [-180,180].

## Map block (fenced code block, language `map`)

```json
{"routes":["senko://maps/r_0123456789ab.json"],
 "pins":[{"lat":19.4326,"lon":-99.1332,"title":"Zócalo","subtitle":"Start","symbol":"flag"}],
 "camera":{"lat":19.43,"lon":-99.13,"span_m":2000},
 "style":"standard"}
```

All keys optional; a block with no valid routes and no valid pins renders nothing.
Limits: ≤3 routes (regex `^senko://maps/r_[0-9a-f]{12}\.json$`), ≤50 pins,
title/subtitle ≤80 chars (truncated), body ≤16384 bytes, lat ∈ [-90,90], lon ∈ [-180,180].
`style`: `standard` | `satellite` | `hybrid` (Android ignores non-standard).
The fence language is matched case-insensitively (`map`, `Map`, `MAP`).
`camera`: `lat`/`lon` required; `span_m` ∈ [10, 20000000], defaults to `2000` when absent
or null (both platforms); an invalid camera is dropped and the map fits its content instead.

## Normalized route response (backend `/v1/maps/route`, Android backends)

```json
{"mode":"walking","from":{"lat":0,"lon":0,"title":""},"to":{"lat":0,"lon":0,"title":""},
 "routes":[{"distance_m":1699,"duration_s":435,"polyline":"...","steps":[{"instruction":"...","distance_m":73}]}]}
```

## Normalized search response (backend `/v1/maps/search`, Android backends)

```json
{"query":"cafe","results":[{"name":"Mixue","address":"Calle Francisco I. Madero, …","lat":19.4333,"lon":-99.1343,"category":"cafe"}]}
```

## Command output additions (`apple-maps` / `android-maps`, inside `data`)

- `route`: existing `distance_km`, `duration_minutes`, `steps` (first route) plus
  `route_refs` (array), `alternatives` (`[{distance_km,duration_minutes}]`, excludes first),
  `map_block` (string, a complete fenced block ready to paste).
- `search`: existing `results` (each with `lat`/`lon`) plus `map_block` with one pin per result.

## Error codes

Command errors are `{"ok":false,"error":{"code":…,"message":…}}`; on Android `invalid_args`
exits 2 and the rest exit 1.

`android-maps`:

| Code | Commands | When |
|---|---|---|
| `invalid_args` | all | missing `--query` (search) or `--from`/`--to` (route/eta) |
| `location_denied` | search | no `--lat/--lon` and location permission denied |
| `unsupported_mode` | route, eta | `--mode` not driving/walking/cycling; checked before geocoding. For `transit` the message carries a Google Maps transit link (`origin`/`destination` as `lat,lon` or URL-encoded text) |
| `not_found` | route, eta | `--from`/`--to` address could not be geocoded |
| `route_not_found` | route, eta | the router found no route |
| `upstream_error` | all | provider unreachable, HTTP error or malformed response |
| `internal_error` | all | unexpected failure |
| backend codes below | all | subscriber proxy errors not recovered by falling back to direct providers |

`apple-maps` (iOS) uses `invalid_args` and `internal_error`; MapKit failures are reported
with MapKit's message.

`search --limit` is clamped to 1..20 on Android (the backend rejects values outside it).
With a center (`--lat/--lon` or the device location), search is restricted to a ~5 km
viewbox (`bounded=1`); if nothing is inside, it retries once worldwide.

Backend `/v1/maps/*` (HTTP status, `error.code`):

| Status | Code | When |
|---|---|---|
| 400 | `invalid_point` | `from`/`to`/`lat`,`lon` not `lat,lon` or out of range |
| 400 | `unsupported_mode` | route `mode` not driving/walking/cycling (clients reject transit first) |
| 402 | `subscription_required` | no active entitlement |
| 422 | (validation) | `q` empty/over 200 chars or `limit` outside 1..20 |
| 429 | `rate_limited` | per-user maps rate limit exceeded |
| 502 | `route_not_found` | Valhalla found no route |
| 502 | `upstream_error` | Valhalla/Nominatim unavailable or malformed |
