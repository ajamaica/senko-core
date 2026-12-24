# Senko's GridCraft patches

Senko builds GridCraft at `fc9fd456b70041e7beced6d295085b83349c3ea3` (v0.20.0) with the
eighteen patches in this folder. Each section below is the patch's own message, written to
become an upstream issue or pull request. Nothing has been opened upstream yet.

- 0001 to 0004 add items Senko's layer calls and change nothing a file reads as or a command
  does. `api-only.txt` lists them: `deps/prepare_gridcraft_patched.sh --unpatched` applies only
  these (and a stand-in for 0010's `display_chars`), which is the tree the reader pins in
  `src/shared/sheets/reader/cases.json` are written on.
- 0005 to 0011 fix what editing a workbook showed: version numbers read as dates, parse errors
  about text nobody typed, name refusals without a reason, text that lost its apostrophe when
  read, a paste that dropped what ran past the sheet's edge, the formula length counted with
  the prefixes a file adds, and a table copied out of its sheet once for every lookup into it.
- 0012 to 0016 are reader patches: 0012 changes how a workbook whose Normal font isn't
  Calibri 11 reads its column widths, and 0013 to 0016 bound the memory a small hostile file
  can make the reader copy. They change gridcraft-xlsx only. The package, XML, CSV, `.xls`,
  `.xlsb` and `.ods` readers themselves are now the craft-* crates of
  https://github.com/storytold/craft-libs, pinned by GridCraft's lock at `8fa4db64`, which this
  folder cannot patch.
- 0017 is an upstream fix made after the pin, carried until the pin passes it.
- 0018 is a reader patch found while moving to this pin: a table part named many times.

All eighteen apply in order to the commit above. With them, GridCraft's tests for the eleven
library crates Senko links (core, numfmt, formula, functions, model, calc, xlsx, chart, pdf,
math, engine) give 2,641 passed, 0 failed, 5 ignored, and gridcraft-xlsx with `read-stats`
gives 518 passed. No upstream test's expectation changed. The UI, the MCP server and the apps
were not built with the patches; 0008 changes what the UI's cell editor starts from for text
that needs an apostrophe, and 0011 adds two methods with default bodies to the calc crate's
`Host` trait and a field to `Calc`.

| Patch | Files | Lines |
|---|---|---|
| 0001 xlsx: publish the .xls Workbook stream for a pre-scan | xlsx: `lib.rs`, `tests/xls_tests.rs`, `xls.rs` | +32 −1 |
| 0002 xlsx: an optional read-stats feature counts part reads per thread | xlsx: `Cargo.toml`, `lib.rs`, `package.rs`, `sheet_read.rs`, `tests/pivot_tests.rs` | +51 −0 |
| 0003 xlsx: publish the built-in number format table | xlsx: `lib.rs`, `tests/locale_numfmt.rs` | +12 −0 |
| 0004 engine: open a file with the row heights it stores | engine: `io.rs`, `tests.rs` | +28 −2 |
| 0005 core: read dotted numbers as a date only with a four-digit year | core: `parse.rs` | +14 −1 |
| 0006 formula: name a token by its text in a parse error | engine: `tests.rs`; formula: `parser.rs` | +41 −1 |
| 0007 engine: a refused name says which rule it broke | engine: `cmd/formulas.rs`, `cmd/insert/table.rs`, `tests.rs` | +75 −18 |
| 0008 engine: cell.get gives text that reads as something else its apostrophe | engine: `cmd/inspect.rs`, `display.rs`, `tests.rs` | +53 −7 |
| 0009 engine: refuse pasted text that runs past the edge of the sheet | engine: `cmd/edit/clipboard.rs`, `tests.rs` | +27 −0 |
| 0010 formula: count the length limit as the formula shows; unions evaluate in a loop | calc: `eval.rs`; engine: `tests.rs`; formula: `lib.rs`, `parser.rs`, `tests.rs` | +225 −14 |
| 0011 calc: a pass keeps the array of a block that is read again | calc: `eval.rs`, `recalc.rs`, `recalc/pass_host.rs`; engine: `tests.rs` | +118 −3 |
| 0012 xlsx: measure column widths in the Normal font's digits | xlsx: `read.rs`, `sheet_read.rs`, `sheet_write.rs`, `tables.rs`, `tests/fixtures.rs` | +139 −17 |
| 0013 xlsx: share each parsed pivot cache between its PivotTables | xlsx: `pivot/read.rs`, `tests/pivot_tests.rs` | +43 −3 |
| 0014 xlsx: cap conditional-format range copies by ranges, for the whole workbook | xlsx: `read.rs`, `sheet_read.rs`, `sheet_read/rules.rs`, `tests/malformed.rs` | +64 −25 |
| 0015 xlsx: charge the copies of a hyperlink over a range to one budget for the workbook | xlsx: `read.rs`, `sheet_read.rs`, `tests/malformed.rs` | +46 −1 |
| 0016 xlsx: cut comment author and person names to 255 characters | xlsx: `read.rs`, `sheet_read.rs`, `sheet_read/parts.rs`, `tests/malformed.rs` | +42 −4 |
| 0017 engine: a new chart takes Excel's default style, not the grey one | engine: `cmd/forecast.rs`, `cmd/insert/chart.rs`, `cmd/pivot/charts.rs`, `tests/it/chart_default_style.rs`, `tests/it/main.rs`, `tests/it/pivotchart_link.rs` | +103 −3 |
| 0018 xlsx: read a table part once a sheet, and bound table columns across sheets | xlsx: `read.rs`, `sheet_read.rs`, `tests/malformed.rs` | +123 −13 |

## 0001 xlsx: publish the .xls Workbook stream for a pre-scan

What: `xls_workbook_stream(bytes)` returns the `Workbook` stream of a compound file as
`read_xls` reads it: the root-level stream of that name, found and read with `craft-cfb` the
way `craft-xls` finds and reads it, or `None` when the file has none. Nothing the reader does
changes.

Why: a caller that wants to bound the reader's work before it runs (records walked, shared
formulas expanded, formula text decoded) has to see the bytes the reader will parse. The
compound-file lookup is private to `craft-xls`, and a caller that reads the stream with another
compound-file library may not see the same bytes (a hostile directory can hold two `Workbook`
entries). `craft-xls` now bounds shared formulas itself (a template of at most 8,192 characters,
262,144 expansions a sheet, 256 MiB of text), which is more than a phone should spend, so
Senko's pre-scan (`policy/xls.rs`) still walks the stream first.

