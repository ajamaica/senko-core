# Sheets AI: the `senko-sheets` command and `SS_AGENT`

This is the contract of `senko-sheets`, the chat agent's spreadsheet tool, on both platforms.
The iOS and Android hosts parse arguments, check permissions and paths, pick the session (the
open editor's or a headless one) and write files. Everything else (the outline, the capped
Markdown read, the edit allowlist and the change summary) is one engine action, `SS_AGENT`
(ss_call 19), so both platforms answer alike by construction.

Each `SS_AGENT` shape below is backed by golden ABI cases in `senko-core-abi-cases.json`, named
`agent/…`. The Rust, Swift and Kotlin conformance tests replay them.

## The command

The calling convention is `senko-docs`':

- **Output** is JSON on stdout in the offload envelope: `{"ok": true, "tool": "senko-sheets",
  "action", "data", "timestamp"}`, or `{"ok": false, "tool", "action", "error": {"code",
  "message"}, "timestamp"}`. `--quiet` prints only `data` or `error`; `--compact` prints one line.
- **Exit status:** 0 on success and for `--help`; 2 for `invalid`; 1 for every other error.
- **`<file>`** is `NAME`, `NAME.xlsx`, `/var/senko/shared/Documents/NAME.xlsx` or
  `senko://shared/Documents/NAME.xlsx`: only files directly in that folder, with Docs' guest-path
  and lookup rules (an exact match, then the one name equal after NFC and lowercasing). A name
  without an extension means `.xlsx`. Senko Sheets opens `.xlsx`, `.xlsm`, `.xls`, `.csv` and
  `.tsv`. An `.xls` (Excel 97-2003) is read like any workbook (`outline`, `read`, the source of
  `export`), but Senko can't write `.xls`: `edit` changes one only with `--copy`, whose copy is
  an `.xlsx` (see "Excel 97-2003 files").
  A `.tsv` follows CSV's one-sheet rules everywhere (it is CSV with tabs): `outline`, `read`,
  `edit` (saved back as TSV; `--copy` and U-3 as for a `.csv`) and as the source of `export`.
  Export targets stay `xlsx`, `csv` and `pdf`.
  - An edit of a `.csv` or `.tsv` can't add a sheet: saved back, the file would hold only the
    sheet that is active, and lose the one it had. `check_edit` and `SS_PREPARE_EDIT` refuse it
    (`invalid`, reason `one_sheet`), and the message says to export to `.xlsx` first.
  - A text file keeps what its cells show where that reads back as the same value: a date, a
    time, a price or a percentage is written as shown (`3/15/2023`, `12:30`, `$5.00`, `50%`),
    not as its serial or raw number. A number whose format rounds it or adds words keeps its
    raw digits, and a date format that can't be read back is written as `2023-03-15`.
- **Permissions** follow Docs' model (the same prompts, scopes and remembered grants): `edit`,
  `create` and `export` are writes and ask for a dedicated "Sheets" permission under the tool id
  `senko-sheets`, as Slides has "Slides"; `list`, `outline`, `read` and `open` never ask.
- **The batch** is `--commands '<json>'`, a JSON array of `{"id", "params"}` GridCraft commands,
  or `--commands-file <guest path>`, a UTF-8 file holding that array (Docs' guest input-file
  rules). At most 1 MiB either way. Hosts send the batch text to the engine as given (spliced
  into the `check_edit` request, and as the `SS_EDIT` or `SS_PREPARE_EDIT` input), never
  re-serialized, so a batch that fits 1 MiB always fits both.
- **`path` and `out`** are full guest paths: `/var/senko/shared/Documents/Budget.xlsx`.
- **`link`** is `senko://shared/Documents/` followed by the file name's UTF-8 bytes, each byte
  kept as it is when it is one of the unreserved characters `A`–`Z`, `a`–`z`, `0`–`9`, `-`, `.`,
  `_` and `~`, and written `%XX` (two uppercase hex digits) otherwise. `Q3 Report é.xlsx` is
  `senko://shared/Documents/Q3%20Report%20%C3%A9.xlsx`. It opens the file in Sheets.

### `--help`

`senko-sheets --help` (and `-h`, and any action with `--help`) prints exactly this text, the lines
between the fences, each ending in a line feed, and exits 0. Both hosts print it byte for byte.
Each host's test reads this file, extracts the block between the line `` ```text `` that starts
it and the closing fence, and compares its output with that, never with a pasted copy. The
engine test `the_help_lists_the_allowlist` checks that the block lists exactly the commands an
edit may run.

