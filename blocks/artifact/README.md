# `artifact` block contract (v1)

Model-authored card that links to something the agent made: a file in the chat's sandbox (a web app, report,
image, document…) or a web page, such as a local server it started. Tapping "Open" shows it in the in-app
preview, the same as tapping a chat link to it. No native command emits it. Listed in
[../README.md](../README.md) ("Registered fences"). Platforms: iOS, Android. `maxBytes` 4096.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules"); `url` uses its "Source URL" rules.

```json
{"title":"Trip planner","description":"Interactive itinerary with map and budget","path":"/var/senko/workspace/trip/index.html"}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | **Required**. Trimmed, empty → block invalid, cut to 80 |
| `description` | string | Optional. Trimmed, empty → absent, cut to 200 |
| `path` | string | Optional. See "Path"; invalid → absent |
| `url` | string | Optional. Track "Source URL" rules; invalid → absent. Ignored when `path` is valid |

The block is renderable only when `title` is valid and `path` or `url` is valid.

**Path.** Not trimmed. At most 512 characters, starts with `/var/senko/`. The rest splits on `/` into at least
two segments, each non-empty, not `.` or `..`, without `\` or control characters (U+0000–U+001F, U+007F).
The first segment is one of `workspace`, `attachments`, `shared`, `mounts`.

**Open URL.** For a path: `senko://` + first segment + `/` + the other segments, each percent-encoded
(UTF-8 bytes, keeping only `A-Z a-z 0-9 - . _ ~`, uppercase hex), joined by `/`
(`/var/senko/workspace/My Trip/index.html` → `senko://workspace/My%20Trip/index.html`). For a URL: the URL.
Opened with `openURL` like a tapped chat link (in-app file preview or web preview).

**Kind** (icon), from the lower-cased text after the last `.` of the last path segment:
`html htm` → web; `png jpg jpeg gif webp heic svg` → image; `mp4 mov m4v webm` → video;
`mp3 m4a wav aac ogg flac` → audio; `pdf doc docx xls xlsx ppt pptx key pages numbers csv` → document;
`md markdown txt json log` → text; `py js ts swift kt sh css c cpp h java go rs rb` → code; else file.
A `url` is always web. **Subtitle**: the last path segment, or the URL's host (with `:port` when present).

## Card

Fixed height: kind icon, title, subtitle, description (up to two lines, when present), and an "Open" button;
error line for a failed open. No commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `title`,
`description` (null = absent), `kind`, `subtitle`, `open` (the open URL).