Test: the stream comes back for a mini-stream and a regular-sector workbook, `None` for a BIFF5
`Book` stream, an error for a file that isn't a compound file, and the workbook still reads.

## 0002 xlsx: an optional read-stats feature counts part reads per thread

What: with the `read-stats` feature, `read_stats::take` returns how often each part was read on
the calling thread since the last call: the parts this crate asks the package for by name, and
a worksheet part once for each read of its sheet. Nothing is counted, and nothing is compiled,
without the feature.

Why: an embedder that runs the reader on a worker thread needs to test that a workbook is read
there, once, and not again by the checks around the read. The counts are the only view of that
from outside the crate.

## 0003 xlsx: publish the built-in number format table

What: `gridcraft_xlsx::builtin_format` (the code a built-in `numFmtId` stands for) is exported.

Why: the table moved here from gridcraft-numfmt, where it was public, and a caller that checks
which format codes a file may name needs the built-in ones.

## 0004 engine: open a file with the row heights it stores

What: `io::open_bytes_as_stored` opens a file as `io::open_bytes` does, without growing the rows
the file doesn't size to their content.

Why: the fit on open stores a height on every row with a large font or wrapped text, and grows a
height Excel saved when its own estimate is taller. A host that measures unsized rows itself
(Senko's viewer, with per-face metrics) needs to tell a stored height from none.

## 0005 core: read dotted numbers as a date only with a four-digit year

What: `parse_input` reads three numbers between dots as a date only when the year is written in
full (`3.15.2023`, `2023.03.15`). `1.2.3`, `10.0.26` and `3.15.23` stay text. Dates written
with `/` or `-` read as before, two-digit years included.

Why: the date parser split on `/`, `-` and `.` alike and read month, day, year, so the version
number `1.2.3` became 2 January 2003 (serial 37623) when typed, pasted or read from a CSV file,
and a column of versions or section numbers was silently turned into dates. Excel keeps such
text as text. Test: version numbers stay text, and the dotted, slashed and dashed dates give
serial 45000.

## 0006 formula: name a token by its text in a parse error

What: the parser's message names every kind of token by the text the user typed (`unexpected
`*``, `found the sheet name `Other!``).

Why: every token but `)`, `,` and the end was printed in its debug form, so a message read
`found Sheet("C2", Some("Data"))` or `unexpected Op("*")`. (GridCraft already reports the error
of the text as typed, not of the text with the parentheses entry adds.) Test: unfinished and
broken formulas give the expected messages, a typed stray `)` is still named, and missing
parentheses are still added.

## 0007 engine: a refused name says which rule it broke

formulas.defineName, table.rename and a new table answered every name they
refused with "The name that you entered is not valid.", so the caller could
not tell an empty name from one with a space, one that starts with a digit
or one that reads as a cell reference. name_problem names the rule and the
character for a defined name, and table_name_problem adds a table's two own
rules (no question mark, a backslash only first). Which names are accepted
is unchanged.

## 0008 engine: cell.get gives text that reads as something else its apostrophe

The model does not keep the apostrophe a text was typed with, and cell.get
answered '007 with the input 007: read and typed back, the text became the
number 7, and a text of =SUM(1,2) became a formula. The cell editor's
starting text already carries the apostrophe; display::input_text is that
rule on its own, and cell.get uses it. A cell in the Text format needs
none.

## 0009 engine: refuse pasted text that runs past the edge of the sheet

edit.paste with text wrote the cells that fit and dropped the others, and
still answered with the full count of rows and columns. A paste that does
not fit from its top-left cell is refused before anything changes, as an
insert that would push data off the sheet is.

## 0010 formula: count the length limit as the formula shows; unions evaluate in a loop

What: the parser's limit of 8,192 characters counts a formula as it is shown (`display_chars`,
exported): the `_xlfn.`, `_xlws.` and `_xlpm.` prefixes files add don't count, and
`_xlfn.ANCHORARRAY(x)` and `_xlfn.SINGLE(x)` count as `x#` and `@x`. Text over eight times the
limit is refused before it is tokenized. The evaluator folds a chain of unions inside
parentheses in a loop, as it already folds arithmetic chains.

