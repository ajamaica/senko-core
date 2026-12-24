# Senko Docs: document model, WordCraft and the agent tool

Senko Docs runs on WordCraft, a Rust word processor built into `libsenko_core`. The Rust core
(`src/shared/core/docs/`, ABI `wd_call` in `src/shared/core/include/senko_docs.h`) opens, saves, lays
out and edits documents with WordCraft's model, and runs the agent tool's document work ("Agent tool
and Draft with Senko") and the Markdown export. It is normative for both apps through the wrappers
(`DocsEngine.swift`, `DocsEngine.kt`); the Docs editor on each platform draws WordCraft's pages and
runs WordCraft's commands. Swift and Kotlin read no OOXML themselves (`scripts/tests/check_docs_no_ooxml.py`).
Conformance: "Conformance" below.

## WordCraft round trip (the Rust core)

What happens to a document that the Rust core opens and saves as `.docx`. Measured in
`docs/design/docs-wordcraft/quality-report.md` (D1) on Senko's fixtures and WordCraft-made files;
**no file saved by Word, Pages or Google Docs was measured** (the user declined to supply them), so
real-world losses may be larger.

- **Kept:** the text of every story (body, headers, footers, notes, comments) through repeated
  saves; paragraph and character formatting WordCraft models; lists and their definitions; tables,
  including merged and nested ones; pictures; comments; tracked changes (as revisions); fields,
  including citation managers' fields whose result is ordinary text; hyperlinks and bookmarks;
  section properties.
- **Regenerated:** every XML part. WordCraft writes the package anew, so no part of a foreign file
  stays byte-identical (only an unchanged image or `_rels/.rels` may). It adds `docProps/app.xml`
  (application "WordCraft"), `docProps/core.xml`, `word/settings.xml` and a theme when they are
  missing. Ids are renumbered and runs with equal formatting merged. A second save of a file saved
  once is byte-identical, except for an encrypted file (new salt) and `.doc` conversions.
- **Dropped:** markup WordCraft doesn't model: the East Asian font slot (`w:rFonts/@w:eastAsia`,
  `w:lang/@w:eastAsia`), a run's second (high ANSI) font, theme colour links (the literal colour
  stays), Pages' row shading (`w:tblPrEx`), content controls (their text stays), Word's paragraph ids
  (`w14:paraId`), Pages' font table and theme (replaced), the source application's name. A Wingdings
  `w:sym` stays a private-use character in a Wingdings run.
- **Changed:** Pages' default tab stop 0 → 720 twips; a document without a compatibility mode is
  written at mode 12.

No part of a package is kept byte-for-byte unless WordCraft writes it so. The user accepted this (§7.1).

## List editing

Bullets, Numbering, Increase Indent and Decrease Indent are WordCraft's `para.bullets`, `para.numbering`,
`para.indent` and `para.outdent`, as Word behaves: each turns its list on or off for the selected
paragraphs, and in a list the indents change the level. Return, Backspace and Tab in a list are
WordCraft's typing (Tab at the start of an item demotes it, Shift+Tab promotes it). Each command is
one undo step. WordCraft writes the list definitions it needs.

## Image insertion

1. **Insert › Photo, Camera or Files.** The picked bytes are prepared off the main thread
   (`DocImageImport`): a PNG or JPEG whose long edge is at most 4096 px and which is upright is kept
   as is; anything else is re-encoded as JPEG at quality 0.85 with a long edge of at most 2048 px.
   A picture that can't be read says "This picture can't be read." and changes nothing.
2. The picture goes in at the caret (in place of the selection) with WordCraft's `insert.picture`,
   at a width of its pixel width × 0.75 points (96 dpi), at most 468 points (the 6.5 in text width of
   a Letter page), keeping its proportions. One undo step.
3. **A selected picture** (a tap on it) shows its handle and its actions: Alt Text (`picture.altText`,
   empty removes it), Replace (Photo Library or Files) and Delete. Dragging the handle resizes it
   with `picture.size`, proportions kept, as one undo step.

## Table editing

1. **Tables are WordCraft's.** Every table, merged and nested ones included, is edited in place on the
   page: the caret goes into a cell like any other text.
2. **Keys in a table:**
   - Tab moves to the next cell (row-major) with its text selected, as Word does; in the last cell
     it adds a row and moves into it. Shift-Tab moves to the previous cell; in the first cell it does
     nothing. These are Next Cell and Previous Cell ("Wide layout, ribbon, shortcuts and pointer" 7).
   - Ctrl+Tab and Ctrl+Shift+Tab are the platform's keyboard navigation, never a cell move.
   - Return adds a paragraph in the cell, and other typing is WordCraft's.
