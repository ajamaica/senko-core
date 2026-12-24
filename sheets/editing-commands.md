# Sheets editing commands (for the R3 editors)

This is what the iOS and Android editors send for each action. Every action is a GridCraft
command from `SS_COMMANDS`, sent as `{"id","params"}` with `SS_RUN` (or several in one
`SS_EDIT`, which makes one undo step). Nothing here is Senko's own invention: where GridCraft
has no command for an action, the table says so.

Each section is backed by a golden ABI case in `senko-core-abi-cases.json`, named
`edit/<section>`. `edit/the table's other commands` runs the commands no section's case needs
(`edit.fillSeries`, `edit.pasteSpecial`, `edit.clearClipboard`, `data.sort`, `data.clearFilter`,
`home.percent`, and `home.accounting` with a `symbol`, which the cell then shows).
The case replays the steps and pins every answer, the viewport after them, and the sheet list.
The Rust, Swift and Kotlin conformance tests replay the same file. The case
`edit/every command of the table is enabled` reads `SS_COMMANDS` for every command id in this
file's tables, after an edit, an undo and a copy, and finds each one present and `enabled`.

## Conventions

- **Explicit ranges.** Every command below takes an explicit `range` (or `cell`, `rows`,
  `cols`, `at`, `sheet`). Send it every time.
  - GridCraft also keeps a session selection (`selection.set`). A command sent without its range
    acts on that selection, and a command without `sheet` acts on the active sheet.
  - A command of the agent's list (agent.md, "Commands an edit may run") runs on the sheet it
    names, with `sheet` or with a sheet in its `range`, `cell`, `at`, `rows` or `cols`
    (`"Data!A1:D11"`), whichever sheet is on screen; the active sheet is the same after it. Many
    GridCraft commands (the sorts, the filter, the freezes, hide and unhide, row height and
    column width) act on the active sheet alone, so Senko makes the named sheet active while
    the command runs. A sheet the workbook doesn't have is refused as `invalid`, and the message
    names it. Commands whose `sheet` is their subject (`sheet.*`, `selection.*`,
    `home.insertSheet`, `home.deleteSheet`) are passed as they are.
  - The editors keep their own selection and pass ranges, so the engine and the screen never
    disagree. When the editor moves the selection, it can mirror it with `selection.set` (see
    Selection) for the AI agent and for `range`-less shortcuts.
- **Results.** `SS_RUN` returns `{"result", "revision", "requests"}`.
  - `result` is the command's own answer, given per row below. "—" means `null`.
  - `revision` goes up only when the workbook's content changed. A selection, a copy, a cut
    (until its paste) or a read leaves it as it was.
  - `requests` is GridCraft's UI requests (messages, dialogs). It is `[]` for every command
    here.
  - A failure changes nothing: `{"code","message"}`, with status `engine` for GridCraft's own
    refusals, `invalid` for Senko's, or `stale`.
- **A1 references.** Ranges are `"B2"`, `"A1:C3"`, or several separated by commas. `rows` takes
  `"2:5"`, `cols` takes `"B:D"`, and `sheet` takes a 0-based index or a sheet name.
- **Shapes Senko also reads.** Before a command runs, Senko rewrites these to the shape
  GridCraft takes, and the result is the same as for that shape:
  - `cell.set` with a number or a boolean as `input` (`42`, `true`): the text GridCraft would
    be typed (`"42"`, `"TRUE"`).
  - one row or column as `rows: 3`, `rows: "3"` or `cols: "B"`: `"3:3"`, `"B:B"`.
  - `home.conditionalFormat` with the rule's fields beside `range` instead of inside `rule`.
  - `data.validation` bounds: a number as `formula1` or `formula2` is its text, and for the
    `date` and `time` types a date or a time (`"1/31/2026"`, `"12:30"`) is its serial.
  - `insert.link` with `url` instead of `target`.
  - `data.sort` keys with `order` written `"ascending"` or `"descending"`, in any case.
- **Parameters Senko refuses** (`invalid`, reason `parameters`, nothing changes): a
  `data.validation` whose `type` or `operator` GridCraft doesn't know (it would store a rule
  that allows anything, or `between`), or that lacks the `formula1` or `formula2` its operator
  needs; a `home.borders` preset GridCraft doesn't know (it would do nothing), a `style` it
  doesn't know (a thin line) or a `color` it can't read (the automatic one); a `sheet.tabColor`
  without a `color` it can read (it would clear the tab's color; `"none"` clears it); an
  `insert.link` whose `target` is not a web address (`https://`, `http://`), a mailbox
  (`mailto:`) or a cell or range of the workbook (GridCraft would write a link to a file, a
  network share or a script into the saved file); and a
  `data.sort` whose key has an `order` other than `asc` or `desc` (it would sort ascending;
  `ascending` and `descending`, in any case, are read as those), a `column` it can't read (the
  key would be dropped), or a `by` or an `orientation` it doesn't know. The message lists the
  values the parameter takes.