Why: the limit counted the text as a file holds it, and the writer adds those prefixes, so a
formula typed at the limit with newer functions (`XLOOKUP`) was saved longer than the limit and
read back unparsed, as `#NAME?`. A union of more than about 400 references (`SUM((A1,A2,…))`)
nested one evaluator level per comma and gave `#NUM!`.

Test: formula tests count the shown form (an 8,189-character formula of `XLOOKUP` calls parses
with and without `_xlfn.`; `SORT`, `LET` parameters, `A1#` and `@` are counted as shown; `_xlfn.`
inside a string counts) and refuse a 100,000-term formula by its length. Engine tests: a
100,000-term formula through `cell.set`, `data.fromTextCsv` and a Replace, on a 512 KiB thread,
is refused each time; the longest chain of each binary operator and a union of 2,728 references
are set, evaluated, recalculated, filled down, shifted by a row insert, saved and read back with
the same formula and value on a 16 MiB thread, then freed on a 512 KiB thread; the 8,189-character
`XLOOKUP` formula saves with its prefixes and reads back parsed.

## 0011 calc: a pass keeps the array of a block that is read again

Every formula that reads a block as an array copied it out of the sheet:
a column of 5,000 VLOOKUPs into a table of 50,000 rows by two columns made
500 million copies of a value for one recalculation, and took 14 s at
opt-level 1. The workbook does not change during a pass, so the pass keeps
the array of a block the second time it is asked for and hands the same
array to the lookups that follow (0.9 s). A block read once (each formula
of a running total has its own) is not kept, at most 2,000,000 cells are,
and nothing is kept while a cell may hold a stand-in result (a circular
reference was met, iterative calculation, evaluations being abandoned to
bound the stack) or on a sheet with spilled cells, where a later array of
the pass could change what the block holds. Calc::last_range_cells counts
the cells copied, for the test.

