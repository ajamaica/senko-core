# `document` block (v1)

A Word document in the Documents folder, as a native card. Emitted by the `senko-docs`
command (its `card` field), never written by the model: the system prompt tells the model to
paste the `card` field verbatim. Listed in [../README.md](../README.md) ("Registered fences").
The command is specified in `src/shared/docs/SPEC.md`, "Agent tool and Draft with Senko" B and G.

````
```document
{"v":1,"path":"/var/senko/shared/Documents/Q3 Report.docx","title":"Q3 Report","preview":"Revenue grew…","words":523}
```
````

## Parsing rules

**Top level.** `maxBytes` is 4096 UTF-8 bytes of the body; exactly 4096 is accepted, 4097 is not.
The body must be one complete JSON object (no trailing text; leading and trailing JSON whitespace
is allowed). A partial, unparsable, non-object or oversize body renders as a code block. Unknown
keys are ignored.

`v` is absent, or a JSON number equal to `1` (`1` and `1.0` are accepted). Present with any other
value (`2`, `0`, `1.5`, `"1"`, `true`, `null`) the block is invalid. Booleans are not numbers.

**Text.** "Trimmed" removes Unicode `White_Space` characters from both ends: U+0009–U+000D,
U+0020, U+0085, U+00A0, U+1680, U+2000–U+200A, U+2028, U+2029, U+202F, U+205F and U+3000.
"Cut to N" keeps the first N Unicode code points (scalars on iOS, code points on Android). A cut
text is not trimmed again.

| Field | Type | Rules |
|---|---|---|
| `path` | string | **Required.** See below. Anything else (missing, not a string, a bad path) makes the block invalid. |
| `title` | string | Trimmed, cut to 120. Missing, not a string, or empty after trimming → the file name without its `.docx`. |
| `preview` | string | Optional. Trimmed, cut to 280. Not a string, or empty after trimming → absent. |
| `words` | number | Optional. An integer from 0 to 2147483647, written without a fraction or exponent. Anything else (negative, `1.5`, `1e3`, `"5"`, `true`) → absent. |

**`path`.** It must:
- start with `/var/senko/shared/Documents/`;
- be followed by a file name `F` that contains no `/` and no NUL (U+0000);
- end with `.docx`, compared ignoring ASCII case;
- have a stem (`F` without its last 5 characters) that is non-empty and not `.` or `..`.

So `..`, a subfolder, another folder (`/var/senko/workspace/x.docx`), a `senko://` link, a
relative path or a `.doc` file all make the block invalid, and it renders as a code block. The
path is taken as written: no percent-decoding, no Unicode normalization.

## Card

- Fixed height: **132 pt/dp**.
- A document icon, the title (one line, truncated at the end), up to 3 lines of preview, and
  "N words" ("1 word" for one; hidden when `words` is absent), with an **Open** button.
- **Open** calls the existing `openURL` card action (see [../README.md](../README.md), "Card
  actions") with `senko://shared/Documents/` + the percent-encoded `F`: every UTF-8 byte outside
  the RFC 3986 unreserved characters (`A–Z a–z 0–9 - . _ ~`) is written `%XX` with uppercase hex,
  so a space is `%20`. This is the same text as the command's `link` field. Chat routes such a
  link to the Senko Docs editor.

## The fence text

`DocsCard.fence(path:title:document:)` (both platforms) writes exactly:

````
```document
{JSON}
```
````

with no newline after the closing fence. `JSON` is one line with keys in this order and no spaces:

1. `"v":1`
2. `"path"`: the path as given.
3. `"title"`: the title, trimmed, cut to 120 and trimmed again; when that is empty, the file name
   without its `.docx`.
4. `"preview"`: the body's plain text (below), trimmed, cut to 280 and trimmed again. Left out when
   it is empty.
5. `"words"`: the number of tokens in the body's plain text separated by `White_Space`.

Strings are escaped the same way on both platforms: `"` → `\"`, `\` → `\\`, U+0008 → `\b`,
U+000C → `\f`, U+000A → `\n`, U+000D → `\r`, U+0009 → `\t`, any other character below U+0020 →
`\u00XX` with lowercase hex. Everything else, `/` and non-ASCII included, is written as is.
Parsing the fence text gives back the same title and preview.

**Plain text** (`DocsCard.plainText`): the body blocks (the document minus its trailing section
properties, SPEC A.1) in order, each paragraph's text, including the paragraphs of table cells, row
by row and cell by cell; Preserved blocks are skipped. A paragraph's text is its runs' text, with
U+0009, U+2028 and U+000C each turned into a space; pictures and preserved inlines (chips) are left
out. Paragraphs whose text is empty are skipped, and the rest are joined with single spaces.

## Fixtures (`fixtures/`, tested on iOS and Android)

| File | Expect |
|---|---|
| `valid.json` | the example above: title "Q3 Report", preview "Revenue grew…", 523 words, link `senko://shared/Documents/Q3%20Report.docx` |
| `minimal.json` | only `path` (`/var/senko/shared/Documents/Notes.docx`): title "Notes", no preview, no words |
| `cases.json` | `{"cases": [{"name", "body", "valid", "title"?, "preview"?, "words"?, "link"?}]}`. `body` is the fence's body text. A valid case gives the parsed `title`, `preview` (null when absent), `words` (null when absent) and `link`. It covers `..`, a subfolder, `/var/senko/workspace/x.docx`, a `senko://` path, `.DOCX`, an empty stem, NUL, bodies of 4096 and 4097 bytes, every `v` form, title and preview trimming and cutting (with a character outside the BMP at the cut), and every `words` form. |