```text
senko-sheets - Read and edit spreadsheets in /var/senko/shared/Documents

USAGE:
  senko-sheets list
  senko-sheets outline <file>
  senko-sheets read    <file> [--sheet NAME] [--range A1:H50] [--formulas]
  senko-sheets edit    <file> (--commands '<json>' | --commands-file <path>) [--revision N] [--copy]
  senko-sheets create  <file> [--sheet-name NAME] [--commands '<json>' | --commands-file <path>] [--replace]
  senko-sheets export  <file> --to xlsx|csv|pdf [--sheet NAME] [--out <file>]
  senko-sheets open    <file>
  common: --help, -h, --compact, -q/--quiet

<file> is NAME, NAME.xlsx, /var/senko/shared/Documents/NAME.xlsx or
senko://shared/Documents/NAME.xlsx (.xlsx, .xlsm, .xls, .csv or .tsv, directly in that folder).
<path> is a guest path to a UTF-8 file of at most 1 MiB.
read shows the display text of at most 2,000 cells or 32 KiB; read "next" for more.
--revision N: the revision outline or read gave for a file open in Sheets; the edit
is refused as stale if the file changed since. Files not open have no revision.
--copy edits a copy (NAME copy) and leaves the file as it is. An .xls is edited
only with --copy; its copy is .xlsx.

EDIT COMMANDS: a JSON array of {"id": ..., "params": {...}}, 1 to 256, applied all or
nothing as one undo step. Ranges are A1 ("B2", "A1:C9"); sheet is a name or 0-based index.
  cell.set {cell, input, sheet?}        input: "12.5", "=SUM(A1:A9)" or text
  edit.paste {at, text}                 text: rows split by newlines, cells by tabs
  edit.fillDown|fillRight {range}  edit.autoFill {source, target}  edit.fillSeries {range, step?}
  edit.clearContents|clearFormats|clearAll {range}
  home.insertRows|deleteRows {rows: "2:3"}  home.insertColumns|deleteColumns {cols: "B:C"}
  home.hideRows|unhideRows {rows: "2:3"}  home.hideColumns|unhideColumns {cols: "B:C"}
  home.insertSheet {name?}  sheet.rename {sheet, name}  home.deleteSheet {sheet}
  sheet.move {sheet, to, copy?}  sheet.hide|unhide|activate {sheet}  sheet.tabColor {sheet?, color}
  home.numberFormat {range, format: "Number", "Currency", "Percentage", "Short Date" or "Text"}
  home.numberFormat {range, code: "0.00"}  home.percent {range}
  home.bold|italic|underline|strikethrough {range, on?}  home.fontSize {range, size}
  home.fontName {range, name}  home.fontColor|fillColor {range, color: "#RRGGBB"}
  home.borders {range, preset: "all", "outside" or "none", style?}
  home.alignLeft|alignCenter|alignRight|alignTop|alignMiddle|alignBottom {range}
  home.increaseIndent|decreaseIndent {range}
  home.wrapText {range, on?}  home.mergeCenter|mergeCells|mergeAcross|unmergeCells {range}
  home.formatAsTable {range, name?, style?}  table.style {table, style}  table.totalRow {table, on?}
  home.conditionalFormat {range, type, operator?, value?, preset?}  home.clearRules {range?|sheet}
  insert.chart {range, type?, subtype?, title?, at?, width?, height?}
  chart.set {chart, type?, title?, legend?, dataLabels?}  chart.switchRowColumn|delete {chart}
  view.freezeTopRow|freezeFirstColumn|freezePanes|unfreezePanes {}
  data.sortAscending|sortDescending {range, column?}  data.sort {range, header?, keys}
  data.filter {range}  data.clearFilter {}  data.validation {range, type, ...}
  formulas.defineName {name, refersTo, scope?}  formulas.deleteName {name, scope?}
  review.newComment|newNote {cell, text, author?}  (replaces the cell's comment or note)
  insert.link {cell, target: "https://...", "mailto:..." or "Sheet2!A1", text?, remove?}
  home.rowHeight {rows, height}  home.columnWidth {cols, width}  (sizes in points times 4/3)
  home.autofitRowHeight {rows}  home.autofitColumnWidth {cols}
  selection.set {range}  cell.get {cell}  selection.stats {}  history.list {}
  data.validate {cell, input}  review.workbookStatistics {}
Type numbers and dates as in en-US (1234.5, 3/15/2023). Copy, cut, undo and redo
belong to the user and are refused.

OUTPUT: edit, create and export print a card field: paste it into your reply, as is.
```

### Sessions and revisions

- **A file open in Sheets** (`OfficeOpenDocuments`): `outline`, `read`, `edit` and `export` use
  the editor's session, on its lane, so they see the user's unsaved edits. The `SS_AGENT`
  requests carry `"open": true`, and the replies carry `"open": true` and the editor's
  `revision`.
- **A file that isn't open**: a headless session (`SS_OPEN`, `SS_SET_LOCALE` with the device's
  locale, the work, `SS_CLOSE`). The requests leave `open` out (it defaults to `false`), the
  replies say `"open": false`, and no reply (`outline`, `read`, `edit`, `create`) carries a
  `revision`: a headless session starts again at 1, so its revision means nothing to the model.
- **`--revision N`** applies only to a file open in an editor: when `N` isn't the editor's
  revision, the edit is refused as `stale` and the message gives the current one. For a file
  that isn't open, `--revision` is ignored.

### Actions

| Action | Engine calls | `data` |
|---|---|---|
| `list` | none | `spreadsheets`: array of `{name, title, path, link, open}` for spreadsheets directly in Documents |
| `outline` | `SS_AGENT {"op":"outline","open"?}` | `path`, `link`, then the outline reply as it is |
| `read` | `SS_AGENT {"op":"read","sheet","range","formulas","open"?}` | `path`, then the read reply as it is |
| `edit` | `check_edit`, then the edit (see "How an edit runs"), then `summarize` | `path`, `open`, `revision` (open files only), `results`, `changes`, `summary`, `card`, `link`, `copy`? |
| `create` | `SS_CREATE`, `check_edit`, `SS_EDIT`, `SS_SAVE_AS xlsx`, `summarize` | `path`, `results`, `changes`, `summary`, `card`, `link` (no `open`, no `revision`) |
| `export` | `SS_SAVE_AS` (see below) | `path` (the source), `out`, `format`, `warnings`, `link` (of `out`), `card` |
| `open` | none | `path`, `link`, `opened: true` |