## 0012 xlsx: measure column widths in the Normal font's digits

What: the reader converts `width`, `defaultColWidth`, `baseColWidth` and a sheet's unstated
default width with the maximum digit width of the workbook's Normal font
(`tables::max_digit_px`: the face's digit advance, for ten common faces, at the font's pixel
size), and the writer converts back with the same digit and leaves out a default width equal
to the base one.

Why: column widths are stored in characters of the Normal font, but were always converted with
Calibri 11's 7 px digit. Calibri 11, Aptos Narrow 11 and Arial 10 give 7, so those workbooks
read as before; a workbook whose Normal font is Arial 12 has a 9 px digit, an 80 px default
column and wider columns than GridCraft showed. (GridCraft already keeps the Normal style as the
default style.) Test: an Arial 10 workbook reads and saves as before, an Arial 12 workbook's
default width is 80 px and a 20.71-character column 186 px, and both save and read back the
same; widths round-trip at digit widths 6, 7, 8, 9 and 12.

## 0013 xlsx: share each parsed pivot cache between its PivotTables

What: a parsed pivot cache is kept behind an `Arc`, and every PivotTable that uses it (through
its own relationship or the workbook's cacheId) borrows it. `CacheIn` is no longer `Clone`, so
the compiler refuses a copy per table.

Why: the cache was already parsed once, but each PivotTable took a deep copy of it (every field
and every shared item label), so many tables on one large cache paid for it again each.

The model, the values, the warnings and the saved bytes are unchanged.

## 0014 xlsx: cap conditional-format range copies by ranges, for the whole workbook

What: the cap on what a sheet's conditional-format rules keep counts the ranges each rule
copies (4,000,000) instead of the cells those ranges cover, and it is charged across all the
sheets of a workbook instead of starting again for each.

Why: every rule copies its element's range list, so the cost is ranges x rules. Counting cells
dropped ordinary rules: one rule over A:Z covers 27 million cells and was refused with "past
4000000 kept range cells", though it costs one range. Counting per sheet let a workbook repeat
the worst case on every sheet: 20 sheets of 450 rules over 9,000 ranges (1.7 MB of XML) held
1.3 GB.

Tests: the upstream cap tests keep their numbers where they count one-cell ranges; the one that
expected a 4,000,000-cell block to fill the cap now expects whole-column and whole-sheet rules
to be kept, and a new one charges a second sheet against the first.

## 0015 xlsx: charge the copies of a hyperlink over a range to one budget for the workbook

What: every cell after the first of a <hyperlink>'s range charges the link's target and tooltip
bytes to a budget of 8 MiB shared by all the sheets of the workbook. Past it the rest of that
sheet's links are dropped with a warning, as the sheet's own budgets already do. A link's first
cell is never charged, so links on single cells are untouched.

Why: a link is copied into every cell of its range, and the budgets that bound it (10,000 cells
and 8 MiB) start again for each sheet, so a workbook repeats them on every sheet for the price
of one relationship: 50 sheets with one 8 KB target over 1,000 cells (414 KB of XML) held
430 MB.

## 0016 xlsx: cut comment author and person names to 255 characters

What: a note's author (from its part's <authors> list) and a threaded comment's person (the
display name in the workbook's person list) are kept to their first 255 characters. The author
prefix Excel repeats at the head of a note's text is still matched with the whole name.

Why: each note copies its author's name, and each thread and reply its person's name, so a long
name used by many comments grew by length x comments: one 1 MB name on 2,000 notes (1.2 MB of
XML) held 2.1 GB. Excel's own user name holds 52 characters.

## 0017 engine: a new chart takes Excel's default style, not the grey one

insert.chart, the PivotChart command and the forecast sheet made their
charts with style 1. Since explicit chart styles are drawn, style 1 is
the greyscale set, so every chart a command makes came out in greys.
Style 2 is the one Excel gives a new chart, and it draws in the theme's
accent colours.