3. **Row and column commands:** Insert Row Above, Insert Row Below, Insert Column Left, Insert Column
   Right, Delete Row, Delete Column and Delete Table (WordCraft's `table.*`), each one undo step. They
   are on the ribbon's Table tab, on the format sheet's Insert tab, and in a secondary click's menu,
   while the caret is in a table.
4. **Insert › Table** is a rows × columns picker, 1–20 rows × 1–10 columns, default 3 × 3. It inserts
   WordCraft's `insert.table` at the caret and puts the caret in the first cell. On a phone the format
   sheet closes; the side panel stays open.
5. **Find and replace** search the cells too, in document order (WordCraft's `edit.find`).
6. **The text of a table** (the page's accessibility value on iOS): a row per line, a tab between
   cells, a cell's paragraphs joined with a space.

## Accessibility

1. **The page.** On iOS the page is one element whose value is the body's text (a table's rows as in
   "Table editing" 6) and which takes text input (`UITextInput`). On Android it is an editable text
   node with the body's text and selection; `ACTION_SET_SELECTION` moves WordCraft's caret.
2. **Lines.** While VoiceOver or TalkBack runs, the page is one element per line, read in order. A
   heading's first line carries the header trait (iOS, with the headings rotor) or is a heading
   (Android). Activating a line puts the caret at its start; its "Move Caret to End of Line" action
   puts it at the end.
3. **Make Larger and Make Smaller** are actions on the page (and Primary+= / Primary+-), within the
   page scale's limits; they change the display only.
4. **A selected picture**'s Alt Text, Replace and Delete are labelled buttons, and are in its menu.
5. **Controls.** Every control in the editor chrome has a spoken label, and toggles report their state:
   - the top bar and the keyboard row;
   - the format sheet or panel, its Table commands included;
   - the find bar and the Draft card;
   - the Documents screen.

## Wide layout, ribbon, shortcuts and pointer

1. **Wide windows.** A window is wide when, on iOS, its horizontal and vertical size classes are both regular, and, on Android, it is at least 600 dp wide and at least 480 dp tall (`OfficeLayout.isWideWindow`). Phones in landscape, the Fold cover screen and narrow iPad windows are not wide.
2. **Page geometry.** The page is WordCraft's first page: its width W and its text column's left and right margins L and R, in twips (a Letter page, W = 12240, L = R = 1440, until WordCraft has laid the document out).
3. **Zoom.** The editor draws a Word point as 1.35 screen points (points or dp) times a zoom z. The page's natural width is P = W / 20 × 1.35. For a window of width w, z = min(1, (w − 48) / P), rounded down to a multiple of 0.01 (after adding 10⁻⁹). The window uses the **page view** when it is wide and z ≥ 0.75; otherwise it uses the phone layout, with every rule from before this section. z depends only on w and W, not on the keyboard or the window's height.
4. **The page view.**
   - The canvas draws WordCraft's pages, centered on a grey canvas, at the zoom z.
   - The zoom is display only. It never changes the document, WordCraft's revision, the undo history, the selection or the save state. The PDF and Markdown exports are the same at any zoom. A new zoom is applied 150 ms after the last window change.
   - The whole canvas is one scroll surface. The wheel, the trackpad and touch scroll it vertically anywhere, the grey sides included. Nothing scrolls sideways, and nothing zooms.
   - Pinned by the `"page"` cases in `layout/cases.json`.
5. **Chrome in the page view.**
   - **No format sheet or side panel.** A ribbon sits under the top bar.
   - **Ribbon tabs:** Home, Insert and Styles, plus Table while the caret is in a table. When the caret leaves the table with Table selected, Home is selected.
   - **Ribbon controls:** each tab shows the format sheet's own controls (Table: the seven commands of "Table editing" 3) in one row, in the sheet's order and groups.
   - **Overflow** (`OfficeRibbonFit`, `ribbon/cases.json`): when the row doesn't fit, whole groups from the end move into a More (⋯) menu. When not even the first group fits beside More, its items move into More one by one, from the end.
   - **The top bar** is Done, Undo, Redo, Draft with Senko, Find, Share and More (Rename, Document Info, Delete). There is no Format button.
   - **The keyboard bar** shows only while no hardware keyboard is attached.
   - The title row, the find bar, the banners and the Draft card follow the phone layout's rules.
6. **Switching layouts.** Moving between the phone layout and the page view (a rotation, a resize, a fold or unfold) keeps the text, the selection (in a table too), the undo history and the save state.
   - An open format sheet or side panel closes, and the ribbon shows the tab Format showed. Actions queued for after the sheet closes run once.
   - The ribbon's popovers close without applying anything.
   - A hardware keyboard attaching or detaching only shows or hides the keyboard bar.
7. **Shortcuts** (`shortcuts/cases.json`, normative). "Primary" is ⌘ on iOS and Ctrl on Android, and Alt is ⌥.

   | Command | Keys |
   |---|---|
   | Bold, Italic, Underline | Primary+B, Primary+I, Primary+U |
   | Strikethrough | Primary+Shift+X |
   | Subscript | Primary+= |
   | Superscript | Primary+Shift+=, or Primary++ |
   | Undo | Primary+Z |
   | Redo | Primary+Shift+Z; on Android also Primary+Y |
   | Find and Replace | Primary+F (opens the find bar) |
   | Select All | Primary+A (the platform's) |
   | Align Left, Center, Align Right, Justify | Primary+L, Primary+E, Primary+R, Primary+J |
   | Bullets | Primary+Shift+L |
   | Increase Indent, Decrease Indent | Primary+], Primary+[ |
   | Heading 1, 2, 3 | Primary+Alt+1, 2, 3 |
   | Normal | Primary+Shift+N, or Primary+Alt+0 |
   | Next Cell, Previous Cell | Tab, Shift+Tab, in a table ("Table editing" 2) |

   - **Matching.** A key matches by its own character on the current layout, without Shift, Alt or the primary modifier (UIKit's `charactersIgnoringModifiers`; Android's `KeyCharacterMap.get(keyCode, 0)`), and by the exact set of Primary, Shift and Alt.
   - **Same as the button.** Each shortcut runs the same editor command as its button: the same change, one undo step, and nothing (no undo step) when the button would be disabled, such as Undo with nothing to undo.
   - **Where they work.** In both layouts, whenever the page has focus, and on Android through the Activity when a ribbon button has it. While an input method composes, the keys are its own. On Android a held key acts once, except Undo and Redo.
   - **Not bound:** no other key combination is an Office shortcut. There is no Primary+K, because links aren't editable.
   - **Discoverability:** iOS key commands carry their localized titles (the ⌘-hold overlay). Android lists them in the keyboard shortcuts helper (Meta+/) under localized group names. Alternates (Primary++, Primary+Alt+0) are not listed.
8. **Pointer.**
   - **Pointer shapes:** an I-beam over the pages (a line of body text long on iOS). A highlight (iPadOS) or a hand (Android) over the buttons of the top bar, the ribbon and the keyboard bar. A diagonal resize pointer over a selected picture's handle. The arrow over the grey canvas. There is no resize pointer anywhere else.
   - **A secondary click** on the pages moves the caret there (unless it is inside the selection) and opens the text menu (Cut, Copy, Paste, Select All; on Android also the document's Undo and Redo when they can run).
     - On a picture, the picture is selected first, and the menu adds Alt Text, Replace and Delete.
     - In a table, the menu adds the seven table commands, disabled as on the Table tab.
   - **A mouse drag** selects text; the wheel scrolls the pages up and down, over the canvas too, and nothing scrolls sideways.
9. **Accessibility.** The page view keeps "Accessibility" 1–5. Every ribbon control and the More menu has a spoken label, toggles report their state, and the tabs are tabs.

## Agent tool and Draft with Senko

Normative for the `senko-docs` agent command (iOS native offload, Android offload tool) and Draft with Senko in the editors. The document work (block ids, reading, outlining, edits, creating from Markdown, the Markdown export) runs in the Rust core through `wd_call` actions 17-26 (`WD_READ_BLOCKS` … `WD_DRAFT_TEXT`, contracts in `senko_docs.h`; rules in `src/shared/core/docs/engine/src/ai/`). The command layer (arguments, permissions, the Documents folder, editor routing, output strings, the card) stays in Swift and Kotlin (`DocsCommand`, `DocsCard`). Pinned by `wordcraft/ai/`, the `ai` list of `senko-core-abi-cases.json`, and `agent/` (the help text, name matching and output strings of the command layer).

**Engines.** `senko-docs` runs `create`, and `read`, `outline`, `edit`, `append` and `export` on a document no editor has open, on the Rust core (`DocsEnvironment.openCore`; `export --to pdf` is `WD_SAVE_AS pdf`). The Docs editor is WordCraft's: a document open in it is read, edited and exported (`export --to pdf` is `WD_SAVE_AS pdf`) through the editor's own core session (`DocsOpenDocument.coreSession`), so the agent sees what the editor shows, unsaved typing included, and an edit is prepared, written and committed as one step on that session (one "Senko Edit" undo step; typing waits for it). Ask Senko (the shared chat panel, phase 5) runs on the editor's session too: Senko's edits land live, and a message's changes are folded into one "Senko Edit" undo step (`WD_HISTORY_MARK` at Senko's first change, `WD_HISTORY_SQUASH` when the message ends; the panel's Undo takes it back while the document is unchanged since). The editors no longer use Draft (section H). Share and Document Info read the session (`WD_SAVE_AS pdf`, `WD_MARKDOWN`, its text).

### Rules

These rulings settle what the sections below leave open.

1. `senko-docs` works only on documents directly in the Documents folder (B.1).
2. A block id is `{index}-{h}` (A.2). Ids are positional: an insertion above a block makes every later id stale, and `edit` refuses it.
3. `edit` is atomic: ids are resolved against the document as it was before the first op, ops apply in order, and any failure changes nothing (D.3, D.4).
4. Protected blocks can't be replaced or deleted (D.7): paragraphs or tables that hold a picture, a labelled object, a tracked change or a field. `set_style` and `set_run_props` still work on them.
5. Permission: one "Documents" entry, default Ask Once, checked at the dispatch site only for `create`, `edit`, `append` and `export` (B.11). iOS gives commands a per-command default level and a flag for permissions checked at dispatch.
6. No stdin: `--ops`, `--markdown` and `--from-markdown` take a guest file path (B.2).
7. `create` never overwrites: it takes the first free name and reports the real path (B.3).
8. A document open in an editor is read and edited through the editor, unsaved typing included. `open` refuses with `busy` when a different document is open (B.8, F).
9. An agent edit to an open document is one undo step "Senko Edit" on the editor's session, with a 6-second "Updated by Senko" banner (F.2, F.4); a document is saved with a prepared edit (`WD_PREPARE_AGENT_EDIT`, then `WD_COMMIT_EDIT` once the file is written).
10. The Draft preview stays inside the draft card: nothing streams into the canvas, and nothing is applied, autosaved or undoable until Keep (H.6, H.8).
11. Draft modes come from the selection (H.2). Summarize inserts after the selection and never replaces it. `WD_DRAFT_REQUEST` decides the target.
12. The Markdown dialect (E): `---` is a page break; heading, Quote and ListParagraph styles are set only when the document defines them; code fences become Courier New paragraphs; a table's header row is bold; `[TEXT](URL)` is a hyperlink both ways.
13. The Draft model is the first agent-loop entry, as a new chat routes it: no tools, thinking off, at most 4,096 output tokens (H.4, H.5). iOS applies the AI data-sharing consent gate; Android has none in this phase.
14. Draft attachments: up to 3; photos only to image-capable models; `.txt`, `.md`, `.csv`, `.json` and `.docx` (as Markdown) text, 8,000 characters each; PDFs refused (H.4, H.10).
15. The card is a tool-emitted ```` ```document ```` fence: the tool prints the `card` field and the system prompt tells the model to paste it (B.10, G).
16. This section is the one normative description of the agent tool; there is no separate `agent-tool.md`.
17. `export` defaults `--out` to `/var/senko/workspace/NAME.{pdf|md}`, replacing an earlier export there (B.7).
18. `senko-docs` runs on the main thread (main actor / `Dispatchers.Main`), serialized with the editor; the core's calls run on its own worker thread.

### A. Addressable blocks and ids

1. The **body** is the document's top-level blocks (`Document::body` in WordCraft). WordCraft keeps the last section's properties apart, so every top-level paragraph and table is addressable; a paragraph that ends an earlier section carries that section break with it (D.12).
2. Body block `i` (0-based) has the id `{i}-{h}`, where `h` is the first 6 lowercase hex digits of SHA-256 over the block's JSON in WordCraft's own serialization (`serde_json` of `wordcraft_doc::Block`: text, runs and their formatting, paragraph properties, inline objects, the section break it ends, tables with their grid, rows and cells). For example: `0-3f2a9c`. Equal blocks hash alike. An open document keeps the hashes of the blocks it last read, so paging with `--from`, or reading again after an edit, hashes only the blocks that are new (pinned by the core's `reading_on_hashes_only_the_blocks_that_are_new` test).
3. A document is read **as it is now**:
   - If it is open in a Senko editor, that is the editor's current document (unsaved edits included) with the session's package.
   - Otherwise, it is the file on disk. The same file read twice, or saved and opened again, gives the same ids.
4. Pinned by `wordcraft/ai/ids.json`.

### B. The `senko-docs` command

```
senko-docs list
senko-docs create  <path> [--template blank|letter|resume|report] [--from-markdown <file>]
senko-docs read    <path> [--format markdown|json] [--blocks <id,…>] [--from <id>]
senko-docs outline <path>
senko-docs edit    <path> --ops <file>
senko-docs append  <path> --markdown <file>
senko-docs export  <path> --to pdf|md [--out <path>]
senko-docs open    <path>
common: --help, -h, --compact, -q/--quiet
```

1. **`<path>`** names a document directly in the Documents folder:
   - It can be `/var/senko/shared/Documents/NAME.docx`, `senko://shared/Documents/NAME.docx` (percent-decoded once), or a bare `NAME` or `NAME.docx` that contains no `/`.
   - `.docx` is compared ignoring case, and a bare name without it gets `.docx` appended.
   - `NAME` must be non-empty, contain no `/`, and not be `.` or `..`.
   - Anything else is `outside_documents`. For every command except `create`, a path that is not an existing regular file is `not_found`.
   - **Lookup.** The name is matched against the folder's entries: an entry with exactly the same code points first; otherwise the one entry whose NFC, Unicode-lowercased name equals the request's. When several entries match that way and none exactly, it is `not_found`, naming them ("'X' matches several documents that differ only in case: A, B. Use the exact name.", names in NFC, ordered by their NFC UTF-8 bytes, then as written). `create` doesn't look up: it takes its title from the name as written, so a case-only clash gets the next free name. Pinned by `agent/name-cases.json`.
   - The command works on the entry actually on disk: its file is what is read, written and passed to the editor check (`openDocument`), so every spelling of an open document reaches its editor. Platforms compare resolved files there.
   - A symbolic link in the folder counts only when it resolves to a file directly in the folder; otherwise it is `outside_documents`.
   - File names in the output (`path`, `title`, `link`, the card) are in Unicode NFC on both platforms, since Apple file URLs hand back decomposed names.
2. **Input files** (`--ops`, `--markdown`, `--from-markdown`) are absolute guest paths, resolved by the platform:
   - iOS: `noff_resolve_host_path`.
   - Android: `PRootKernel.resolveSessionHostPath(sessionId, …)`, then `PRootKernel.resolveHostPath`.
   - The file must be UTF-8 and at most 1 MiB; otherwise `invalid_args`.
   - `-` (stdin) is not accepted.
3. **`create`:**
   - The title is the sanitized `NAME` ("Documents folder").
   - The file is `DocumentStore.create(title, template)`, from the template named by `--template` (default `blank`). It takes the first free name, so it never overwrites.
   - With `--from-markdown`, the template's body is replaced by the imported blocks (section E), and the section properties are kept (on the core: `WD_SET_MARKDOWN` on the template, then the saved bytes). If the import yields no blocks, the body is one empty paragraph.
   - The result follows D.11 (no trailing table, no touching tables).
   - Output: `{path, title, link, card, blocks, words}`, where `blocks` is the number of body blocks.
4. **`read`** outputs `{path, title, format, content}`:
   - **`--format markdown`** (the default): `content` is the text of section C.
   - **`--format json`**: `content` is `{"blocks":[{"id", "block"}]}`, where `block` is the block's canonical JSON ("Canonical JSON").
   - **`--blocks a,b`**: only those blocks, in document order. Ids are separated by commas and trimmed; an empty list is `invalid_args`. Any id that isn't current is `stale_ids`.
   - **`--from a`**: only block `a` and the blocks after it (of those `--blocks` chose, when given). An empty id is `invalid_args`; one that isn't current is `stale_ids`.
   - **Size.** `content` holds whole blocks, in order, up to 12,000 code points (of the section C text with its blank lines, or of each block's JSON), and always the first block. When blocks are left out, **`next`** is the id of the first one: the agent continues with `--from next`. Pinned by the core's `read_paging` test (`limit` in the request lowers the cap for tests only).
5. **`outline`** outputs `{path, title, blocks: [{id, type, style?, list?: {kind, level}, text}]}`:
   - `type` is `paragraph` or `table`.
   - **`text`:**
     - **Paragraph:** its run text (pictures and other objects add nothing), with tabs, line breaks and page breaks each turned into a space.
     - **Table:** its cells' text ("Table editing" 6) with tabs and newlines turned into spaces.
     - It is then trimmed and cut to 80 code points.
6. **`edit`** applies section D. **`append`** is one `insert_after` on the last body block, or on `start` when the body is empty. Both output `{path, title, link, card, blocks, changed}`, where `changed` holds the ids, in the new document, of every inserted, replaced or restyled block.
7. **`export`:**
   - **`--to md`:** the file is the Markdown export ("Markdown export"; `WD_MARKDOWN` on the core).
   - **`--to pdf`:** WordCraft's PDF (`WD_SAVE_AS pdf`), of what the editor shows when the document is open.
   - **`--out`** defaults to `/var/senko/workspace/NAME.md` or `.pdf`. It must not be in the Documents folder (a guest path under `/var/senko/shared/Documents/`, or one whose resolved parent is inside it), so an export can never replace a document; that is `invalid_args`. It must resolve on the platform, and its parent folder must exist. An existing file there is replaced.
   - Output: `{path, out, link}`, where `link` is the `senko://` form of `out` (`/var/senko/` becomes `senko://`, each path segment percent-encoded as in B.9). `link` is left out when `out` isn't under `/var/senko/`.
8. **`open`** shows the document in the Senko editor:
   - Output: `{path, title, opened: true}`, plus `already_open: true` when it was already showing.
   - If a different document is open in an editor: `busy` ("Another document is open in the editor. Ask the user to close it first.").
   - If another screen covers the app, so the editor can't be shown: `busy` ("Another screen is open in Senko, so the editor can't show. Ask the user to close it first."), never `opened`.
   - The Documents screen (Home › Office) doesn't count as covering the app: with nothing over it, the document opens in its editor, on top of Documents.
9. **`link`** is `senko://shared/Documents/` + the file name, percent-encoded: every byte outside RFC 3986 unreserved characters is encoded, so a space is `%20`.
10. **`card`** is the exact fence of `src/shared/blocks/document/README.md`, built by `DocsCard.fence`. **`words`** is the number of whitespace-separated tokens in the body's plain text, the text that `DocsCard` uses for the preview (both defined in that README). `DocsCard.parse` is the shared parser of the README's rules.
11. **Permission:**
    - `create`, `edit`, `append` and `export` are **writes**. Before running one, the platform checks the permission "Documents": iOS command `senko-docs`, Android tool `documents`. The default is Ask Once, and the user can change it in Settings › Permissions.
    - `list`, `read`, `outline` and `open` never check.
    - A denial is `permission_denied`, using the platform's usual message and exit code.
12. **Output shape:**
    - The `data` object is the same on both platforms.
    - iOS wraps it in `noff_json_envelope("senko-docs", action, data)`. Android prints it as is (`OffloadOutput.formatBody`).
    - Errors use `noff_json_error` on iOS and `{"error": code, "message": …}` on Android.

| Code | When | Exit |
|---|---|---|
| `invalid_args` | unknown subcommand or flag, missing value, unreadable input file | 2 |
| `outside_documents` | rule B.1 | 2 |
| `not_found` | no such document | 1 |
| `unsupported` | a file WordCraft refuses (not a Word document, encrypted) | 1 |
| `stale_ids` | "Document changed, run `senko-docs read` again" (exact), followed by the ids | 1 |
| `invalid_ops` | section D.1–D.6 | 2 |
| `protected_block` | section D.7 | 1 |
| `unknown_style` | section D.8 | 1 |
| `busy` | rule B.8 | 1 |
| `io_error` | the document, a template or an export couldn't be read or written | 1 |
| `permission_denied` | rule B.11 | platform's |

13. **Arguments.** The first argument other than `--compact`, `-q` and `--quiet` is the subcommand; those output flags are left to the platform. `--help` or `-h` anywhere, or no subcommand, gives the help text with exit 0 (`action` "help"). An option is written `--name value` or `--name=value`, at most once; `--` ends the options, so every later argument is positional (a document named `-draft` is `senko-docs read -- -draft`), and output and help flags after it are positional too; any other argument starting with `-` (but not `-` alone) is an option, and an option the subcommand doesn't take is `invalid_args`. Checks run in this order: arguments, the path (B.1), the document's existence, the input files, then the command. `action` is the subcommand as written.
14. **Messages** are the same text on both platforms. Pinned, with every output's `data`, by `wordcraft/ai/command-cases.json` (each case gives the files in the folder, the input files, the editor's answer to `open` (`show`), the arguments and the expected exit, action, code, message and data), and the help text by `agent/help.txt`.

### C. Reading as Markdown

For each body block, in order, the output has:
- the line `<!-- b:ID -->`;
- the block's text;
- one blank line.

The output ends with a single newline. An empty body reads as empty text.

The block's text is the "Markdown export" of that one block, with these differences:
- **Labelled objects** (C.1) are written in place as `[[preserved: LABEL]]`; pictures stay `![ALT]()`, where ALT is escaped and defaults to `image`.
- **Empty paragraphs:** a paragraph that would export nothing is written `(empty)`.
- Hyperlinks, tracked changes and fields read as their visible text, as in the export: links as `[TEXT](URL)`, tracked insertions as text, tracked deletions left out.

1. **Labels.** Content Senko keeps but can't edit as text is an inline object in WordCraft's model. Its label:

   | Object | Label |
   |---|---|
   | Picture | `Image: ALT`, or `Image` |
   | Chart / SmartArt | `Chart[: ALT]` / `Diagram[: ALT]` |
   | Shape | `Text box` (with text), `Ink` (an ink stroke), else `Shape` |
   | Group | `Drawing canvas` or `Group` |
   | Field (simple) | its result, trimmed, or `Field` |
   | Footnote / endnote reference | `Footnote` / `Endnote` |
   | Comment (WordCraft writes the reference where the range ends) | `Comment` |
   | Equation | `Equation` |
   | Ruby | its base text, or `Ruby` |
   | Other kept markup | its text, else the text of its `w:t` elements, else `Content` |

   Bookmarks, comment range starts, the two ends of a field whose result is ordinary text, the two ends of a content control and the two ends of an editable range (`w:permStart`, `w:permEnd`) are invisible markers: no label, nothing written. An alignment tab (`w:ptab`) reads as a tab.

Pinned by `wordcraft/ai/read/<fixture>.md` for every fixture.

### D. Edit operations

1. **The ops file** is `{"ops": [...]}` or a bare array:
   - It holds 1 to 200 ops. Each op is an object with an `op` field.
   - Unknown fields of an op are ignored. A key of `props` that the op doesn't take is `invalid_ops`, naming the op, the key and the keys the op takes (`op 2: set_run_props has no props.fontSize. It takes: bold, italic, …`): a misspelt property is never reported as a change. A wrong type or a missing required field is `invalid_ops`, naming the op by its 1-based number.
2. **The ops:**
   - `{"op":"insert_after","id":ID|"start","markdown":S}`
   - `{"op":"replace","id":ID,"markdown":S}`
   - `{"op":"delete","id":ID}`
   - `{"op":"set_style","id":ID,"style":S|null}`
   - `{"op":"set_run_props","id":ID,"props":{…}}`
   - `{"op":"set_para_props","id":ID,"props":{…}}`
   - `{"op":"set_list","id":ID,"kind":"bullet"|"number"|"none","level"?:0..8,"restart"?:bool}`
   - `{"op":"set_table_props","id":ID,"props":{…}}`
   - `{"op":"insert_image","id":ID|"start","data":BASE64,"width"?:PT,"height"?:PT,"alt"?:S,"align"?:ALIGN}` (the CLI host also accepts `"path"` to a guest image up to 20 MiB and expands it to base64 `"data"` before passing ops to the core)

   Each key present in `props` sets that property; `null` clears it (the run or paragraph falls back to its style). Accepted `set_run_props` values:
   - `bold`, `italic` and `strike` are booleans.
   - `underline` is `single`, `double` or `none`.
   - `size` is an integer number of half-points, from 2 to 3276.
   - `font` is a non-empty string of up to 64 code points.
   - `color` is 6 hex digits (written uppercase) or `auto`.
   - `highlight` is one of `yellow green cyan magenta blue red darkBlue darkCyan darkGreen darkMagenta darkRed darkYellow darkGray lightGray black white none`.

   Accepted `set_para_props` values (paragraphs only): `align` (`left|center|right|justify`), `space_before`, `space_after`, `indent_left`, `indent_right`, `indent_first` (points), `line_spacing` (multiplier > 0), `shading`, `border_bottom`, `border_left` (6 hex digits), `keep_next`, `page_break_before` (booleans).
   Lengths in points are rounded to twips (1/20 pt) and `line_spacing` to 240ths, as a `.docx` holds them, so the block keeps its id once the file is saved and opened again (A.3). For the same reason right-to-left text in the Markdown an op, `create`, `append` or Draft's Keep brings is marked as WordCraft's `.docx` writer saves it: a run is split where the direction of its characters changes (the Unicode Bidirectional Algorithm's levels), and the right-to-left pieces are marked right-to-left, with the language of their script (`he-IL`, `ar-SA`, `syr-SY`, `dv-MV`) unless the run or its styles name one.
   Accepted `set_table_props` values (tables only): `columns` (array of positive widths in pt), `header_row` (boolean), `header_shading` and `stripe_shading` (6 hex digits or `null`), `borders` (`all|horizontal|none`).

   Any other value is `invalid_ops`.
3. **Atomic.** Every op is validated and applied to a copy. Any failure leaves the document, and the file, unchanged.
4. **Ids:**
   - Ids are resolved against the document before the first op.
   - Ids that aren't current are `stale_ids`, and the error lists them all, in op order, each once (the core sends them as `ids`; the command layer writes them after the message). `start` is only for `insert_after`; on any other op it is `invalid_ops`, not a stale id.
   - Using an id that an earlier op in the same call deleted or replaced is `invalid_ops` ("op N: block ID was removed by op M").
5. **Order.** Ops apply in array order. Several `insert_after` ops on the same anchor insert in that order: each goes after the previous insertion.
6. **Markdown** becomes blocks by section E. A `replace` or `insert_after` whose Markdown yields no blocks is `invalid_ops` ("use delete").
7. **Protected blocks:**
   - A block is protected when it holds, first in document order (cells row by row), one of: a picture or labelled object (C.1); a **tracked change** (a run with an insertion, deletion or formatting change, or a paragraph with a tracked property, numbering or mark change), label `Tracked change`; a **field** whose result is ordinary text (its markers, or text inside it), label `Citation` for `ADDIN` (Zotero, Mendeley, EndNote), `CITATION` and `BIBLIOGRAPHY` fields, else `Field`; a **content control** whose content is locked or isn't typed text (a check box, a drop-down list, a picture control: its markers, or text inside it), label `Content control`. A field or such a content control that spans paragraphs protects every paragraph it covers. Any other content control (rich text, plain text, combo box, date, building block, repeating section) is ordinary text between two invisible markers, and an edit keeps the markers around the text as it keeps a bookmark's.
   - `replace` and `delete` on a protected block are `protected_block`, naming the label ("op N: block ID holds LABEL and can't be replaced").
   - `set_style` and `set_run_props` work on protected blocks and keep their links and revision marks.
   - `insert_after` may anchor on any block.
8. **`set_style`:**
   - It applies to paragraphs only; a table is `invalid_ops`.
   - `null` removes the style.
   - Any other value must be the id of a paragraph style the document defines. Otherwise the error is `unknown_style`, listing up to 20 available ids, in the stylesheet's order.
   - A list paragraph keeps its list.
9. **`set_run_props`** applies to every run of the paragraph, or of every cell paragraph of a table (nested tables included).
10. **New blocks:**
    - When `insert_after` anchors on a list paragraph or `replace` replaces a list paragraph, and the new Markdown starts with a list of the same kind (bullet or numbered), the new list continues the anchor's list (`numId`) instead of allocating a fresh list. Otherwise inserted and replacement blocks get new lists from the document's numbering (one new multilevel list per list the Markdown starts). When `replace` continues the list of the paragraph it replaces, that paragraph's level is the level of an item with the first item's indent, and deeper items of the Markdown go below it: a nested item replaced with what the agent read of it (indent included), or with an item written at the margin, stays at its level. A number written on a continuing item changes nothing: the item takes the number of its place.
    - New paragraphs have no properties but those the Markdown gives.
    - **Code lines.** A code line ("Markdown export") that was inserted, or that got another block after it (an insertion, or the deletion of the block that followed), takes the spacing of its place: no space after it when a code line follows, 6 pt when it ends the code block. So a block edited line by line stays one block. A line whose spacing changes counts as changed.
11. **No trailing table, no touching tables.**
    - If the body would end with a table, an empty paragraph with no properties is appended ("Table editing" rule 7).
    - Two adjacent tables get an empty paragraph with no properties between them, since Word would otherwise merge them.
    - If the body would be empty, it is one empty paragraph with no properties.
    - Such an added paragraph counts as inserted, so its id is in `changed`.
12. **Section breaks.** A replaced paragraph that ended a section passes the break to the last new block when that is a paragraph, else to an empty paragraph after the new blocks. A deleted one passes it to the paragraph before it when that ends no section; otherwise an empty paragraph takes its place. Such a paragraph counts as changed.
13. **Bookmarks and ranges.** A bookmark whose two ends are both in a replaced block is kept around the first place its text appears in the new top-level paragraphs; when the text is gone, the bookmark goes with it; an empty bookmark is kept at the start of the new blocks. A range marker whose other end lies outside the removed block (a bookmark spanning paragraphs, a comment's range start) is moved so the range stays whole: a start to the start of the new blocks (replace) or of the next block (delete), an end to the end of the new blocks or of the previous block. A block that takes a marker counts as changed.
14. **Merged and nested tables** are readable as flattened Markdown tables, and a `replace` rebuilds them from the Markdown table the agent sends: merged cells become separate cells and a nested table becomes the cell's text. `set_run_props` keeps their structure.
15. **No change, no step.** An edit that leaves the document equal makes no undo step and keeps the revision (its `changed` list is still reported).

Pinned by `wordcraft/ai/edit-cases.json` (the shared cases with the new ids) and `wordcraft/ai/protection-cases.json` (tracked changes, links, bookmarks and escapes). Each case gives a fixture, the ops, and either the expected Markdown read after the edit, or the expected error code. A case may also give the `changed` ids, or the error's `ids`.

### E. Markdown import (the dialect the model writes)

`import::blocks(markdown, target, allocate)` in the Rust core follows these rules.

1. **Normalizing.** A leading BOM is dropped, characters XML 1.0 forbids are dropped (anything but U+0009, U+000A, U+000D, U+0020–U+D7FF, U+E000–U+FFFD and U+10000–U+10FFFF, so U+000C too), CRLF and CR become LF, and trailing spaces are trimmed from each line (two or more are a hard break first, rule 3). U+FFFC (which marks objects in WordCraft's text) is dropped from text. Indent width: a space counts 1 and a tab counts 4.
2. **Line kinds**, in priority order:
   - **Fence.** ```` ``` ```` or `~~~` (3 or more, after any indent, with optional info) starts a fence, which runs to the matching close or to the end. The close is a line of only the same character, at least as many, after any indent. A fence indented at least as far as the last list item's text belongs to that item and closes no list, so the next item goes on with its number; any other fence closes every open list. Each line inside, less up to as many leading spaces and tabs as the opener had, is one paragraph with `indent_left = 12pt`, `#F5F5F5` shading, `space_after = 0pt` (6pt on the last line), and a single run with `font = "Courier New"` and literal text; an empty line is an empty paragraph.
   - **Heading.** `#{1,6}` + space + text, after up to 3 spaces. Trailing `#`s are dropped when a space precedes them (so `C#` stays). Levels 1, 2 and 3+ map to the styles `Heading1`, `Heading2` and `Heading3`. A line that is only 3 or more `=` (after up to 3 spaces) right under the lines of a plain paragraph makes that paragraph a level 1 heading (a setext heading); anywhere else it is text. A line of `-` is never an underline: it is a page break.
   - **Page break.** A line that is only 3 or more of the same `-`, `*` or `_` (after up to 3 spaces; spaces allowed between them) becomes a page-break paragraph: one run with text U+000C.
   - **Quote.** `>` (after up to 3 spaces) + optional space + text gives style `Quote`. Consecutive quote lines of the same depth join into one paragraph; a `>` line with no text ends it.
     - **Nested quotes.** Each further `>` (with its optional space) is one more level, up to 9: `> > text` is a quote paragraph of its own, never joined to the lines of another depth, with `indent_left` = 24 pt for each level past the first.
     - **Lists in a quote.** When what follows the `>`s is a list item (rule 5), the line is that item, in the style `Quote` (`ListParagraph` when the document has no `Quote`); its indent is counted after the `>` and its one space. Items inside a quote and items outside never share a list. Other blocks (headings, fences, tables) are not read inside a quote: they are its text.
   - **List item.** An indent, then `-`, `*`, `+`, or a Unicode bullet (`•`, `◦`, `▪`, `‣`, `–`) and a space/tab (bullet), or 1–9 digits, then `.` or `)`, and a space/tab (number; an explicit starting number other than 1 sets `start_overrides` for that level). Leading `[ ] ` / `[x] ` / `[X] ` after a bullet marker becomes `☐ ` / `☑ `.
     - Nesting level is tracked with an indent stack (capped at 8), so 2-space, 3-space, 4-space, and tab indents each step one level without skipping levels.
     - A following line that isn't blank or a list item, and is indented at least as far as the item's text (the indent, the marker and the spaces after it), continues the item, joined with a space.
   - **Table.** A line starting with `|` (after up to 3 spaces), followed by a separator line made of `|`, `-`, `:` and spaces that has at least one `|` and one `-`. Separator markers (`:---`, `:---:`, `---:`) set column paragraph alignment.
     - The header row may also be written without its outer pipes (`Name | Value`), when it has an unescaped `|` and the separator line under it has as many cells.
     - The table runs until a line that doesn't start with `|` (one written without outer pipes: until a line with no unescaped `|`). Cells are split on unescaped `|`; the outer pipes are dropped and each cell is trimmed. `\|` is the cell's `|`, in a code span too.
     - The column count is the header's (at most 10). Short rows are padded with empty cells. No text is lost: in a row with more cells than columns, the cells from the last column on are joined into the last cell with ` | `.
     - A table holds at most 200 rows, the header included. Further rows continue in another table with the same column count, every 200 rows, with an empty paragraph between two tables. The table spans the target's text width (its last section's; 468 pt without a document) in equal columns, in the `TableGrid` style when the document defines it, else with single borders on every edge. Each cell gets one paragraph of inline text.
     - Runs in the header row (the first row of the first table) are bold, `row.props.header` is set, and header cells get `#F0F4F8` shading.
   - **Blank.** Ends the current paragraph.
   - **Anything else** is paragraph text. Consecutive lines join with one space.
3. **Inline text:**
   - **Emphasis:** `**x**` and `__x__` are bold, `*x*` and `_x_` italic, and `~~x~~` strike. A delimiter opens when followed by a non-space and closes when preceded by a non-space (a space is U+0020 or a tab). `_` counts only when not between two letters or digits (general categories L and Nd). An unmatched delimiter is literal text.
     - A run of `*` or `_` is read as `**` pairs and then one single; a run of `~` as `~~` pairs, a single `~` being literal.
     - Each closer takes the nearest unmatched opener of the same delimiter, and the text between gets that formatting. Openers between them stay open, so `***x***` is bold and italic.
   - **Literal text:** `` `x` `` is literal text rendered in `Courier New` with `#F3F4F6` shading (a code span closes at the next run of exactly as many backticks; unclosed backticks are literal). When the code has a space on both sides and is not only spaces, one space is taken off each side, so code can start or end with a backtick. `\` before ASCII punctuation is an escape.
   - **Breaks:** `<br>`, `<br/>`, `<br />` and a literal U+2028 become WordCraft's line break, U+000A. So does a hard break: a line of a paragraph, a quote or a list item that ends with two or more spaces, or with a `\` that isn't escaped itself, when another line of the same paragraph follows (the next line then joins without a space). At the end of the paragraph the spaces are dropped and the `\` stays text.
   - **Links:** `[TEXT](URL)` is a hyperlink: TEXT's runs get `link = URL` (with backslash escapes removed), in the `Hyperlink` character style when the document defines it. TEXT runs to the first unescaped `]`, which `(` must follow at once; URL runs to the `)` that closes that `(`, so it may hold balanced unescaped parentheses (`https://en.wikipedia.org/wiki/Rust_(programming_language)`). A title after the URL (`URL "Title"`, `URL 'Title'`, `URL (Title)`) is left out, and `<URL>` loses its angle brackets. A link to a bookmark is `#NAME`. `![alt](url)` inserts no picture (the import fetches nothing; pictures come in with `insert_image`): its alt text stays as plain text, with backslash escapes removed and no emphasis read in it. With no alt text nothing stays, and when it had a space on both sides (or started the text) only one is kept.
   - **HTML:** the entities `&amp;`, `&lt;` and `&gt;` are decoded. Any other HTML stays as literal text.
4. **Styles.** Paragraph styles are set only when the document defines them. `ListParagraph` goes on list items. Without `Heading1`–`Heading3`, a heading is a plain paragraph whose runs are bold.
5. **Lists:**
   - **Which list an item joins.** Walk the items in order and keep, for each level, the list that is open at that level. An item at level L of kind K joins the list open at L when that list's kind is K; otherwise, if an ancestor level already has an open list of kind K (and no explicit custom start number is requested), it shares that multilevel `numId` at level L. Otherwise it gets a new nine-level list of K (`allocate`), and that becomes the list open at L.
   - **Closing open lists.** An item closes every open list deeper than its level. A non-list block closes them all.
   - **Loose items.** After a blank line that follows a list item (or follows such a paragraph), a line that is indented at least as far as the last list item's text and is not itself a list item, fence, heading, quote, table or page break starts a paragraph that continues that item. It has no numbering and the style `ListParagraph` when the document defines it (otherwise no style). Its following lines join it as usual. It does not close any open list.
   - **No numbering.** When `allocate` gives no list (`WD_PARSE_MARKDOWN` with `"numbering": false`), the item becomes a plain paragraph whose text starts with `• ` or `N. `, where N is its 1-based position among the consecutive items at that level.
6. **Inline import** (Draft's inline mode):
   - The whole answer becomes one run sequence.
   - Blank lines are dropped, and the other lines are joined with one space.
   - Each line's leading heading, quote and list markers are dropped. Table pipes are kept as text.
   - Every run starts from `base`, and the bold, italic, strike and links from the Markdown are added on top.
7. **Empty input.** Empty or whitespace-only input yields no blocks.

Pinned by `wordcraft/ai/markdown-import.json` through `WD_PARSE_MARKDOWN` (each case gives the Markdown, the styles, `hasTableGrid`, and the expected canonical JSON; lists are numbered 100, 101, … in the order they start, or not at all with `"numbering": false`; a case with `"mode": "inlines"` gives a `base`).

**Cost.** Import is linear in the input's length: each `]` search, each `(`'s closing `)`, each code span's closing run and each closer's opener (one stack per delimiter) is found without rescanning, and emphasis is marked with difference arrays.

### F. Documents open in the editor

1. **Never behind the editor.** While a document is open in a Senko editor (`OfficeOpenDocuments` has its model), `senko-docs` reads and edits it through that editor's WordCraft session (`DocsCanvasCore`), unsaved typing included. The edit is prepared on that session, the editor's `DocumentSession` writes the prepared file (no autosave races it), and the edit is committed; typing waits for it.
2. **Applying an edit.** An edit is applied as **one undo step named "Senko Edit"** (`WD_AGENT_EDIT` on the editor's session). First, an input method's composition is committed and the find bar closes.
3. **Caret.** WordCraft keeps the caret: a caret before the changed blocks stays where it is, one after them shifts with them, and one inside them moves to the start of the first new block.
4. **The banner.** "Updated by Senko" with **Undo** shows for 6 seconds and hides on the next local edit. While it shows, the agent's step is the latest one, so its Undo is the editor's Undo.
5. **Conflicts.** During a save conflict the edit is still applied in the editor; the conflict stays until it is resolved, as with typing.
6. **What counts as open.** A document that opened read-only (preview), or that is being deleted, is not open.
7. **Undo of AI edits.** On both platforms, Draft's Keep and an agent edit are each one step in the editor's ordinary undo history. Redo restores them.

### G. The document card

The fence, its parsing and its Open action are defined in `src/shared/blocks/document/README.md`.

### H. Draft with Senko

**Retired in the apps (phase 5).** Ask Senko on the chat panel replaced the draft card in both editors: Senko edits the document live through `senko_docs_edit`, and each message is one "Senko Edit" undo step (see "Engines" above). Nothing below runs in the apps now. `WD_DRAFT_REQUEST`, `WD_DRAFT_KEEP` and `WD_DRAFT_TEXT` stay in the core and its conformance cases only; this section is kept as their contract.

Draft runs on the editor's WordCraft session: `WD_DRAFT_REQUEST` (H.2 mode and target from WordCraft positions, H.4 messages with BEFORE and AFTER exported only as far as the limits need; an inline selection is sent as inline Markdown, links included, and one that touches a tracked change or a field is refused as `protected_block`), `WD_DRAFT_KEEP` (H.8: one undo step "Draft with Senko"; inline mode takes the first selected character's formatting only, never its link or revision marks, and keeps bookmarks; Keep is refused as `stale` when the target paragraph's text or objects changed, or for a blocks target when the blocks changed at all), `WD_DRAFT_TEXT` (the prompt, H.6 split, H.7 clean, the messages) and `WD_PARSE_MARKDOWN` (the preview).

1. **Entry points:**
   - The Senko logo in the keyboard accessory row, and the Senko logo in the format sheet's header, open the draft card. Both are labelled "Draft with Senko".
   - The target follows the body selection while no request runs. Selection changes are coalesced (about 150 ms), so typing with the card open costs no whole-document pass per keystroke; a request always takes the selection as it is when it starts.
2. **Mode,** decided by WordCraft from the selection when the request starts (`WD_DRAFT_REQUEST`):
   - **inline:** the selection lies inside one paragraph, doesn't cover all its text and contains no table, picture or chip. The result replaces the selected characters (other content of that paragraph is untouched).
   - **insert:** the selection is collapsed; or it is not inline and either the selection or any paragraph it touches contains a table, picture or chip. The selection then collapses to its end. The result goes after the caret's paragraph, or replaces that paragraph if it is empty.
   - **blocks:** any other selection. The result replaces the whole paragraphs the selection touches, which therefore never hold a table, picture or chip.
3. **Quick chips** (inline and blocks modes only):

   | Chip | Instruction |
   |---|---|
   | Rewrite | `Rewrite the selected text. Keep its meaning, language and approximate length.` |
   | Shorten | `Make the selected text about half as long. Keep the key points.` |
   | Expand | `Expand the selected text with more detail, about twice as long.` |
   | Fix grammar | `Fix spelling, grammar and punctuation in the selected text. Change nothing else.` |
   | Change tone › T | `Rewrite the selected text in a T tone.` T is one of `professional`, `friendly`, `confident`, `casual`. |
   | Summarize | `Summarize the selected text in a few sentences.` The summary is **inserted after** the touched paragraphs and never replaces them. |

   A typed prompt with a selection is the instruction itself.
4. **The request** has no tools and thinking off, with `maxTokens = min(4096, the model's maximum output)`.
   - **System prompt**, exactly:
     `You are Senko, writing inside a Word document. Reply with only the text to put in the document, in Markdown: # ## ### headings, paragraphs separated by a blank line, **bold**, *italic*, ~~strike~~, - bullets, 1. numbered items (two spaces of indent per level), tables with | pipes |, and --- for a page break. No code fences around the answer, no preamble, no closing remarks. Write in the language of the instruction unless it asks for another.`
   - **User message, insert mode**, exactly:
     `Document so far (Markdown; ⟦cursor⟧ marks where your text goes):\n\n{BEFORE}⟦cursor⟧{AFTER}\n\nInstruction: {INSTRUCTION}`
   - **User message, inline and blocks modes**, exactly:
     `Document context (Markdown; ⟦selection⟧ marks the selected text):\n\n{BEFORE}⟦selection⟧{AFTER}\n\nSelected text:\n\n{SELECTED}\n\nInstruction: {INSTRUCTION}`
   - **The placeholders:**
     - `BEFORE` is the last 6,000 characters of the Markdown export of the body blocks before the target.
     - `AFTER` is the first 2,000 characters of the export of the blocks after it.
     - `SELECTED` is the export of the touched blocks (blocks mode) or the selected characters (inline mode). It may be at most 12,000 characters; WordCraft reports a larger selection (`selectionTooLong`), which disables the chips and the send button and shows "Select less text (up to about 12,000 characters)." until the selection changes.
     - "Characters" in this section are Unicode code points (scalars on iOS), so both platforms cut at the same place.
   - **Attachments** are appended as `\n\nAttached file {NAME}:\n{TEXT}`, each text cut to 8,000 characters. Photos go as image parts, and only to models that accept image input; otherwise their chip says "This model can't see pictures" and they're left out.

   Pinned by `draft/requests.json`: the system prompt, the limits, every chip's instruction, the messages, the `BEFORE` and `AFTER` cuts, and the cases of H.6 and H.7.
5. **The model** is the first agent-loop entry that outputs text, with `sessionId` nil. It is reached the way the chat reaches it:
   - iOS: `AIChatViewModel.makeAgentProvider(for:)` + `streamAgentMessage`, which applies the AI data-sharing consent.
   - Android: `ProviderFactory.create`, after the OAuth refresh, + `streamMessage`.

   With no entry, the card says "Set up a model in Settings to draft with Senko.". On iOS, while `SenkoSessionStore.shared.isPreparing` is true, it says "Getting ready…" instead. A request whose model (or its provider or key) was removed after the card opened fails with the same message (a typed not-ready error, never the provider's text).
6. **Preview.** While streaming, the card previews the answer and nothing touches the document:
   - `WD_DRAFT_TEXT`'s split (the apps' former `OfficeDraftText.split`) returns the text up to the last blank line (complete blocks, imported with a preview allocator) and the partial rest (shown as plain text). CRLF becomes LF first; a blank line is empty or only spaces and tabs; the complete part loses its trailing white space. With no blank line, everything is partial.
   - Stop, closing the card, Done and the app going to the background all cancel the request.
7. **Cleaning.** `WD_DRAFT_TEXT`'s clean (the apps' former `OfficeDraftText.clean`):
   - turns CRLF into LF and trims;
   - if there are at least two lines, the first is a fence opener (3 or more backticks with an info string that has no backtick, or 3 or more tildes), the last is only the same character, at least as many times, and no line in between is such a closer (a single fence wraps the whole answer), drops both; two separate code blocks are left as they are;
   - trims again.
8. **Keep** applies the cleaned answer to the request's target as **one undo step named "Draft with Senko"** (`WD_DRAFT_KEEP`):
   - In inline mode, the runs take the first selected character's formatting.
   - If the target changed since the request started (the touched paragraphs' text or objects, or the selected characters), nothing is applied (`stale`), and the card says "The document changed. Retry?".
   - **Retry** sends the same request again. **Discard** drops the preview.
   - An answer that cleans to nothing shows "Senko didn't write anything. Retry?".
9. **Errors** (network, consent declined, provider error) show inline in the card, and the document is unchanged.
10. **📎 attach:** up to 3 photos or files (`.txt`, `.md`, `.csv`, `.json`, or `.docx` exported by WordCraft, `WD_MARKDOWN`). Other types are refused with "Senko can read text, Markdown and Word files here."
    - The extension decides. A file without one is read as text when its type is `text/plain`, `text/markdown`, `text/x-markdown`, `text/csv` or `application/json` (Android also `text/comma-separated-values`), and refused otherwise.
    - The file picker offers only those types: plain text, Markdown, CSV, JSON and Word (iOS's picker also shows types that conform to plain text, such as source code, which are then refused). The photo picker offers images.
    - A photo that can't be decoded is refused with "This photo couldn't be read."
    - A `.docx` is read off the main thread; the limit of 3 is checked again once it is read. **🎤** uses the chat's inline voice input, writing into the prompt field.
11. **Short windows.** A window under 480 pt (iOS) or dp (Android) tall, measured without the keyboard, is short; the keyboard showing or hiding never changes this. In a short window the composer goes on one row (+ · field · mic · send), the preview is capped at 120, and the keyboard is dismissed after a send. On the row the field keeps at least 160 pt/dp; where that isn't left, the parts stack. The prompt's text survives a rotation on both platforms. Per platform:
    - **iOS:** the tiles sit in the row, or in a strip above it when they would leave the field less than 160 pt. A rotation moves the field without rebuilding it, so it also keeps its focus. The card's bottom stays above the keyboard, prediction strip included. The chips and the composer never scroll. The preview and status lines keep at least 120 pt (or their natural height): when that doesn't fit, the card grows up over the page, and only a window too short for even that makes them scroll lower. On one row with the chips, Close shares the chips' row (the title row is left out), so the card fits under the top bar of a landscape phone.
    - **Android:** the tiles always sit in a strip above the row. While Draft is open over the keyboard, the title row hides. Everything between the card's header and the composer (the preview, the status lines, the notices, the chips and the tiles' strip) scrolls when the card has less room than it needs, so Close and the composer's buttons stay on screen.

## Markdown export

Used for `senko-docs export --to md` (`WD_MARKDOWN`), Draft's context, a `.docx` attached to Draft, and block by block by the agent tool's `read` ("Agent tool and Draft with Senko" C). Lossy by design. (WordCraft's own `WD_SAVE_AS` "md" is a different writer, not this one.)

- Blocks are processed in order. A block that exports nothing (a skipped paragraph, a table with no rows) is ignored entirely. Each exported block is separated from the previously exported one by a blank line, except that two list paragraphs in a row are separated by a single newline. The output ends with one newline, or is empty when nothing is exported.
- Inline text (used by paragraphs, list items and table cells): runs whose own formatting has `bold`, `italic` or `strike` set to true are wrapped in `**`, `*` and `~~`; style formatting is ignored. Runs whose converted text is empty are skipped and do not affect markers. Emphasis is nested with as few markers as can be: a marker stays open while the text keeps it (bold, bold italic, bold is `**a *b* c**`), one that must close around another is opened again after it, and when several open at once with nothing later to decide, they open in the order `**`, `*`, `~~`. A marker opens right before text and closes right after it: the white space where the formatting changes is written outside the markers (`**a** b`, never `**a **b`), and white space alone decides no marker. The export never writes a closing and an opening `*` with only `**` between them and no white space, which would read as `**` pairs. So the export reads back, through section E, as the same bold, italic and strike on the same text; only white space next to a change may lose them. A link, a picture, a chip and the end of the text close all open markers.
- **Code.** A run in `Courier New` with `#F3F4F6` shading (a code span of section E), with no break in it, is written as a code span: its text as it is, unescaped, between backticks, one more than the longest run of backticks in it, with a space on each side when the text starts or ends with a backtick or has spaces on both sides. In a table cell its `|` is written `\|`. A paragraph with `#F5F5F5` shading, no style and no list, whose text is all in `Courier New` with no object, link or break (a line of a fence of section E, an empty one included), is a code line: consecutive code lines, up to and including the first one with space after it (the last line of a code block), are written as one fence of backticks (at least three, more than any run in the code), each line as it is, so two code blocks in a row are two fences. The agent's read (C) writes one code line as a fence of its own.
- **Hyperlinks** are `[TEXT](URL)`: consecutive runs with the same link target form one link; TEXT is their inline text (emphasis inside the brackets), URL the target with `\`, `(` and `)` backslash-escaped, so it reads back exactly. A link to a bookmark in the document is `#NAME`; an external link with an anchor is `URL#NAME`.
- Characters `` \ * _ ` [ ] ~ < > | & `` are backslash-escaped. WordCraft's line break (U+000A) becomes `<br>`, page and column breaks (U+000C, U+000E) are dropped, and tabs stay tabs. Text deleted with tracked changes is left out; inserted text is ordinary text.
- **Symbol fonts.** A symbol-font character (`w:sym`, a private-use character U+F020–U+F0FF in WordCraft's text) is written as its Unicode equivalent: Symbol by Adobe's Symbol encoding, Wingdings for its common bullets, shapes, faces, arrows and check marks. Any other private-use character (U+E000–U+F8FF) is written U+FFFD. The same mapping applies to the outline and the card's plain text.
- A picture becomes `![alt]()` with the alt text escaped (alt defaults to `image`). Other objects are omitted (the agent's read writes them as chips).
- A list paragraph (numbering set on it or by its style, naming a level the document's numbering defines) is `"  " × level` + `- ` (a bullet level) or `N. ` + its inline text, with no further escaping or skipping. N is the number the item shows, whatever the list's number format (`c)` is `3. `): WordCraft's list counters, run once over the whole body (table cells included) for an export or a read, so a list that starts at 5, or that goes on after another block, is written with its real numbers and reads back with them (E.5). The agent's read (C) writes the same numbers.
- **An item's own blocks.** After a list item, a paragraph in the `ListParagraph` style with no list of its own (a loose item's paragraph, E.5) is written indented by the width of the item's indent and marker (`"  " × level` + `- ` or `N. `), and so is a code block when the item's list goes on after it (the next list paragraph, with only code lines and such paragraphs in between, is in the same list). They read back as blocks of the item, which close no list. A code block the list doesn't go on after is written at the margin. The agent's read doesn't indent: it writes one block at a time.
- Any other paragraph: if its text consists only of page breaks, and there is at least one, it becomes `---`. Otherwise its inline text is computed. If that text starts with `#`, `-` or `+`, a backslash is inserted before it; if it starts with ASCII digits followed by `.` or `)`, a backslash is inserted before that character. If the result is empty or only spaces and tabs, the paragraph is skipped. Otherwise the style, matched case-sensitively, adds a prefix: `Title` and `Heading1` → `# `, `Heading2` → `## `, `Heading3` → `### `, and `Quote` → `> `, written once more for each 24 pt of the paragraph's own left indent (a whole number of them, at most 8): a quote in a quote (E.2). A list paragraph in the style `Quote` is `> ` + its list line.
- A table becomes a GFM table: the first row is the header, then a separator row with `---` in each column, then the remaining rows. Every row has as many cells as the widest row; short rows are padded with empty cells (a merged cell counts once). A cell is the inline text of its non-empty paragraphs, those of tables nested in it included, joined with `<br>`.

Pinned by `wordcraft/ai/export/<fixture>.md`.

## Documents folder

Documents live in `/var/senko/shared/Documents` in the agent's Linux view. On iOS
that is the App Group's `SenkoFileProvider/shared/Documents`, which the Files app
shows. On Android it is `filesDir/senko-global/shared/Documents`, which
SenkoDocumentsProvider exposes. `DocumentStore` lists the regular files there
whose extension is `.docx` (compared case-insensitively), skipping folders and
names that start with `.`. They are ordered by modification date, newest first,
then by title ascending. Sanitizing a title works on Unicode code points and
applies these steps in order:

1. Replace `/`, `:`, `\`, U+0000–U+001F (which includes tab and newline),
   U+007F–U+009F, U+2028 and U+2029 with `-`.
2. Strip: drop leading spaces and dots, and trailing spaces. A space is a code
   point of general category Zs.
3. Drop one trailing `.docx`, case-insensitively.
4. Keep the first 120 code points.
5. Keep the longest prefix whose UTF-8 encoding is at most 200 bytes, so the
   name fits the 255-byte filename limit of filesystems such as ext4.
6. Strip again, as in step 2.
7. If nothing is left, use `Untitled`.

A new, imported, renamed or duplicated document gets the first free name among
`Title.docx`, `Title 2.docx`, `Title 3.docx`…, where names are compared after
Unicode default lowercasing. When renaming, the document's own current name
doesn't count as taken, so a rename that only changes letter case keeps the
name. The number suffix does not count toward the limits. A duplicate's title
is the original's plus ` copy`. Imports must open in WordCraft first. New,
imported and duplicated documents are written to a hidden temporary file and
then moved into place: an existing document is never replaced, a failed write
leaves nothing behind, and the new document's modification date is the time it
was added.

`DocumentSession` writes the `.docx` bytes WordCraft saves after each edit: it autosaves 1.5 s after the last edit, and on demand. A failed save
keeps the edits and the session stays dirty. A save never overwrites a file whose
modification date changed since the session last read or wrote it: it writes nothing
and reports a conflict instead, and only keeping ours overwrites the file. If the
file's modification date changes on disk, an open session reloads it when it has no
unsaved edits; otherwise it reports a conflict that is resolved by keeping ours or
taking the file's version.

## Canonical JSON

Used by `senko-docs read --format json`, the Markdown import cases and Draft's preview (`WD_PARSE_MARKDOWN`). Senko's own JSON of WordCraft blocks: unset fields are omitted, and only the properties the agent and Markdown know are written.

```
paragraph {"type":"paragraph", "style"?, "align"? (left|center|right|justify|distribute), "indent"? (left indent, points),
           "list"?: {"numId","level","kind"}, "inlines"? (omitted when empty)}
run       {"type":"run", "text", "props"? (omitted when none is set): {"bold"?, "italic"?, "strike"?, "underline"?,
           "vertAlign"?, "font"?, "size"? (half-points), "color"? (RRGGBB|auto), "highlight"?, "link"?}}
image     {"type":"image", "width", "height" (points), "alt"?}
object    {"type":"object", "label"}   (labelled objects only; invisible markers are left out)
table     {"type":"table", "columns": [twips], "rows": [{"cells": [{"blocks": [block]}]}]}   (cells may hold tables)
```

`underline` and `highlight` are their OOXML names. Run text is WordCraft's: a tab is U+0009, a line break U+000A, a page break U+000C. Text deleted with tracked changes is left out.

## Conformance

**The Rust core** (`scripts/tests/test_senko_core_rust.sh`, `test_senko_core_bridge.sh`; the Swift and Kotlin wrappers replay the same answers):
1. Every fixture and edge package opens or is refused as `src/shared/docs/wordcraft/cases.json` says, through `wd_call` (`senko-core-abi-cases.json`, `cases`).
2. For every fixture, the block ids, the agent's read and the Markdown export equal `wordcraft/ai/ids.json`, `wordcraft/ai/read/<name>.md` and `wordcraft/ai/export/<name>.md`, and saving and opening again gives the same ids and read.
3. The edit, protection, Markdown import, command and Draft cases (`wordcraft/ai/*.json`, `draft/requests.json`) pass through `wd_call` (`senko-core-abi-cases.json`, `ai`; its pseudo-action `reopen` saves as .docx and opens the saved bytes).
4. The C harness (`src/shared/core/tests/docs_harness.c`) runs every action against the built library.

`edge/` holds packages that probe the open policy (colliding entry names, an empty deflated part, XML comments, a Word 2003 XML file); `wordcraft/cases.json` gives what each opens to, or WordCraft's refusal.

**The apps:** the Swift and Kotlin wrappers replay `senko-core-abi-cases.json`; `DocsCommandCoreTests` / `DocsCommandCoreTest` replay `wordcraft/ai/command-cases.json` through `DocsCommand` on the core; and `scripts/tests/check_docs_no_ooxml.py` (CI) fails if Swift or Kotlin code reads OOXML.

## Known limitations

On the Rust core:
- Real files from Word, Pages and Google Docs were never measured ("WordCraft round trip").
- A `replace` keeps hyperlinks only when the agent's Markdown keeps them, and flattens merged and nested tables (D.14). Tracked changes and fields can't be replaced at all (D.7); the agent has to edit around them.
- Only Symbol and a basic set of Wingdings characters map to Unicode in Markdown; other symbol fonts show U+FFFD.

In the apps:
- Android's agent tool refuses a document file over 128 MiB (the whole file is held in memory) as unsupported.
- **Shortcuts use each key's own character** (US positions, as Word for Mac). On layouts where `=`, `[` or `]` needs Shift or AltGr, Subscript, Increase Indent and Decrease Indent have no shortcut; their buttons remain.
- **Zoom in the page view** follows the window's width; Make Larger and Make Smaller scale the pages on top of it.