- **`read`**: `--sheet` is a sheet name as the outline shows it (sent as a JSON string). Without
  `--range` the read covers the sheet's used range. `--range` may carry a sheet
  (`'My Sheet'!A1:C9`) or be a defined name.
- **`edit`**:
  - `open` is `true` when the edit went through an open editor, else `false` (`--copy` edits are
    always `false`). `revision` is there only when `open` is `true`: the editor's revision after
    the commit.
  - `results` is the per-command results, in order, as the engine caps them: 32 KiB in all, and
    a result that doesn't fit what is left is `{"omitted": <its size in bytes>}` (read the cells
    with `read` instead). `changes` and `summary` are the `summarize`
    reply's `sheets` and `summary` from the revision before the edit.
  - `--copy` edits a copy, by the editors' Edit a Copy rule: the title `<stem> copy`, the first
    free name, in the copy's format, which is the source's, except that a macro workbook named
    `.xlsx` (it holds `macros_kept`) is copied as `.xlsm`, and an `.xls` is copied as `.xlsx`
    (`.xlsm` when it holds macros). `path` and `link` are then the copy's, and `copy` is `true`.
    - The copy's bytes: for a file open in Sheets, `SS_SAVE_AS` (in the copy's format) of the
      editor session's current state; the open editor is never touched (no prepare, no commit,
      no refresh). For a file that isn't open, `SS_SAVE_AS` in the copy's format of a headless
      session of the file.
    - The edit then runs headless on the copy. U-3 never refuses an edit with `--copy`.
- **`create`**: a new `.xlsx` (the name gets `.xlsx` when it has none; any other extension is
  `invalid`). An existing name is refused as `invalid` unless `--replace` is given; a file open
  in Sheets is never replaced (`permission`). `--sheet-name` renames the first sheet: the host
  puts `{"id":"sheet.rename","params":{"sheet":0,"name":N}}` before the batch, so the name check
  applies. Without a batch the workbook is blank.
- **`export`**: a copy in the Documents folder, from the editor's session when the file is open
  (its current state), else from a headless session. It never overwrites.
  - **`out`**: without `--out`, `<stem>.<ext>` beside the source. `--out` names a file in
    Documents by the `<file>` rules; without an extension it gets `.<ext>`; with one, the
    extension must be the `--to` format's, in any case (`.xlsx`, `.csv`, `.pdf`), else `invalid`.
    Either way an existing name takes the first free name (`Budget 2.csv`), and `out` says which.
  - CSV holds one sheet's values: `--sheet` picks it (the host sends `sheet.activate` first: in
    a headless session; for an open file, in a headless session opened from the editor's
    `SS_SAVE_AS xlsx` bytes, so the editor's active sheet never moves), else the active sheet.
  - PDF is what GridCraft's `SS_SAVE_AS pdf` makes, every sheet. If GridCraft refuses, the error
    is `engine` with its message.
  - `--sheet` works only with `--to csv`; with `xlsx` or `pdf` it is refused as `invalid` (an
    `.xlsx` and a PDF hold every sheet).
  - `warnings` says what the copy left out or changed, so the model can tell the user. It is
    built from the `SS_SAVE_AS` that made the copy, whose warnings are the open's, then the
    save's own (warnings.md):
    - only the warnings whose `effect` is `dropped` or `changed`; `kept` ones are left out;
    - once per `code`, the first, in the save's order;
    - each as `{"code", "summary"}`, nothing else. `summary` is the warning's `summary`, or its
      `message` when the summary is missing or blank;
    - `[]` when there is none. It is always there, for `pdf` too.

    For example, a CSV of a two-sheet workbook with formulas gives
    `[{"code":"csv_other_sheets","summary":"Other sheets"},{"code":"csv_formulas_as_values","summary":"Formulas (saved as their values)"}]`.

### Errors

`error.code` is one of these. `message` is English, says what to do next, and never holds file
content beyond names.

| Code | When |
|---|---|
| `not_found` | No such file in Documents, or a name matching several files. |
| `permission` | The user denied the permission; or U-3 (below); or `create --replace` of a file open in Sheets. |
| `stale` | `--revision` isn't the open editor's revision; or the editor holds an edit it can't commit first. The message names the current revision. |
| `invalid` | Bad arguments, a bad range or sheet, a malformed batch (or not 1 to 256 commands), an unknown command, a refused sheet name, an existing name for `create`, a wrong `--out` extension. |
| `blocked` | A command outside the allowlist, a command Senko blocks, one with a `path`, or one that would touch the user's clipboard or history. |
| `limit` | A mobile limit: the file, text over 32,767 characters, a batch over 1 MiB. |
| `engine` | GridCraft refused a command, the file can't be opened, or a write failed (after `SS_CANCEL_EDIT`). |

**Order of checks.** This is the one order; "How an edit runs" follows it. When several errors
apply, the first in this order wins:

1. the arguments (`invalid`, and `limit` for a batch over 1 MiB);
2. the path (`invalid` outside Documents or for another extension, `not_found`);
3. the permission (`permission`);
4. U-3, and an `.xls` without `--copy` (`permission`);
5. `--revision` (`stale`), for a file open in Sheets only;
6. `check_edit` (its `code`: `invalid`, `blocked` or `limit`);
7. the engine: the user's draft, the edit, the write and the commit (`stale`, `engine` and the
   engine's codes).

So a batch `check_edit` refuses, or a `--revision` that is already stale at step 5, never commits the user's
draft and never writes. `--revision` is checked a second time at `SS_PREPARE_EDIT`, after the draft was
committed: when the editor's revision moved in between (the draft itself, or another change of the
user's), the draft stays committed (the user's typing is kept, as its own undo step) and the edit is
refused as `stale`. Nothing is written.

**Host messages.** The host raises these with exactly this text (`NAME` is the file name,
`PATH` the argument as given):

| Code | When | `message` |
|---|---|---|
| `invalid` | an unknown action | `Unknown command 'X'. Valid commands: list, outline, read, edit, create, export, open. Use --help for details.` |
| `invalid` | an unknown option | `Unknown option '--x' for edit. Use --help for details.` |
| `invalid` | an option without its value | `--range needs a value.` |
| `invalid` | an option given twice | `--sheet is given more than once.` |
| `invalid` | no file | `edit needs a spreadsheet path. Use --help for details.` |
| `invalid` | a second positional argument | `Unexpected argument 'X'. Use --help for details.` |
| `invalid` | `edit` without a batch | `edit needs --commands '<json>' or --commands-file <path>.` |
| `invalid` | both batch options | `Use --commands or --commands-file, not both.` |
| `invalid` | a batch that isn't a JSON array of objects | `The batch must be a JSON array of {"id", "params"} commands.` |
| `invalid` | an unreadable `--commands-file` | `Couldn't read 'PATH': give a UTF-8 file of at most 1 MiB.` |
| `invalid` | `--revision` not a whole number | `--revision must be a whole number.` |
| `invalid` | `--to` missing or another value | `export needs --to xlsx, --to csv or --to pdf.` |
| `invalid` | `--sheet` without `--to csv` | `--sheet works only with --to csv.` |
| `invalid` | `--out` with another extension | `--out must end in .csv, or have no extension.` (the `--to` format's) |
| `invalid` | a path outside Documents | `'PATH' is not a spreadsheet directly in /var/senko/shared/Documents.` |
| `invalid` | an extension Sheets doesn't open | `'NAME' isn't a spreadsheet Senko opens (.xlsx, .xlsm, .xls, .csv or .tsv).` |
| `invalid` | `create` of another extension | `create makes .xlsx files; 'NAME' has another extension.` |
| `invalid` | `create` of an existing name | `'NAME' already exists. Pass --replace to overwrite it, or pick another name.` |
| `limit` | a batch over 1 MiB | `The batch is larger than 1 MiB.` |
| `not_found` | no such file | `No spreadsheet 'NAME' in /var/senko/shared/Documents.` |
| `not_found` | several files equal after NFC and lowercasing | `'NAME' matches several spreadsheets that differ only in case or accents. Use the exact name.` |
| `permission` | the user denied the "Sheets" permission | `Permission denied: the user didn't allow senko-sheets to change spreadsheets. Nothing was written. To change permissions: [Open Permissions](senko://settings/permissions)` |
| `permission` | the permission request timed out | `Permission denied: the request for 'senko-sheets' timed out. Nothing was written. To change permissions: [Open Permissions](senko://settings/permissions)` |
| `permission` | `create --replace` of a file open in Sheets | `'NAME' is open in Sheets. Ask the user to close it first.` |
| `permission` | U-3 | the two texts under "U-3" below |
| `permission` | `edit` of an `.xls` without `--copy` | `This is an Excel 97-2003 (.xls) workbook, which Senko can't save. Edit a copy with --copy (it is saved as .xlsx).` |
| `stale` | `--revision` isn't the open editor's | `The spreadsheet changed (revision N is now M). Read it again and retry.` |
| `stale` | the editor holds a draft it can't commit | `The user is editing a cell in 'NAME'. Try again in a moment.` |
| `engine` | a write failed | `Couldn't write 'NAME'. Nothing was changed.` |
| `engine` | the commit was refused after the write (below) | `Couldn't keep the edit to 'NAME'. Nothing was changed.` |
| `engine` | a closing screen's save took over 30 seconds (closed; "How an edit runs") | `The spreadsheet closed while Senko was using it. Try again.` |

Every other error passes the engine's `code` (mapped below) and `message` through unchanged.

Engine statuses and codes map as: `invalid`, `stale`, `limit` and `blocked` as they are;
`broken`, `encrypted`, `unsupported`, `unreadable` and `engine` as `engine`; `SS_PANIC` as
`engine`; `SS_HANDLE` (the session closed under the call, for example the editor closed) as
`engine` with the message `The spreadsheet closed while Senko was using it. Try again.`

### U-3: files whose save would drop content

The outline's `dropped` is U-3's list exactly as the editors build it (`droppedList`): the open
warnings that drop content, once per code, plus the macros an `.xlsx` save leaves out.

- **The file is open in Sheets** and the user hasn't chosen Keep Editing or Edit a Copy yet: the
  edit is refused with `permission` and exactly: `This file has content saving would remove; the
  user must choose Keep Editing or Edit a Copy first.` The agent never prompts.
- **The file isn't open** and the list isn't empty: the edit is refused with `permission` and
  exactly: `This file has content saving would remove. Edit a copy with --copy, or ask the user
  to open it in Sheets and choose Keep Editing.`
- With `--copy`, neither applies (see `edit`).

### Excel 97-2003 files

Senko reads `.xls` (after its pre-scan) but never writes it, so an agent edit never writes over
one. `edit` of an `.xls` without `--copy` is refused with `permission` and the text above, in
step 4 of "Order of checks", open in Sheets or not; the host decides it from the file's
extension. With `--copy` the copy is an `.xlsx` (`SS_SAVE_AS xlsx` of the source's session),
and the edit runs on the copy as usual.

The engine refuses too, should a host get this far: `check_edit` on a session opened from
`.xls` answers `{"allowed": false, "code": "blocked", "reason": "xls", "message", "refused": []}`
whatever the batch, and `SS_PREPARE_EDIT` refuses with `blocked` (reason `xls`), so prepared
bytes never exist for an `.xls`. Golden case: `agent/an xls is edited only as a copy`.

### How an edit runs

The steps follow "Order of checks": U-3, then `--revision` (open files only), then `check_edit`,
then the engine.

1. U-3 (below): for an open file, the editor's answer; for a file that isn't open, the headless
   session's dropped list. `--copy` skips it.
2. **Open in Sheets**:
   - In one step on the editor's lane, after the user's queued changes: check `--revision`
     against the editor's revision, then send `{"op":"check_edit","commands":[…]}`. When
     `allowed` is false, stop with its `code` and `message`.
   - Then commit the user's draft in a cell, if any (or refuse as `stale`). The draft is
     committed as its own step, so the user's typing is never lost.
   - Then, on the lane, `SS_PREPARE_EDIT` at the editor's revision. When `--revision` was given
     and the editor's revision has moved since the check (the draft just committed, or another
     change of the user's), the edit is refused here as `stale` too, with the same message.
   - The bytes to write: `SS_PREPARE_EDIT`'s, which come in the file's own format (R5): an
     `.xlsm`, `.csv` or `.tsv` file gets that format, any other `.xlsx`. Hosts that still call
     `SS_SAVE_AS xlsm`, `csv` or `tsv` while the edit is pending get the same bytes (it saves the
     prepared state), so either works.
   - Keep the file's current bytes, write the new ones atomically, then `SS_COMMIT_EDIT` at the
     same revision. Its reply is `{"revision", "results"}`. It can't fail once it has kept the
     edit: it is refused before (when the bridge has no room, the edit stays pending) or answers.
   - A failed write runs `SS_CANCEL_EDIT` and reports `engine`.
   - A refused commit, after the write: write the kept bytes back atomically, run
     `SS_CANCEL_EDIT`, and report `engine` (`Couldn't keep the edit to 'NAME'. Nothing was
     changed.`). The file and the editor are then as they were.
   - The editor refreshes its viewport, sheets and `SS_COMMANDS`, and shows "Senko edited this
     sheet" with Undo (`edit.undo`: the batch is one "Senko Edit" step).
   - A live edit shares the editor's session, so `selection.set`, `sheet.activate` and a text
     paste (which selects what it pasted) move the user's selection or sheet. That is intended:
     the user sees where Senko worked.
3. **Not open:** a headless session: `SS_OPEN`, `SS_SET_LOCALE` (the device's), U-3,
   `check_edit`, `SS_EDIT` at revision 1 (`{"results","revision"}`), `SS_SAVE_AS` in the file's
   own format (as the editors save), an atomic write, `SS_CLOSE`.
   - **The file's claim.** From the moment the host finds the file isn't open until the write
     is done (or the edit fails), the edit holds a claim on the file. A Sheets screen that opens
     the file meanwhile waits for the claim, showing its opening spinner, and then opens the
     edited bytes (or gives up after 60 seconds, below). A second headless edit of the same file
     waits its turn the same way. `create --replace` of an existing file holds the same claim.
   - The host takes the claim in the same step as the check that the file isn't open, so a
     screen either opens first (and the edit goes through its editor, or is refused while it
     opens) or waits for the edit.
   - A screen that is closing (its last save still running) is waited for, up to 30 seconds:
     the edit then runs headless on the saved file. A close that takes longer is refused as
     closed: `engine` with `The spreadsheet closed while Senko was using it. Try again.`
     `create --replace` of a file whose screen is closing waits the same way, and is refused the
     same way after 30 seconds.
   - A screen's wait for a claim ends at once when the user cancels the open. A claim held for
     more than 60 seconds (a hung engine call) makes the screen give up with a message rather
     than wait forever; the edit itself is not cut short.
   - `--copy` takes no claim on the source: it reads the source (from the editor's session, or a
     headless session's `SS_SAVE_AS`) and writes only the new copy, whose name is free, so no
     screen or other edit can be writing either file. The source is never written.
4. `{"op":"summarize","before":<the revision before the edit>}` gives `changes` and `summary`,
   and its `preview` feeds the card.

### The card

`edit`, `create` and `export` print `card`, a fenced block the chat renders as a spreadsheet card
(the pattern of Docs' `document` card). The model pastes it into its reply as it is.

````
```spreadsheet
{"v":1,"path":"/var/senko/shared/Documents/Budget.xlsx","title":"Budget","sheets":3,"sheet":"Data","range":"A1:D5","preview":[["Month","Sales"],["Jan","1,200"]]}
```
````

- `path` is a `.xlsx`, `.xlsm`, `.csv` or `.tsv` directly in Documents; `title` its stem (at most 120
  characters); `sheets` the sheet count.
- `sheet`, `range` and `preview` come from `summarize`'s `preview` (for `export`, from a
  `"format":"grid"` read of the first sheet's first 5 rows and 4 columns). Each is left out when
  there is none.
- `preview` is at most 5 rows of at most 4 display texts, each at most 40 characters.
- The whole body is at most 4 KiB; a host drops `preview` to fit. A card that breaks a rule
  renders as a code block. Tapping it opens the file in Sheets at `sheet`.

## Commands an edit may run

- The commands in the tables of `editing-commands.md` above its part "Charts and PivotTables",
  with the params and results given there, except those that touch the user's clipboard or history: `edit.copy`, `edit.cut`,
  `edit.pasteSpecial`, `edit.clearClipboard` (reason `clipboard`), `edit.undo` and `edit.redo`
  (reason `history`). The agent shares a live editor's session, and those are the user's.
- `edit.paste` must carry `text`. In a batch it is always a text paste: GridCraft's clipboard
  (the user's copy or cut) is set aside while it runs, so it is never pasted or moved.
- Plus five bounded read commands: `cell.get`, `selection.stats`, `history.list`,
  `data.validate` and `review.workbookStatistics`. GridCraft's other read commands
  (`sheet.read`, `document.inspect`, `formulas.evaluate`, the lists and catalogs) can answer
  with a whole sheet and are refused (`not_allowed`); the agent reads with `read`.
- Plus rich authoring commands (`RICH_COMMANDS`): charts (`insert.chart`, `chart.set`,
  `chart.delete`, `chart.switchRowColumn`), Excel tables (`home.formatAsTable`, `table.style`,
  `table.totalRow`), conditional formatting (`home.conditionalFormat`, `home.clearRules`), freeze
  panes (`view.freezeTopRow`, `view.freezeFirstColumn`, `view.freezePanes`, `view.unfreezePanes`),
  data validation (`data.validation`), defined names (`formulas.defineName`, `formulas.deleteName`),
  comments/notes (`review.newComment`, `review.newNote`), links (`insert.link`), tab color
  (`sheet.tabColor`),
  hide/unhide rows/columns (`home.hideRows`, `home.unhideRows`, `home.hideColumns`,
  `home.unhideColumns`), and indent (`home.increaseIndent`, `home.decreaseIndent`).
- PivotTables are the editors' only: `insert.pivotTable`, `pivot.*` and other unlisted commands are
  refused (`not_allowed`). `outline` gives each sheet's charts and PivotTables (counts).
  - `review.newComment` and `review.newNote` on a cell that already has a comment or a note
    replace it, replies included: GridCraft keeps one per cell, and the commands that reply to
    or delete a comment are not in the agent's list. `cell.get` shows a cell's `comment` first.
  - `formulas.defineName` with a name Excel refuses fails with the rule it broke (`The name
    "Total Sales" is not valid: a name can't contain a space (use an underscore or a
    period).`). A name that already exists is replaced.
  - `insert.link {cell, target, text?, tooltip?}` links a cell to a web address (`https://`,
    `http://`), a mailbox (`mailto:`) or a cell or range of the workbook (`Sheet2!A1`); any other
    target (a file, a network share, another scheme) is refused (`parameters`). `text` replaces
    the cell's value; without it the cell keeps its value, or shows the target when it is
    empty. `{cell, remove: true}` takes the link off. The `HYPERLINK()` function works too.
- Refused as `blocked`: any other command (`not_allowed`), a command Senko blocks (`blocked`,
  spec §5.3), and any command with a `path` parameter (`path`).
- An edit is all or nothing, one undo step labelled "Senko Edit", 1 to 256 commands. Its
  results are capped at 32 KiB in all (see `edit`).
  A command that stops it is named by its place in the batch, counted from 1, and its id,
  before the reason: ``Command 3 of 12 (`cell.set`) failed, so nothing was changed: …`` when it
  ran and failed, ``Command 3 of 12 (`file.open`) was refused, so nothing was changed: …``
  when `SS_EDIT` or `SS_PREPARE_EDIT` refused it before any command ran. (`check_edit` says
  `Command 3: …` and lists every refusal with its 0-based `index`.)
- Numbers and dates in `cell.set` inputs are typed as in en-US (`1234.5`, `3/15/2023`), even
  though reads show the device's locale. Bulk values go in one `edit.paste {at, text}`.

## `SS_AGENT`

`ss_call(SS_AGENT, session, 0, json, len)`: one JSON object with `op`, of at most 1 MiB plus
1 KiB (`MAX_AGENT_BYTES`, so a `check_edit` around a 1 MiB batch fits). It reads only: no
revision check, allowed while an edit is pending, and `result.revision` is the session's
revision (hosts report it only for an open file; see "Sessions and revisions"). Request problems are `invalid` (`SS_INVALID`): not JSON, an unknown `op` or field, a
bad sheet or range. Every op works on hidden and very hidden sheets as on visible ones.

Swift: `SheetsEngine.agent(_ request: Data) async throws -> Output` (`Output.data` is the reply).
Kotlin: `SheetsEngine.agent(request: String): Output`.

### `outline`

`{"op":"outline","open"?: false}` →

```
{"name": "Budget.xlsx", "format": "xlsx", "open": true, "revision": 4, "pending": false, "active": 0,
 "sheets": [{"index": 0, "name": "Data", "visibility": "visible", "used": "A1:H50", "rows": 50,
             "cols": 8, "frozen": {"rows": 1, "cols": 0}, "merges": 2, "tables": 1, "charts": 0,
             "pivots": 0}],
 "names": [{"name": "Total", "refersTo": "=Data!$H$51", "scope": null}],
 "dropped": [{"code": "slicers", "summary": "Slicers"}]}
```

- `open` echoes the request. Only with `"open": true` is there a `revision` (the editor's).
- `format` is the file name's extension, lowercased (`xlsx` for a blank workbook, empty for a
  name without one).
- `visibility` is `visible`, `hidden` or `veryHidden`. `used` is the used range in A1 (`null`
  for an empty sheet, with `rows` and `cols` 0). `frozen` is `null` without frozen panes.
  `merges`, `tables`, `charts` and `pivots` (PivotTables) are counts. Charts and PivotTables are
  the editors' to change (see "Commands an edit may run"); the agent can mention them.
- `names` are the defined names a user sees (hidden ones left out), at most 100, then
  `"moreNames": n`. `scope` is the sheet name, or `null` for the workbook.
- `dropped` is U-3's list as the editors build it (`droppedList`): the open warnings whose
  effect is `dropped`, once per code in the engine's order, with their `summary`; then, when the
  file saves as `.xlsx` (any name but `.xlsm`, `.csv` and `.tsv`) and holds macros (`macros_kept`) that
  no dropped warning already names, `{"code": "macros_left_out", "summary": "Macros"}`.

### `read`

`{"op":"read","sheet"?: "Data" | 0,"range"?: "A1:H50","formulas"?: false,"format"?: "markdown" | "grid","open"?: false}`

- `sheet` is a name (exact, then as Excel compares names, ignoring case) or a 0-based index;
  default the active sheet. `range` is A1 (`B2`, `A1:C9`, `A:C`, `2:5`), optionally with a sheet
  (`'My Sheet'!A1`, which must agree with `sheet` when both are given), or a defined name; default
  the used range.
- The read covers `range` within the used range: rows and columns past the last stored cell are
  never listed.

```
{"open": true, "revision": 4, "sheet": 0, "name": "Data", "visibility": "visible", "requested": "A:H",
 "range": "A1:H250", "rows": 250, "cols": 8, "empty": false,
 "truncated": true, "next": "A251:H5000", "clipped": 0, "merges": ["A1:C1"],
 "markdown": "| | A | B |\n|---|---|---|\n| 1 | Month | Sales |\n…",
 "note": "Showing A1:H250 of A1:H5000 (Senko reads at most 2,000 cells or 32 KiB at a time). Read A251:H5000 next."}
```

- **Text.** Each cell is its display text in the session's locale (`SS_SET_LOCALE`), as the grid
  shows it. With `formulas`, a formula cell is `=FORMULA → text`. A text longer than 1,000
  characters (each side of the arrow) is cut there with `…`; `clipped` counts those cells.
- **Markdown** (`format` `markdown`, the default): a table whose header row holds the column
  letters and whose first column holds the row numbers. `|` is written `\|` and a line break
  `<br>`. A merged block shows its text in its top-left cell; `merges` lists the merges that meet
  `range`.
- **Grid** (`format` `grid`): `"cells": [["Month","Sales"],…]`, one array per row of `range`,
  in place of `markdown`. For cards and previews.
- **Caps.** A read covers at most 2,000 cells and 32 KiB of text. It ends at the last whole row
  that fits; `truncated` is true and `next` is the rest of what it was reading (the requested
  range within the used range). If even one row doesn't fit, it ends at the last cell of the
  first row that fits, `next` is the rest of that row, and `then` is the rows below it (`note`:
  `… Read BXY1:CZZ1 next, then A2:CZZ3.`).
- `open` echoes the request; only with `"open": true` is there a `revision`.
- **Empty.** When nothing is stored in the range (or the sheet), `empty` is true, `range` and
  `next` are `null`, `rows` and `cols` are 0, there is no `markdown` or `cells`, and `note` says
  so: `A1:C3 on 'Data' is empty.` or `'Data' is empty.`
- `requested` is the range asked for (the used range without one; `null` for an empty sheet).
- `note` is one English sentence for the model: `Showing A1:B2 of 'Data'.`, `Showing A2 of
  'Data'; the rest of A2:B9 is empty.`, or the capped form above.

### `check_edit`

`{"op":"check_edit","commands":[{"id","params"?},…]}` → `{"allowed": true, "count": 3}`, or

```
{"allowed": false, "code": "blocked",
 "message": "Command 2: `file.open` can't run in Senko: Senko opens files through the bridge, which checks them first. 1 other command was refused too; see refused.",
 "refused": [{"index": 1, "id": "file.open", "code": "blocked", "reason": "blocked", "message": "`file.open` can't run in Senko: …"},
             {"index": 2, "id": "insert.pivotTable", "code": "blocked", "reason": "not_allowed", "message": "…"}]}
```

- Each command is checked alone, in order, and every refusal is listed (`index` is 0-based; the
  top `message` counts from 1). `code` and `message` at the top come from the first refusal,
  and the message says how many others there are.
- `reason` and `code`:

  | `reason` | `code` | The command |
  |---|---|---|
  | `unknown` | `invalid` | isn't a GridCraft command |
  | `blocked` | `blocked` | is one Senko blocks (spec §5.3), or fails another of Senko's command checks |
  | `not_allowed` | `blocked` | isn't in "Commands an edit may run" |
  | `path` | `blocked` | has a `path` parameter at any depth |
  | `clipboard` | `blocked` | uses the user's clipboard (`edit.copy`, `edit.cut`, `edit.pasteSpecial`, `edit.clearClipboard`), or is an `edit.paste` without `text` |
  | `history` | `blocked` | uses the user's undo history (`edit.undo`, `edit.redo`) |
  | `nested` | `invalid` | has parameters nested more than 32 levels |
  | `text_length` | `limit` | carries a string over 32,767 characters |
  | `sheet_name` | `invalid` | names a sheet Excel would refuse (editing-commands.md, Names) |
  | `number_format` | `invalid` | carries a number-format code Excel would refuse (editing-commands.md, Number formats) |
  | `parameters` | `invalid` | has a parameter value GridCraft would silently read as something else (editing-commands.md, Conventions) |
  | `one_sheet` | `invalid` | adds a sheet (`home.insertSheet`, or `sheet.move` with `copy: true`) to a `.csv` or `.tsv` file, which holds one |

- `invalid` (`SS_INVALID`) instead of a reply: `commands` isn't an array of 1 to 256 objects
  `{id, params}`. A clash with another sheet's name is found when the edit runs, not here.

### `summarize`

`{"op":"summarize","before": 3}` compares the workbook at revision `before` with now (a pending
edit included):

```
{"before": 3, "revision": 5, "pending": false, "changed": true, "sheetCount": 2,
 "sheets": [{"index": 0, "name": "Data", "change": "edited", "ranges": ["A1:B3", "D5"],
             "cells": 7, "also": ["column widths"]},
            {"index": 1, "name": "Notes", "change": "added", "ranges": ["A1"], "cells": 1},
            {"name": "Old", "change": "removed"}],
 "workbook": ["defined names"],
 "summary": "'Data': A1:B3, D5 (7 cells), column widths. Added 'Notes': A1 (1 cell). Removed 'Old'. Defined names changed.",
 "preview": {"sheet": 0, "name": "Data", "range": "A1:B3", "cells": [["Month","Sales"],…]}}
```

- Sheets are traced one kept revision at a time: by name, and a renamed sheet by the sheet
  whose name is gone and whose cells differ least (as the engine's stored-content check matches
  them), so a rename in one step and a deletion in the next never mix. Only a single batch that
  both renames and adds or deletes sheets can be ambiguous. A renamed sheet has `"was": "Old
  name"`. `change` is `edited`, `added` or `removed`; unchanged sheets are left out, and sheets
  are listed in their order now, then the removed ones.
- `ranges` are the changed cells (values, formulas, formats; cells a formula recalculated
  count) as rectangles, row-major, at most 20, then `"moreRanges": n` and `"bounds"`, the
  rectangle around them all. `cells` counts the changed cells.
- `also` names other sheet changes: `row heights`, `column widths`, `merges`, `frozen panes`,
  `visibility`, `tab colour`, `tables`, `charts`, `PivotTables`, `conditional formats`,
  `validations`, `filter`.
  `workbook` names workbook changes: `defined names`, `sheet order`, `active sheet`.
- `summary` is English sentences for the model: per sheet `'Data': A1:B3 (6 cells), merges`,
  `'Old' renamed to 'New': …`, `Added 'Notes': …` or `Removed 'Old'`, with at most 5 ranges
  (`and n more`) and at most 10 sheets (`And n more sheets`); then `Defined names changed`, `The
  sheet order changed`, `The active sheet changed`.
- `preview` is the top-left 5 rows by 4 columns of the first range of the first changed sheet
  (display texts in the session locale, each at most 40 characters: a longer one keeps 39 and
  ends in `…`), for the card; absent when no cell changed.
- **A `.csv` or `.tsv` file** holds one sheet's values as text. When the changes include
  something it won't hold, `notSaved` lists what, once each, and `summary` ends with the same
  list: `This is a .csv file, which holds one sheet's values as text. Not kept when it is saved:
  formulas (saved as their values), cell formats.` The entries are `formulas (saved as their
  values)`, `cell formats`, the `also` names (but `visibility`), `comments and notes`, `links`
  and `defined names`. The edit still runs and its values are saved; hosts pass `summary` to
  the model as it is, so the agent learns it from the edit's result. `notSaved` is absent for
  every other file, and when only values changed.
- `before` equal to now's revision, with nothing pending, is `"changed": false` and `"summary":
  "Nothing changed."`.
- **Stale.** Senko keeps the last 32 revisions of a session. `before` older than that, 0, or
  past the current revision is `stale` (`SS_STALE`): `Revision 9 isn't available (this workbook
  is at revision 5; Senko keeps revisions 1 to 5). Read the workbook again.`