- **In a batch, a command that only opens a dialog fails.** Sent without the parameters it
  needs (`home.conditionalFormat` without a rule, `data.sort` without `keys`, `data.validation`
  without `type`, `formulas.defineName` without `name`), a GridCraft command asks its UI for a
  dialog and answers `null`. `SS_RUN` passes that request on; in `SS_EDIT` and
  `SS_PREPARE_EDIT` nobody can answer it, so the command fails as `invalid` ("needs more
  parameters") and the batch changes nothing.
- **Sizes.** GridCraft's size commands take its model unit, 1/96 inch, which GridCraft calls
  "points". `SS_VIEWPORT` and `SS_LAYOUT` report real points (1/72 inch). Send **points × 4/3**:
  `home.rowHeight` with `height: 40` shows as 30 pt.

## Selection

GridCraft has session selection, kept in the snapshot Senko restores when a command fails.
Golden case: `edit/selection`.

| Action | Command | Params | Acts on | Result |
|---|---|---|---|---|
| Set the active cell and range | `selection.set` | `{range: "A1:B2" \| "A1:B2,D4", active?: "B2", sheet?}` | the selection itself | `{"active": "B2", "selection": "A1:B2"}`; revision unchanged |
| Read the active cell | `cell.get` | `{cell?, sheet?}` (no `cell`: the active cell) | explicit cell or the active cell | `{cell, input, formula, style, comment, hyperlink, merge, picture, spill, spilledFrom}`: `input` is the raw entry for the formula bar: typed back, it gives the cell again, so text that would otherwise be read as a number, a date, a boolean or a formula has its leading apostrophe (`'007`) |
| Enter a value or formula | `cell.set` | `{cell, input: "text, 12.5 or =A1*2", sheet?}` | explicit cell | `{"cell", "value"}` |

## Clipboard (bytes and text only; `path` is blocked)

Golden case: `edit/clipboard`.

| Action | Command | Params | Acts on | Result |
|---|---|---|---|---|
| Copy | `edit.copy` | `{range, html?: true}` | explicit range | `{"range", "text", "html"?}`. `text` is tab-separated, one line per row, each ending in `\n`. `html` is a styled `<table>`, only when asked for and when the range is small enough. Put both on the system clipboard. Revision unchanged. |
| Cut | `edit.cut` | `{range, html?}` | explicit range | Same as copy. Nothing moves until the paste, and the revision is unchanged. |
| Paste | `edit.paste` | `{at: "D1", text?: "system clipboard text", html?: "system clipboard HTML"}` | the cell at `at` | Internal paste: `{"pasted": "D1:E2"}`. Text paste: `{"rows", "cols"}`. With no `text`, or with `text` equal to what GridCraft copied (line ends aside), GridCraft pastes its own clipboard: values, formulas (adjusted) and formats. A cut moves its cells and empties the clipboard. Other `text` is parsed as typed, one cell per tab-separated field, with `html` marking which fields were numbers. Nothing to paste fails as `engine`. Text that would run past the last row or column is refused (`engine`), and nothing is pasted. |
| Paste special | `edit.pasteSpecial` | `{what: all\|formulas\|values\|formats\|…, operation?, skipBlanks?, transpose?, at?}` | after a copy | — (enabled only while GridCraft holds a copy) |
| Clear the clipboard | `edit.clearClipboard` | `{}` | — | — (the marching ants) |

In an `SS_EDIT` or `SS_PREPARE_EDIT` batch (the agent's edits), `edit.paste` with `text` is
always a text paste: GridCraft's clipboard is set aside while it runs, so a batch never pastes
or moves the user's copy or cut. The agent may not run the clipboard and history commands at
all (agent.md, "Commands an edit may run").

## Fill

Golden case: `edit/fill`.

| Action | Command | Params | Acts on | Result |
|---|---|---|---|---|
| Fill down | `edit.fillDown` | `{range: "A1:B3"}` | the range: its top row is copied down, formulas adjusted | — |
| Fill right | `edit.fillRight` | `{range: "D1:F1"}` | the range: its left column is copied right | — |
| Fill handle (drag) | `edit.autoFill` | `{source: "H1:H2", target: "H1:H5", mode?: series\|alternate\|copy\|formats\|values}` | explicit source and target (the target includes the source) | —. `series` (the default) continues numbers, dates and lists such as `Mon`; `alternate` is a Ctrl+drag; `copy` repeats. |
| Series dialog | `edit.fillSeries` | `{range, direction?, type?, step?, stop?, dateUnit?}` | explicit range | — |

**Bounded series (R5).** Senko replays a series' arithmetic before GridCraft runs, without
writing, and refuses with `invalid` and a `reason` a series GridCraft would hang on or overflow.
Golden case: `edit/series Senko refuses`.

| `reason` | The series |
|---|---|
| `series_too_long` | covers more than 1,048,576 cells (one full column), or is a `weekday` series that would walk more than 4,000,000 days in all (a step of `1e20` is one) |
| `series_out_of_range` | reaches a number past ±9.99999999999999E+307 (a `growth` step of `1e20`), or is a `weekday` series that would go past 31 December 9999 or before Excel's first date (GridCraft would never stop looking for a weekday there) |

A `stop` that ends a number series first is honoured: only the values it writes are checked. A `weekday` walk is checked whole, since GridCraft walks before it compares with `stop`.

## Structure

Golden case: `edit/structure`.

| Action | Command | Params | Acts on | Result |
|---|---|---|---|---|
| Insert rows | `home.insertRows` | `{rows: "2:3"}` (`count?` repeats the first row) | rows before which to insert, as many as listed | — |
| Insert columns | `home.insertColumns` | `{cols: "B:C"}` | columns | — |
| Delete rows | `home.deleteRows` | `{rows: "2:3"}` | rows | — |
| Delete columns | `home.deleteColumns` | `{cols: "B:C"}` | columns | — |
| Clear contents (Delete key) | `edit.clearContents` | `{range}` | range; formats stay | — |
| Clear formats | `edit.clearFormats` | `{range}` | range; values stay | — |
| Clear all | `edit.clearAll` | `{range}` | range | — |

## Sheets

Golden cases: `edit/sheets`, and `edit/sheet names` for Senko's name check (spec ruling 23).

| Action | Command | Params | Acts on | Result |
|---|---|---|---|---|
| Add | `home.insertSheet` | `{name?, before?: index}` | new sheet before `before` (default: after the active sheet), which becomes active | `{"index", "name"}`; without `name`, GridCraft's `SheetN` |
| Rename | `sheet.rename` | `{sheet, name}` | explicit sheet | — |
| Delete | `home.deleteSheet` | `{sheet}` | explicit sheet | —. GridCraft refuses (`engine`, "A workbook must contain at least one visible worksheet.") whenever only one sheet is visible, even to delete a hidden one: unhide first. |
| Move | `sheet.move` | `{sheet, to: index}` | explicit sheet | — |
| Duplicate | `sheet.move` | `{sheet, to: index, copy: true}` | explicit sheet; the copy is named `Name (2)` | — |
| Hide | `sheet.hide` | `{sheet}` | explicit sheet | —. The last visible sheet can't be hidden (`engine`). |
| Unhide | `sheet.unhide` | `{sheet}` | explicit sheet | — |
| Switch | `sheet.activate` | `{sheet: index \| name}` | — | `{"sheet", "name"}` |

**Names** (add, rename and duplicate, and every other command that makes a sheet). Senko
refuses a name with `invalid` when it is any of these, and nothing changes:

- empty or only spaces, or more than 31 UTF-16 units;
- holds any of `[ ] : * ? / \`, or a line break, a tab or another control character (a saved
  file can't hold one in a sheet name);
- starts or ends with `'`;
- is `History`, in any case;
- is another sheet's name in any case, in any script (`ÄBC` and `äbc` clash).

The refusal is `{"code": "invalid", "message", "reason"}`. `message` says in English which rule
the name broke; `reason` names the rule for the host to localize: `empty`, `too_long`,
`invalid_char`, `apostrophe`, `reserved` or `duplicate`. Show it beside the name field. Swift's
`SheetsEngine.BridgeError.reason` and Kotlin's `SheetsEngine.BridgeException.reason` carry it;
it is absent (`nil`/`null`) on every other error.

Names compare as Excel does, per character, by each one's simple uppercase: `ÄBC` clashes
with `äbc`, and `ΣΟΦΟΣ` with `σοφος` (final sigma), while `Straße` and `STRASSE` are different
names. A rename may change only the case of the sheet's own name. A copy of a sheet whose name
has 31 characters gets a name that fits: GridCraft shortens the original's name to make room for
` (2)` (see `patches/gridcraft/UPSTREAM.md`).

## Number formats

Golden case: `edit/number formats`. Each has a `format` name (GridCraft's ribbon names, en-US
codes); `code` takes any format code. Dates and times show in the session locale (`SS_SET_LOCALE`).

| Action | Command | Params | Code it sets | 1234.5 shows as |
|---|---|---|---|---|
| General | `home.numberFormat` | `{range, format: "General"}` | `General` | 1234.5 |
| Number | `home.numberFormat` | `{range, format: "Number"}` | `0.00` | 1234.50 |
| Currency | `home.numberFormat` | `{range, format: "Currency"}` | `"$"#,##0.00` | $1,234.50 |
| Accounting | `home.numberFormat` | `{range, format: "Accounting"}` | `_("$"* #,##0.00_);…` | ` $1,234.50 ` (the `*` fill pads between symbol and number) |
| Percent | `home.numberFormat` | `{range, format: "Percentage"}` (or `home.percent`: `0%`) | `0.00%` | 0.25 → 25.00% |
| Date | `home.numberFormat` | `{range, format: "Short Date"}` (or `"Long Date"`) | `m/d/yyyy` (the locale's short date) | 45000.75 → 3/15/2023 |
| Time | `home.numberFormat` | `{range, format: "Time"}` | `[$-F400]h:mm:ss AM/PM` | 45000.75 → 6:00:00 PM |
| Text | `home.numberFormat` | `{range, format: "Text"}` | `@` | what is typed afterwards stays text (`007`) |
| Custom | `home.numberFormat` | `{range, code: "0.000"}` | the code | 1234.500 |

`home.numberFormat`'s `Currency` and `Accounting` use `$`. For another currency, send the code
itself, for example `{"code": "\"€\"#,##0.00"}` or the accounting code with `"€"` in place of
`"$"`; both are in the golden case. The command `home.accounting` (`{range, symbol?}`) sets the
accounting code with its `symbol`, or `$` without one.

**Checked codes (R5).** A code Excel would refuse is refused before GridCraft runs, as `invalid`
with a `reason` (`home.numberFormat` `code`, or a `format` that isn't one of the named formats
above; `home.formatCells` `style.numFmt`; `pivot.valueSettings` `numberFormat`). GridCraft would
store any text and show what it could. Only what Excel refuses is refused: GridCraft's built-in codes and Excel's localized built-in sets (Japanese, Chinese, Korean, Thai, Hijri) all pass (`numfmt.rs` tests). Golden case: `edit/number format codes Excel refuses`, which ends with five East Asian built-ins that pass.

| `reason` | The code |
|---|---|
| `empty` | is empty |
| `unclosed_quote` | has a `"` without its closing one |
| `unclosed_bracket` | has a `[` without its `]` |
| `bad_escape` | ends in `\`, `*` or `_` with nothing after it |
| `sections` | has more than four sections (`;`) |
| `unknown_token` | has an ASCII letter outside quotes that isn't a format token (`y m d h s`, `AM/PM`, `A/P`, `E+`, `E-`, `General`; the East Asian and Thai tokens `e` (era year), `g` (era), `b` (Buddhist year), `aaa`/`aaaa` (weekday), and `t` before `0`, `#` or `?` (Thai digits)), or a bracket that isn't a colour (`[Red]`, `[Color12]`), a condition (`[>=100]`), a locale or currency (`[$€-407]`, `[$-411]`), an elapsed time (`[h]`, `[mm]`, `[ss]`, Thai `[ช]`) or a number system (`[DBNum1]`). Letters outside ASCII (`上午/下午`, Thai date letters) are literals |

Quote text (`0 "kg"`) or escape one character (`0\k`) to show it.

## Font

Golden case: `edit/font`. Each acts on `range`. With `on` omitted, a toggle flips the range's
state and returns the new one.

| Action | Command | Params | Result |
|---|---|---|---|
| Bold | `home.bold` | `{range, on?}` | `{"on": bool}` |
| Italic | `home.italic` | `{range, on?}` | `{"on": bool}` |
| Underline | `home.underline` | `{range, on?, style?: single\|double\|singleAccounting\|doubleAccounting}` | `{"on": bool}` |
| Strikethrough | `home.strikethrough` | `{range, on?}` | `{"on": bool}` |
| Size | `home.fontSize` | `{range, size: 14}` (points) | — |
| Family | `home.fontName` | `{range, name: "Arial"}` | — |
| Colour | `home.fontColor` | `{range, color: "#C00000" \| "auto" \| {theme: 4, tint: -0.25}}` | — |

## Fill and borders

Golden case: `edit/fill and borders`.

| Action | Command | Params | Result |
|---|---|---|---|
| Fill colour | `home.fillColor` | `{range, color: "#FFFF00" \| "none" \| {theme, tint}}` | — |
| Borders | `home.borders` | `{range, preset, style?: thin\|medium\|thick\|dashed\|dotted\|double\|hair\|…, color?}` | — |

`preset` values:

- `all`, `outside`, `inside`, `insideHorizontal`, `insideVertical`;
- `top`, `bottom`, `left`, `right`;
- `thickOutside`, `thickBottom`, `doubleBottom`, `topBottom`, `topThickBottom`,
  `topDoubleBottom`;
- `diagonalDown`, `diagonalUp`;
- `none`, which removes every border in the range.

## Alignment

Golden case: `edit/alignment`.

| Action | Command | Params | Result |
|---|---|---|---|
| Left, center, right | `home.alignLeft`, `home.alignCenter`, `home.alignRight` | `{range}` | — |
| Top, middle, bottom | `home.alignTop`, `home.alignMiddle`, `home.alignBottom` | `{range}` | — |
| Wrap | `home.wrapText` | `{range, on?}` | `{"on": bool}` |
| Merge & center | `home.mergeCenter` | `{range}` | — |
| Merge | `home.mergeCells` | `{range}` | — |
| Merge across (row by row) | `home.mergeAcross` | `{range}` | — |
| Unmerge | `home.unmergeCells` | `{range}` | — |

Merging keeps only the top-left cell's value and drops the others without a request or a
warning. Excel asks first, so the editor must ask before it merges a range that holds more than
one value (the golden case's `lost` is gone).

## Data

Golden case: `edit/sort and filter`.

| Action | Command | Params | Result |
|---|---|---|---|
| Sort ascending | `data.sortAscending` | `{range, column?: "B"}` | `{"sorted": "A2:B4"}`. GridCraft detects a header row as Excel does, and leaves it in place. |
| Sort descending | `data.sortDescending` | `{range, column?}` | `{"sorted"}` |
| Sort with a forced header or several keys | `data.sort` | `{range, header?: bool, keys: [{column, order: asc\|desc}]}` | `{"sorted"}` A sort moves each cell's comment, note and link with it. |
| Filter on or off | `data.filter` | `{range}`, a toggle on the range's current region | `{"filter": true, "range": "A1:B4"}`, then `{"filter": false}` |
| Clear the filter's criteria | `data.clearFilter` | `{}` | — |

## Rows and columns

Golden case: `edit/row heights and column widths`. Sizes are in 1/96 inch (points × 4/3);
the viewport answers in points.

| Action | Command | Params | Result |
|---|---|---|---|
| Row height | `home.rowHeight` | `{rows: "2:3", height: 24}` (24 → 18 pt), a custom height | — |
| Column width | `home.columnWidth` | `{cols: "B:D", width: 100}` (100 → 75 pt) or `{cols, chars: 12}` (characters of the Normal font's digits) | — |
| Auto-fit row height | `home.autofitRowHeight` | `{rows}` | —. Clears the custom height. GridCraft fits the row to its content, and a row it leaves unsized is measured by Senko (the engine's autorows module). |
| Auto-fit column width | `home.autofitColumnWidth` | `{cols}` | — (GridCraft's estimate of the widest cell) |

Rows the file doesn't size are as tall as their content in `SS_VIEWPORT` and `SS_LAYOUT`
(golden cases `edit/automatic row heights` and `view/viewer/v02-auto-rows.xlsx`). A row whose
stored height goes away gets its measured height back: auto-fit of a custom row
(`edit/auto-fit a custom row of turned text`) and an undone row height
(`edit/undo a row height after the sheet was measured again`), with layouts read between the
steps as a grid would. An edit in a
row with a large font or wrapped text runs GridCraft's own fit, which stores its height; a
stored height is shown as it is.

## History

Golden case: `edit/history`.

| Action | Command | Params | Result |
|---|---|---|---|
| Undo | `edit.undo` | `{steps?: 1}` | `{"undone": "Enter Cell"}` (the label of the last step undone; `cell.set` is "Enter Cell"). Nothing to undo fails as `engine`; `SS_COMMANDS` shows it disabled then. |
| Redo | `edit.redo` | `{steps?: 1}` | `{"redone": label}`, or `engine` when there is nothing to redo |
| History list | `history.list` | `{}` | `{"undo": [labels, newest first], "redo": [labels, next first]}` |

An `SS_EDIT` batch is one step labelled `Senko Edit`. GridCraft keeps 100 steps.

## Exceptions in `SS_COMMANDS`

Every command id in these tables is in `SS_COMMANDS`, and every one is `enabled` after an edit,
an undo and a copy (golden case `edit/every command of the table is enabled`). Three depend on
the session:

- `edit.undo` is disabled while there is nothing to undo.
- `edit.redo` is disabled while there is nothing to redo.
- `edit.pasteSpecial` is disabled until GridCraft holds a copy.

A blank workbook shows the first two disabled.

# Charts and PivotTables (R5, the editors only)

The commands below are for the editors' chart and PivotTable UI. They are **not** in the
agent's allowlist: `agent.md` allows the tables above this part only, and an agent edit that
sends one is refused as `not_allowed`. The agent sees charts and PivotTables through
`SS_AGENT outline`. `edit/every command of the table is enabled` covers these tables too.

## Charts

Golden cases: `chart/charts made by commands` (insert, change type, delete), `chart/chart
commands` (every other command in the table), `chart/every kind`, `chart/appearance, scale and
bad requests` and `chart/dark appearance of each family` (the display list of every kind
GridCraft models, from `reader/r06-charts.xlsx`, light and dark), `chart/bounds` (the
render bounds) and `chart/series formulas that only look like literals` (what never reaches
GridCraft's evaluator).

A sheet's charts are the `charts` of its `SS_LAYOUT`: each `{id, kind, title?, autoTitle?,
series, pivot?, anchor}` in points, then each chart GridCraft skipped when the file was opened
(`{kind: "unsupported", type, reason, part, anchor}`). Draw a chart with `SS_CHART_RENDER
{sheet?, chart: id, width, height, scale?, appearance?: light|dark}` at its anchor's unzoomed
size. `senko_sheets.h` is the contract both hosts implement: the items, the drawing rules (caps,
joins, fill rule, dashes, zoom), the text rules (always the system sans, each run anchored start, middle or end in its box,
fitting a wider real text), the
bounds and what `capped` names. The engine's `charts.rs` is its reference. The list changes only
with the workbook, so read it again after any edit (a row insert moves a chart's anchor).

- **Ids** are GridCraft's object ids: stable while the workbook is open (edits, undo and
  `chart.move` keep a chart's id), shared with pictures, shapes, tables and PivotTables, new for
  a new chart (a freed id can come back), and renumbered when the file is opened again. Keep
  selection by id only within a session.
- **`range`** is the cells the chart covers by the sheet's stored sizes, for labels and
  accessibility; place and size the chart by `row`, `col`, `dx`, `dy`, `width` and `height`.
- **`title`** is what GridCraft draws: the chart's own, or (`autoTitle: true`) its only series'
  name.
- **Skipped charts** follow row and column inserts and deletes, sheet renames and moves, and
  undo (a hidden defined name keeps each one's cell; saves leave the names out). They leave the
  list once an `.xlsx` or `.xlsm` save, or a kept prepared edit, wrote the workbook without
  them. `reason` is English; localize from `type`.

The commands take GridCraft's model unit for sizes and offsets: 1/96 inch, points × 4/3.

| Action | Command | Params | Result |
|---|---|---|---|
| Insert a recommended chart | `insert.recommendedCharts` | `{range, type?, subtype?}` | `{"chart": id}`: without `type`, the first of `insert.chartRecommendations` |
| Insert a chart | `insert.chart` | `{range: "A1:C4", type?: column\|bar\|line\|pie\|doughnut\|area\|scatter\|bubble\|radar\|combo\|histogram\|waterfall\|funnel\|treemap\|sunburst\|boxWhisker\|stock, subtype?: clustered\|stacked\|stacked100\|markers\|lines, title?, at?: "E2", width?, height?}` | `{"chart": id}`. The first row and column of the range name the series and categories, as Excel guesses them. |
| Suggest chart types | `insert.chartRecommendations` | `{range}` | `[{type, subtype, label}]`, best first (a read) |
| Change type, title, legend and more | `chart.set` (or `chart.changeType`) | `{chart: id, type?, subtype?, title?, legend?: none\|bottom\|top\|left\|right, dataLabels?, gridlines?, style?, xTitle?, yTitle?, at?, width?, height?, dx?, dy?}` | —. `title: ""` removes the title. |
| Add or remove an element | `chart.addElement` | `{chart, element: title\|legend\|dataLabels\|gridlines\|axisTitles\|smooth, on?, position?}` | `{"chart"}` |
| Quick layout | `chart.quickLayout` | `{chart, layout: 1..6}` | `{"chart"}` |
| Switch rows and columns | `chart.switchRowColumn` | `{chart}` | — |
| Change the data | `chart.selectData` | `{chart, range?: "Sheet1!A1:D7", byRows?, categories?, removeSeries?: [index]}` | `{"chart"}` |
| Colours | `chart.changeColors` | `{chart, palette: colorful\|monochrome\|accent1…accent6 \| colors: ["#RRGGBB", …]}` | `{"chart"}` |
| One series' colour | `chart.formatSelection` | `{chart, series: index, color: "#RRGGBB"}` | `{"chart"}` |
| A series' fill | `chart.shapeFill` | `{chart, series?, color: "#RRGGBB"}` (or `{kind: "shape", id?, color}` for a drawn shape) | `{"chart"}` |
| A drawn shape's outline | `chart.shapeOutline` | `{kind: "shape", id?, color: "#RRGGBB"}` (shapes only; no chart form) | — |
| Resize the values block | `chart.setValuesRange` | `{chart, range: "B2:C9"}`: the block every series' values come from, one column or row per series, on the data's sheet | `{"chart", "values": "Sheet1!B2:C9"}`. Series names and category labels that line up follow the block, and series keep their formatting. Refused (`engine`) for text that is no range, a range on another sheet, and a chart whose series are not one block of cells. Golden case: `edit/chart values range`. |
| Move to another sheet or cell | `chart.move` | `{chart, sheet?: name, at?: "B2"}`, with the chart's sheet active (GridCraft looks for `chart` there) | — |
| Delete | `chart.delete` | `{chart}` | — |

`insert.chart`'s type and subtype give the kind in the chart list: `column` with `stacked` is
`columnStacked`, `line` with `markers` is `lineMarkers`, `scatter` with `lines` is
`scatterLines`, and so on (`chart_kind` in GridCraft's `cmd/insert.rs`).

GridCraft models 25 kinds and draws each one. A file's 3-D charts are read as their 2-D kind,
bar-of-pie and pie-of-pie as a pie, and a Pareto chart as a histogram. Surface charts, map
charts and chart sheets are not modelled: GridCraft skips them with a warning
(`chart_unsupported`, `sheet_skipped`), the chart list shows the skipped charts on a worksheet
as `unsupported`, and a save removes them.

## Pivot tables

Golden cases: `edit/pivot tables` (create, the field list, the four areas, aggregation, moving,
filtering, sorting, collapsing, layout and refresh), `edit/pivot tables: refusals, replace,
calculated fields, dates and charts`, and `edit/pivot tables: a new sheet, report filters and a
table`. Every step's answer is pinned. These are all of GridCraft's PivotTable commands at the
pin; there is no other way to change a PivotTable.

Each command is one undo step and renders the report again: its cells are ordinary cells, so
`SS_VIEWPORT` shows them and a structural change moves the report's `range`.

**Naming a PivotTable.** `pivot` takes the PivotTable's `name` (any case) or its numeric `id`,
looked for on the active sheet first, then on every other sheet. Without `pivot`, GridCraft
uses the PivotTable whose report holds the active cell, else the last one on the active sheet,
else fails as `engine`. Send `pivot` every time, as with ranges.

**Fields** are the source's header texts (any case). A value field is also named by its caption
(`Sum of Sales`) in `field` where a value field is meant. The areas are `rows`, `columns`,
`values` and `filters` (`row`, `column`, `cols`, `value`, `data` and `filter` work too).
Functions: `sum`, `count`, `average`, `max`, `min`, `product`, `countNumbers`, `stdDev`,
`stdDevP`, `var`, `varP`. A numeric field added to values sums; any other counts.

**The report's place.** A report that would cover cells holding data fails as `engine` with
"There's already data in Sheet1!F3. Do you want to replace it? (Run again with replace: true
to overwrite.)": ask the user, then send the same command with `replace: true`. Every command
below that renders the report takes `replace`. A report can't overlap another PivotTable, a
table or its own source data, or run off the sheet (`engine`, with GridCraft's message).

**Results.** Every command that changes a PivotTable answers with its report's `range` (A1,
on the PivotTable's sheet) beside what the table says.

**Refusals.** Every refusal of a PivotTable command (the commands of this section and
`data.refreshAll`) carries a `reason`, beside `code` and `message`. Act on the reason, never on
the message (it is GridCraft's English). Senko's own refusals (`limit`, `blocked`, `stale`) keep
their codes and have none.

| `reason` | When | The UI |
|---|---|---|
| `would_overwrite` | the report would cover cells holding data | ask "Replace the data?", then send the same command with `replace: true` |
| `overlaps_pivot`, `overlaps_table`, `overlaps_source` | the report would cover another PivotTable, a table, or its own source data | ask for another place |
| `no_room` | the report would run off the sheet or is too large | ask for another place |
| `no_source` | the source isn't a range with a header row, or `table.summarizePivot` has no table | ask for a source |
| `source_too_large` | the source is too large for a PivotTable | |
| `no_pivot` | `pivot` names no PivotTable (or none is at the selection) | read `pivot.list` again |
| `bad_field` | a field isn't in the source, or isn't in the area named | read `pivot.fields` again |
| `bad_area` | an unknown area, or a calculated field outside values | |
| `name_taken` | a PivotTable, value or calculated field name is in use | ask for another name |
| `bad_name` | an empty or over-long name | |
| `too_many_fields` | more than 32 row and column fields, or 256 value fields | |
| `empty_filter` | a filter that selects no item | |
| `cannot_group` | grouping a field that isn't numbers or dates | |
| `bad_formula` | a calculated field's formula doesn't work | show the message under the field |
| `no_value_cell` | `pivot.showDetails` on a cell that is no value, subtotal or grand total of a report | say so; nothing to list |
| `details_off` | `pivot.showDetails` while the PivotTable's Enable show details option is off | offer to turn it on (`pivot.options`) |
| `protected` | the sheet or workbook is protected | |
| `bad_param` | an unknown function, order, layout, `showAs` or other parameter value | |
| `other` | anything else GridCraft refuses | show the message |

Golden steps pin `would_overwrite`, `bad_field`, `no_pivot`, `empty_filter`, `cannot_group`,
`name_taken`, `overlaps_source`, `bad_param` and `bad_area` (engine `pivots.rs` has the
mapping from GridCraft's messages at the pin). GridCraft gives text only, so the engine matches
the fixed start of each message with every backtick-quoted span (the user's field, name or
sheet) emptied: a field named `protected` that isn't in the source is `bad_field`, never
`protected` (`tests/workbook.rs`).

| Action | Command | Params | Result |
|---|---|---|---|
| Create from a range | `insert.pivotTable` | `{source: "A1:D7" \| "Sheet1!$A$1:$D$7" \| table name, destination?: "new" \| "Sheet1!F2", name?, rows?: [field \| {field, group?: years\|quarters\|months\|days}], columns?: […], values?: [field \| {field, func?, name?}], filters?: [field], replace?}` | `{"id", "name", "sheet", "anchor", "range", "source", "fields": [header texts]}`. A bare `source` is on the active sheet. `destination` `"new"` (the default) inserts a sheet named `SheetN` **before** the active sheet, puts the report at A3, and makes that sheet active. Without `name`, `PivotTable1`, `PivotTable2`, … A name another PivotTable has fails. |
| Create from a table | `table.summarizePivot` | `{table: "Orders", destination?, replace?}` | as `insert.pivotTable`, with `source` the table's name |
| Suggest layouts | `insert.recommendedPivotTables` | `{source}`; `{source, apply: index, destination?}` creates that one | `{"source", "suggestions": [{index, title, rows, columns, values: [{field, func}]}]}`; revision unchanged without `apply` |
| The field list | `pivot.fields` (or `pivot.fieldList`) | `{pivot}` | the PivotTable (as `pivot.list` gives it) plus `"fields": [{name, numeric, date, samples: up to 5 labels, areas: [area], calculated?, formula?}]` and `"records"`, the source's data rows. A read: revision unchanged. |
| Every PivotTable | `pivot.list` | `{}` | `[{"id", "name", "sheet", "anchor", "range", "source", "rows" and "columns": [{field, sort, group, collapsed: [labels]}], "values": [{field, func, name, showAs, numberFormat}], "filters": [{field, selected: [labels] \| null, report}], "layout", "grandTotalsRows", "grandTotalsCols", "subtotals": top\|bottom\|none, "style", "showHeaders", "calculatedFields": [{name, formula}]}]` (a read). `report` is false for an item filter on a row or column field, true for a report filter. |
| Add a field | `pivot.addField` | `{pivot, field, area, func?, name?, position?: index, replace?}` | `{"field", "area", "range"}`. A row or column field leaves the other axis; a value field gets the caption `Sum of Sales`, then `Sum of Sales2`, … At most 32 row and column fields and 256 value fields. |
| Remove a field | `pivot.removeField` | `{pivot, field (or a value caption), area?, replace?}` | `{"range"}`. Without `area`, from every area it is in. |
| Move a field | `pivot.moveField` | `{pivot, field, from: area, to: area, position?: index, replace?}` | `{"field", "to", "range"}`; within one area (`from` = `to`), `{"range"}` |
| Aggregation and value settings | `pivot.valueSettings` | `{pivot, field: caption or source field \| index: n, func?, name?, showAs?: normal\|percentOfGrandTotal\|percentOfColumnTotal\|percentOfRowTotal\|runningTotal\|rank, numberFormat?: "0.0" \| null, replace?}` | `{"name", "range"}`. A caption GridCraft made follows the function (`Sum of Sales` → `Average of Sales`); one the user typed stays. |
| Filter items | `pivot.filter` | `{pivot, field, selected: [labels] \| null (all), replace?}` | `{"field", "range"}`. Works on any source field: a row or column field hides the other items, a report filter (a field in `filters`) filters the whole report. An empty list fails (`engine`, "You must select at least one item."). |
| Sort a field | `pivot.sort` | `{pivot, field, order: asc\|desc\|none, replace?}` | `{"range"}` (row and column fields) |
| Group dates or numbers | `pivot.group` | `{pivot, field, by: years\|quarters\|months\|days\|none, replace?}` | `{"range"}`. The field must be numeric (dates are serial numbers) and in rows or columns. |
| Collapse or expand items | `pivot.collapse` | `{pivot, field, items?: [labels] (default all), collapse?: true, replace?}` | `{"collapsed": [labels], "range"}` |
| Layout | `pivot.layout` | `{pivot, layout?: compact\|outline\|tabular, grandTotalsRows?, grandTotalsCols?, subtotals?: true\|false\|top\|bottom\|none, style?: "PivotStyleLight16", showHeaders?, replace?}` | `{"layout", "range"}` |
| Report layout | `pivot.reportLayout` | `{pivot, layout: compact\|outline\|tabular}` | as `pivot.layout` |
| Grand totals | `pivot.grandTotals` | `{pivot, mode: off\|on\|rows\|columns}` or `{pivot, rows?, cols?}` | as `pivot.layout`. `rows` is the total row at the bottom, `columns` the total column at the right. |
| Subtotals | `pivot.subtotals` | `{pivot, mode: none\|top\|bottom}` | as `pivot.layout` |
| Style | `pivot.style` | `{pivot, style: "PivotStyleMedium9"}` | as `pivot.layout` |
| Calculated field | `pivot.calculatedField` | `{pivot, name, formula: "=Sales*0.1", values?: true}`, or `{pivot, name, delete: true}` | `{"name", "formula", "calculatedFields", "range"}`; a deletion `{"name", "deleted": true, "range"}`. The formula uses field names (quoted with `'` when they have spaces) and runs on each cell's sums. A new one goes into values unless `values: false`. Without `name`, GridCraft asks for its dialog (a `requests` entry), which the editors don't use. |
| Refresh one | `pivot.refresh` | `{pivot, replace?}` | `{"records", "range"}`. A PivotTable is not refreshed by edits to its source: refresh after them, as in Excel. |
| Refresh all | `data.refreshAll` | `{replace?}` | `{"refreshed": n, "errors": [messages]}` |
| Change the source | `pivot.changeSource` | `{pivot, source, replace?}` | `{"source", "dropped": [every row, column, value and filter entry whose field the new source lacks], "range"}`. A calculated field's value entry is dropped too, whatever its formula uses, but its definition stays (`pivot.fields` still lists it in `calculatedFields`); delete it with `pivot.calculatedField`. |
| Show Details | `pivot.showDetails` | `{cell: "B5"}`: a value, subtotal or grand total cell of a PivotTable on the active sheet | `{"sheet", "records"}`: the source records behind that value, under the source's headers, on a new sheet inserted **before** the active one (which stays active in the engine; show the new sheet). Golden case: `edit/pivot tables: show details`. |
| Options | `pivot.options` | `{pivot, enableShowDetails?: bool}` | `{"enableShowDetails"}`; without the option, a read. `pivot.list` gives each PivotTable's `enableShowDetails` too. |
| PivotChart | `insert.pivotChart` | `{pivot, type?: column\|bar\|line\|pie\|area\|…, subtype?, title?, at?: "H2", width?, height?}` | `{"chart", "pivot", "series"}`. The chart list shows it with `"pivot": "Sheet1!Sales"`; it follows refreshes and layout changes. |
| Remove | `pivot.delete` | `{pivot}` | `{}`. The report's cells are cleared. |

PivotTables in a file GridCraft reads keep their layout, and their reports show the cached
values until a refresh. Senko's save check counts a PivotTable's cells but not its calculated
fields' formulas (spec §5.2).

# Analysis, auditing, outlines and Solver (GridCraft v0.20.0, the editors only)

These commands came with GridCraft v0.20.0. Like the charts and PivotTables above they are for
the editors' own UI and are **not** in the agent's allowlist. `edit/every command of the table
is enabled` covers these tables too.

**Refusals the editors act on** carry a `reason` beside `code` (`engine`) and `message`
(engine `tools.rs` has the mapping from GridCraft's messages at the pin). Every other refusal
of these commands has GridCraft's English message and no reason.

| `reason` | When | The UI |
|---|---|---|
| `would_overwrite` | `range.move`, `analysis.addTotal`, `analysis.addSparklines` or `data.solverSaveModel` would write over cells that hold data | ask "Replace the data?", then send the same command with `overwrite: true` |
| `no_numbers` | `analysis.addTotal` or `analysis.addSparklines` on a selection without numbers (or without data) | say so |
| `no_list` | `data.validationList` on a cell without a list validation | the cell has no list to pick from |
| `no_cells` | `formulas.selectPrecedents` or `formulas.selectDependents` on a cell that has none | say so |

## Analysis and auditing

Golden case: `edit/analysis, auditing and moving`.

| Action | Command | Params | Result |
|---|---|---|---|
| Quick Analysis › Totals | `analysis.addTotal` | `{range, function?: sum\|average\|count\|min\|max\|percentTotal\|runningTotal, direction?: columns\|rows, overwrite?}` | `{"function", "direction", "output": "B4:C4", "cells"}`. `columns` (the default) writes one formula per column in the row under the block, `rows` one per row in the column right of it; `percentTotal` and `runningTotal` write a block of the same shape, right of the data (`columns`) or under it (`rows`). A header row (or label column) of text is skipped, and so is a column without numbers. One undo step. |
| Quick Analysis › Sparklines | `analysis.addSparklines` | `{range, type?: line\|column\|winLoss, direction?: rows\|columns, markers?, overwrite?}` | `{"output", "sparklines"}`. The sparklines are kept and saved, but `SS_VIEWPORT` carries none, so no Senko grid draws them yet: the editors don't offer this one. |
| Text to numbers | `formulas.convertToNumber` | `{range}` | `{"converted": n}`: the cells whose text is a number (`'12`) become numbers. With nothing to convert it still makes an (empty) undo step. |
| Trace an error | `formulas.traceError` | `{cell}` | `{"sheet", "cell", "error", "source": {sheet, cell} \| null, "arrows": [{from: {sheet, range}, to: {sheet, cell}, kind: "error" \| "precedent"}], "truncated"}`: from the cell back to the cell the error starts in. A cell without an error gives `error` and `source` null and no arrows. A read. |
| Trace precedents | `formulas.tracePrecedents` | `{cell}` | `[{"sheet", "range"}]`: what the cell's formula reads (a read) |
| Trace dependents | `formulas.traceDependents` | `{cell}` | `[{"sheet", "cell"}]`: the cells whose formulas read it (a read) |
| Select precedents | `formulas.selectPrecedents` | `{cell, all?: true}` | `{"active", "selection": "B2,E1,E2"}`: GridCraft's selection moves to the cells on the active sheet (`all`: every level). Revision unchanged. |
| Select dependents | `formulas.selectDependents` | `{cell, all?: true}` | as `formulas.selectPrecedents` |
| Remove arrows | `formulas.removeArrows` | `{}` | —. The arrows are the editor's own drawing; the command keeps nothing. |
| A list validation's entries | `data.validationList` | `{cell, search?}` | `{"items": [text], "truncated"}`: the cell's list, or with `search` the entries with a word that starts with it (case and Latin accents ignored). At most 10,000 entries. A read. Enter the picked one with `cell.set`. |
| Move cells (drag and drop) | `range.move` | `{range, to: "C3", overwrite?}` | `{"pasted": "C3:D4"}`: a cut and paste in one undo step ("Drag and Drop"); formulas that read the cells follow them. |
| The selection's next corner | `selection.nextCorner` | `{}` | `{"active", "selection"}`: the active cell moves clockwise to the next corner of GridCraft's selection. The editors keep their own selection and don't use it. |

## Outlines

Golden case: `edit/outlines`. A sheet's layout has `outline` when rows or columns are grouped:
`{"rows": 0…7, "cols": 0…7, "summaryBelow", "summaryRight"}`, the deepest group level on each
axis and where the summary lines sit. The level buttons go from 1 to the deepest level plus one
(which shows everything). Collapsed lines are `hidden` runs of the layout, as any hidden line.

| Action | Command | Params | Result |
|---|---|---|---|
| Group | `data.group` | `{rows: "2:5"}` or `{cols: "B:C"}` | —. One level deeper, up to 7. |
| Ungroup | `data.ungroup` | `{rows}` or `{cols}` | —. One level less. |
| Hide or show a group's detail | `data.hideDetail`, `data.showDetail` | `{rows}` or `{cols}`, `level?` | — |
| Show a level | `data.showLevels` | `{rows?: 1…8, cols?: 1…8}` | —. 1 shows only the top-level summaries. |
| Summary position | `data.outlineSettings` | `{summaryBelow?: bool, summaryRight?: bool}` | `{"summaryBelow", "summaryRight"}`; without either, a read |

## Solver

Golden case: `edit/solver models`. A solve keeps its model on the sheet (hidden names, as Excel).

| Action | Command | Params | Result |
|---|---|---|---|
| Solve, or read the sheet's model | `data.solver` | `{objective: "B10", goal?: max\|min\|value, value?, variables: "B2:B4", constraints?: ["B5 <= 10", "B2 int"], method?: grg\|simplex\|evolutionary, keep?, saved?: true}`; `{}` reads | `{"status": optimal\|converged\|cannotImprove\|iterationLimit\|infeasible\|unbounded\|notLinear, "message", "objective", "values": {cell: number}, "original", "model", "evaluations", "changed"}`. `{}` answers `{"model": the saved model \| null}` and asks for GridCraft's dialog in `requests`, which the editors ignore. `saved: true` solves the sheet's model. |
| Save the model to cells | `data.solverSaveModel` | `{to: "H1", overwrite?}` | `{"range": "H1:H5"}`: the model down a column as formulas, its options last |
| Load a model from cells | `data.solverLoadModel` | `{from: "H1"}` | `{"model"}`, which becomes the sheet's model |
| Reset | `data.solverReset` | `{}` | `{"removed", "masked"}`: the sheet's model is gone |
| Reports | `data.solverReport` | `{reports: [answer\|sensitivity\|limits]}` | `{"sheets": [names]}`: each report on a new sheet before the model's |