This is the upstream fix 07275e86 (#2763), which landed after v0.20.0,
carried here with its tests.
## 0018 xlsx: read a table part once a sheet, and bound table columns across sheets

What: a sheet's table parts are read one at a time, and a part the sheet's `tableParts` name
again (by the same relationship or by another one to the same part) is not read again; the
repeats are counted in a warning. The columns of every table read are charged to a budget of
262,144 for the workbook, and a sheet reached after the budget is spent gets no tables, with a
warning. A threaded-comments part that several relationships of a sheet name is read once too.

Why: a table part is read and kept once for every `tablePart` element, so a 13 KB file whose
one sheet names one 2,000-column table part 2,000 times took 18 s and 1.5 GB to open. The same
part named once by each of many sheets costs the same for a slightly larger file. Excel refuses
a workbook that names a table twice, so no file it wrote reads differently.

Test: 600 references through two relationships give one table and the warning; of 140 sheets
that name one 2,000-column part, 132 keep their table and the 133rd says why it has none.


## The patches the earlier pin carried

The pin before this one (`fb3737aa`, 0.5.0) carried twenty-four patches. Each was tried against
v0.20.0 without Senko's patches, with the patch's own test where one could be run.

| Earlier patch | Now | Evidence at v0.20.0 |
|---|---|---|
| 0001 read parts once | 0018, rewritten | The package reader is craft-libs' and the code the patch changed is gone. A part is read when it is asked for, so a part two sheets name is parsed for each; what the earlier patch bounded, one sheet naming one table part 2,000 times (18 s and 1.5 GB for a 13 KB file), came back and is bounded again by 0018. |
| 0002 share pivot caches | 0013, rebased | Still needed: each PivotTable on a cache parsed and held its own copy of the cache's records. |
| 0003 share conditional-format ranges and dxfs | 0014, rewritten | Upstream now caps the copies per sheet; a workbook of many sheets still multiplied them, so the cap is for the workbook, with a warning when it cuts. |
| 0004 share hyperlink records | 0015, rewritten | Upstream copies a hyperlink to each cell of its range under a per-sheet budget; the budget is now one for the workbook. |
| 0005 share comment author names | 0016, rewritten | Authors are still stored per comment; names are cut to 255 characters (Excel's limit), which bounds the copies. |
| 0006 index array-formula ranges | obsolete | Upstream bounds the scan; 100,000 array formulas open in 2.3 s. |
| 0007 CSV fields without empty strings | obsolete | craft-csv caps a record at 16,384 fields and no longer builds a `String` per empty field. |
| 0008 formula length limit and iterative chains | 0010, rewritten | Upstream has the 8,192 limit and a nesting limit of 256; it counts the prefixes a file adds (`_xlfn.`, `_xlpm.`) and recursed through unions. The patch counts the formula as shown and evaluates unions in a loop. |
| 0009 read LET parameters without their file prefix | dropped, upstream | The patch's round-trip test passes unpatched. |
| 0010 keep the Normal style, measure widths in its digits | 0012, reduced | Upstream keeps the Normal style; the digit widths of other fonts were still missing. |
| 0011 publish the .xls Workbook stream | 0001, rewritten | The compound-file reader is craft-cfb's; the function now reads through it. |
| 0012 store a typed validation list in quotes | dropped, upstream | The patch's test passes unpatched. |
| 0013 rule formulas follow structural edits | dropped, upstream | The patch's test passes unpatched. |
| 0014 large edits skip the blocked-spill search | dropped, upstream | The patch's test passes unpatched. |
| 0015 report the problem in the formula as typed | 0006, reduced | Upstream reports positions in the text as typed; tokens were still named by kind. |
| 0016 read a range with its sheet on both corners | dropped, upstream | `Data!A1:Data!B2` parses unpatched. Corners on two different sheets are now a parse error instead of `#VALUE!`. |
| 0017 dotted numbers are dates only with a full year | 0005, rebased | `1.2.3` still read as a date unpatched. |
| 0018 write dates and formatted numbers to CSV as they read | dropped, upstream | The patch's test passes unpatched. The shown text is now always written, so a number with a unit in its format is written with the unit. |
| 0019 a refused name says which rule it broke | 0007, rebased | The refusal still gave no reason unpatched. |
| 0020 comments, notes and links travel in a sort | dropped, upstream | The patch's test passes unpatched. |
| 0021 rules and charts follow cut and paste | dropped, upstream | The patch's test passes unpatched. |
| 0022 `cell.get` gives text its apostrophe | 0008, reduced | The editor's starting text has the apostrophe upstream; `cell.get`'s `input` did not. |
| 0023 refuse pasted text past the sheet's edge | 0009, rebased | The paste was still cut off unpatched. |
| 0024 keep the array of a block read again | 0011, rebased | Still needed: a block several formulas read as an array was copied for each of them. |

## Found, not patched

Seen at v0.20.0:

- **A drawing or comments part that many sheets name is parsed and kept once for each sheet**
  (0018 bounds tables only). Each sheet has one drawing and one comments part, so the cost
  grows with the number of sheets, as it did at the earlier pin.
- **A surface chart reads as clustered columns** (craft-drawingml has no surface plot, and the
  reader falls back). The chart part itself is kept byte for byte on save while the chart is
  not edited, so the file is not harmed, but the sheet shows columns without a word.
- **Cell text is cut to 32,767 characters without a word** on a CSV import, a paste, typing and
  `CONCAT`; the xlsx reader does not cut. Senko refuses longer text typed through `cell.set`
  and cut text made by Replace, and its open policy bounds what a file holds.
- **`sheet.activate` changes no revision and marks nothing dirty**: the active sheet is view
  state set in place. A host that redraws on a revision change has to redraw after it itself.
- **A command sent without the parameters it needs opens a dialog and answers `null`.**
  `home.conditionalFormat` without `rule` still pushes a `UiRequest::Dialog` and returns
  success. In a batch nobody answers the dialog, so Senko fails such a command (`needs more
  parameters`) and refuses unknown validation types, operators and border presets before the
  command runs (`senko-sheets-engine` `params::check`).
- **`formulas.defineName` with a name that exists replaces it** without a word.
- **`review.newComment` on a cell that has a comment replaces it**, replies included.
- **`LEN`, `LEFT`, `MID` and the other text functions count Unicode scalar values**; Excel
  counts UTF-16 code units, so `LEN("😀")` is 1 here and 2 in Excel.
- **A whole-sheet range that includes its own cell is not always a circular reference**:
  `=COUNTA(A:XFD)` in `B1` evaluates. A formula over the whole sheet now runs out of its work
  budget instead (`#CALC!`).
- **Sheet names with letters outside ASCII are printed without quotes** (`Résumé!B2`,
  `日本!B2`); names that read as R1C1 references are now quoted. Whether Excel's reader needs
  the quotes is for the Excel for the web kit (`src/shared/sheets/excel-check`) to confirm.

Carried from the earlier pin and not checked again at v0.20.0:

- **Many commands run on the active sheet whatever `sheet` or the range's sheet says**
  (`data.sort`, `data.filter`, the hide, unhide and size commands). `view.freezeTopRow` now
  takes its `sheet`. Senko makes the named sheet active while a command of the agent's list
  runs and puts the active sheet back after it (`senko-sheets-engine` `params::other_sheet`).
- **Formulas whose ranges grow with their row are quadratic** (`=SUM(A$1:A1)` filled down), and
  an exact-match lookup searches its key column from the top for every call (0011 removed the
  copy, not the search).
- **A rule's own range does not move with cells that are cut and pasted**, as it does in Excel.
- **`formulas.evaluateFormula` needs memory that grows with the square of the formula's
  length.** Senko blocks the command.
- **Sheet names Excel refuses are accepted**: the 31-character limit counts Unicode scalar
  values, not UTF-16 code units, and names are compared without regard to case in ASCII only.
  Senko checks every new or renamed sheet itself (`senko-sheets-engine` `names`).
- **`home.deleteSheet` refuses to delete a hidden sheet while one sheet is visible.**

Fixed upstream since the earlier pin: `home.accounting` takes its `symbol`; a copy of a sheet
with a 31-character name gets a shortened name with ` (2)`; `=SUM(` is refused.
