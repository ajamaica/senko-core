# GridCraft reader fixes, proposed upstream

Senko builds GridCraft at `fb3737aa0308114dc14afd1dc4960a939bc34eed` with the eleven patches in
this folder. The first seven make the xlsx or CSV reader do less redundant work; the eighth
limits formula length and evaluates operator chains in a loop (0008), which changes which
formulas parse (over 8,192 characters as shown) and which evaluate (chains over about 400
elements); the ninth makes the xlsx reader take the `_xlpm.` prefix off LET and LAMBDA
parameters in cell formulas, as it already does everywhere else, so a formula reads back as it
was saved (0009); the tenth keeps the workbook's Normal style as the default style and measures
column widths in its font's digits (0010), which changes how a workbook whose Normal font isn't
Calibri 11 reads; the eleventh publishes the `.xls` reader's `Workbook` stream so a caller can
bound the reader's work before it reads (0011), and changes nothing the reader does. Otherwise the model, its JSON form, the values, the warnings and the saved
bytes stay the same, with one difference at a limit: a part read once counts once against
GridCraft's 1 GB package total, so a file that repeated reads pushed over that total now opens
(0001). Each section below is written to become
an upstream issue or pull request. Nothing has been opened upstream yet.

All eleven apply in order to the commit above, and each prefix of the series builds. With them,
GridCraft's tests for the ten library crates give 566 passed, 0 failed, 1 ignored: the 546 at
the commit plus twenty tests these patches add. No upstream test's expectation changed. `cargo check --workspace --all-targets` (the
UI, the MCP server and the apps included) and `cargo fmt --check` are clean, and clippy reports
nothing new.

| Patch | Files | Lines |
|---|---|---|
| 0001 read parts once | xlsx: new `parts.rs`, `read.rs`, `sheet_read.rs`, `drawing.rs`, `package.rs` (test counters), `lib.rs`, `Cargo.toml` | +403 −30 |
| 0002 share pivot caches | xlsx: `pivot.rs`, `package.rs` (a test counter) | +20 −5 |
| 0003 share conditional-format ranges and dxfs | model: `features.rs`; xlsx: `read.rs`, `sheet_read.rs`, a test; engine: `cmd/insert.rs`, a test | +33 −27 |
| 0004 share hyperlink records | model: `sheet.rs`, a test; xlsx: `sheet_read.rs`, a test; engine: `cmd/insert.rs` | +9 −7 |
| 0005 share comment author names | model: `features.rs`; xlsx: `read.rs`, `sheet_read.rs`, `sheet_write.rs`, a test; engine: `cmd/insert.rs`, a test; ui-egui: `panes.rs` | +15 −13 |
| 0006 index array-formula ranges | xlsx: `sheet_read.rs` (with three unit tests) | +149 −2 |
| 0007 CSV fields without empty strings | xlsx: `csv.rs` (with a unit test) | +51 −15 |
| 0008 formula length limit and iterative chains | formula: `parser.rs`, `ast.rs`, `adjust.rs`, `lib.rs`, tests; calc: `eval.rs`; model: `workbook.rs`; xlsx: `fmla.rs`, `chart.rs`, `chartex.rs`, `xls/formula.rs`; engine: `cmd/edit.rs`, `cmd/formulas.rs`, `cmd/insert.rs`, `cmd/sheet.rs`, `tables.rs`, tests; ui-egui: `chartview.rs` | +529 −123 |
| 0009 read LET parameters without their file prefix | xlsx: `fmla.rs`, `sheet_read.rs`, a fixture test, a round-trip test | +74 −15 |
| 0010 keep the Normal style, and measure column widths in its digits | model: `style.rs` (a unit test); xlsx: `read.rs`, `sheet_read.rs`, `sheet_write.rs`, `tables.rs` (a unit test), a fixture test | +164 −19 |
| 0011 publish the .xls Workbook stream | xlsx: `xls/mod.rs`, `lib.rs`, a test | +24 −3 |

## 0001 Read each part once, however many references reach it

**Problem.** The xlsx reader parses a part once per reference. Each `<drawing r:id>` and
`<tablePart r:id>` in a sheet, and each comments or threaded-comments relationship, reads,
decompresses and parses its target again, also when several sheets (or several elements of one
sheet) point at the same part (`sheet_read.rs:164-198`). Each `<sheet>` element whose
relationship names an already-read worksheet part reads the whole part again (`read.rs:198-230`).
A small file whose sheets all point at one large part costs one full parse per reference, in time
and in peak memory, and each read counts again against the 1 GB package total.

**Fix.** Before any sheet is read, the reader counts the uses of each drawing, table, comments
and threaded-comments part (`parts.rs`): one per worksheet relationship of those kinds, read once
per distinct worksheet part and handed to the sheet's read. When a sheet's XML is parsed, its
`<drawing>` and `<tablePart>` elements replace what its relationships announced for those two
kinds (an element can repeat a relationship, and a relationship can have no element), and when
the sheet ends, uses it announced and didn't make (a failed read) are dropped from the count.

At each use, a part with no other use still to come is parsed and dropped as before (a comments
list is moved into the sheet, not copied). A part with more uses keeps its parse after the use:
the `Table`, the drawing's XML and relationships (anchors depend on the sheet, so they are
computed per sheet), and the list of notes or threads. The kept parse is dropped after the
part's last use. A chart part is parsed once per drawing part that names it (the drawing's kept
parse carries its charts). `read_comments` and `read_threaded` return their notes instead of
inserting them, so the result can be kept for the next sheet; the caller inserts them in the
same order.

A worksheet part named by a second `<sheet>` element is not read again: the sheet is a copy of
the first one (its cells are shared copy-on-write), renamed, with its object ids renumbered as a
second read would number them and the first read's warnings repeated with their opening
`sheet "<name>"` renamed (no other word is touched). PivotTables and the kept (pass-through)
content are still read for each `<sheet>` element, as before.

What still happens once per use: the model holds one set of objects per use (that is what the
file describes), a drawing's image bytes are read per use (the model owns them), the VML read for
note visibility is per sheet, and a chart part shared by two different drawing parts is parsed
once for each of them.

**Test.** An optional `read-stats` feature counts part reads, kept parses, and parses still kept
when the sheets are all read, per thread (`read_stats::take`, `take_kept`, `take_left_over`).
With it, a workbook whose two sheets use one drawing (a chart and a text box), one table and one
comments part reads each of those parts once, keeps the drawing, table and comments parse once
(between the two sheets) and nothing at the end, and both sheets hold the same table, chart,
shape and note with ids 1-3 and 4-6. Workbooks whose parts are each used once (including one
with a comments and a threaded-comments part) keep nothing. A workbook with two `<sheet>`
elements on one worksheet part reads that part once, gives the second sheet ids after the first
one's, and gives the warnings a second read gives (a row past the grid, an unknown rule type)
with the second sheet's name, also when the first sheet is named like the unknown rule type. The
model JSON, the saved bytes and the warnings of each file match the unpatched reader.

## 0002 Share each parsed pivot cache between its PivotTables

**Problem.** `CachesIn` parses each pivot cache once, but every PivotTable that uses it, through
its own relationship or the workbook's `cacheId`, takes a deep copy of the parsed cache (every
field and every shared-item label) (`pivot.rs:1165-1170`). Each axis or page field then copies
its field's labels again (`pivot.rs:1273, 1299`). Many tables on one large cache multiply its
memory.

**Fix.** `CachesIn` keeps `Option<Arc<CacheIn>>`; tables borrow the cache, and fields borrow
their labels as `&[String]`.

**Test.** A workbook with two PivotTables on one cache, the first through its own relationship
and the second only through `cacheId`, reads the cache part once and builds both tables from one
parsed cache (with `read-stats`, the reader records the cache's address per table: one address
for both). Both tables have the same source, rows and (for the second one's hidden item) filter
as before, and the model JSON and the saved bytes match the unpatched reader.

## 0003 Share conditional-format ranges and dxf styles

**Problem.** Each `<cfRule>` copies its parent `<conditionalFormatting>`'s ranges (up to 10,000)
and its dxf style (`sheet_read.rs:556-622`). A small file with many rules over a long `sqref`
grows by ranges × rules: a 25 KB file with 5,000 rules reached 829 MB.

**Fix.** `CondFormat::ranges` is `Arc<[RangeRef]>` and the styles in `CfRule` are `Arc<Style>`.
The reader parses the `sqref` once per `<conditionalFormatting>` and every rule shares it, and it
wraps each dxf once (`Ctx::dxfs: Vec<Arc<Style>>`) so every rule naming it shares it. The JSON
form is unchanged (serde's `rc` feature, already on in the workspace). The few places that change
a rule's ranges build a new list, as most already did (`clear_cf` used `retain`).

**Test.** A sheet with three rules over `A1:A6 C1:C6` and a fourth over `B1:B6` (two with the
same dxf) reads the rules with their ranges and styles, the three rules share one range list and
the two rules share one style, and the rules come back equal after a save and a reopen. The model
JSON and the saved bytes match the unpatched reader.

## 0004 Share one hyperlink record between the cells of its range

**Problem.** A `<hyperlink>` over a range stores a copy of its target and tooltip in every cell of
the range, up to 10,000 cells per sheet (`sheet_read.rs:700`), and the strings are unbounded, so
one link with long strings over a large range grows by length × cells.

**Fix.** `Sheet::hyperlinks` maps each cell to an `Arc<Hyperlink>`, and the reader builds one
record per `<hyperlink>` element.

**Test.** An external link over `B1:B3` with a tooltip and an internal link on `B6` read as
before, the three cells share one record, and the links come back equal after a save and a
reopen. The model JSON and the saved bytes match the unpatched reader.

## 0005 Share comment author and person names

**Problem.** Each legacy comment copies its author's name from the part's `<authors>` list, and
each threaded comment and reply copies the person's display name (`sheet_read.rs:815, 856`). A
long name used by many comments grows by length × comments.

**Fix.** `Comment::author` and the reply authors are `Arc<str>`. The reader makes one copy of
each name in `<authors>` and of each person's display name (`Ctx::persons`), and every comment
and reply by that author shares it.

**Test.** In one sheet, two notes by one author share one `Arc` for the name (and a note by
another author doesn't), and two threads and a reply by one person share one. This needs only
this patch, not 0001. The model JSON and the saved bytes match the unpatched reader.

## 0006 Index array-formula ranges by row and column

**Problem.** When a cell has no formula, the worksheet reader drops its cached value if it lies
inside a legacy array or dynamic-array range (other than the range's top-left cell). It checks
every range read so far, for every such cell (`sheet_read.rs:420`), so a sheet with many array
formulas costs cells × ranges: 100,000 array formulas and 640,000 cells took 17.7 s.

**Fix.** `RangeIndex` keeps the cells to check, indexed by row and column. A range minus its
top-left cell is two rectangles: the rest of its first row, and its other rows. A rectangle's
rows are split over the nodes of a segment tree over the sheet's rows (at most two per level, 21
levels for 2^20 rows), and each node keeps the union of the column spans filed in it, merged
where they overlap or touch. All spans live in one `BTreeMap<u64, u16>` keyed by node and first
column, with the last column as the value: 10 bytes per span, not a copy of each range. A cell
makes one ordered lookup per level on its row's path, so a check costs about O(log rows ×
log spans) whatever the number or height of the ranges. The answer is the same as before (inside
a range and not its top-left cell), and cells may come in any row order, as before.

**Test.** Unit tests check the index against a scan of every range for 1,000 ranges (small,
tall, wide, and from a row to the last row) and 50,000 cells, including ranges' top-left cells;
bound the lookups (a debug counter, at most 21 per check) for 20,000 ranges stacked in column A,
each from its own row to the last row, with the cells of column B beside them; and check how
spans merge. A sheet with two array formulas (stale cached values in their other cells) next to
plain cells and formulas that read them drops the same cached values and evaluates to the same
results as before; the model JSON and the saved bytes match the unpatched reader.

**Still open: memory in the worst case.** A range adds at most about 40 spans (one for its first
row, up to two per level for its other rows). Overlapping ranges merge, so stacked or
side-by-side ranges stay small, but ranges that share no node and no columns don't. At the most
array formulas Senko's formula budget lets through (about 116,000), that is up to about 4.6
million spans, roughly 60 to 80 MB with the map's node overhead, against about 2 MB for the
unpatched list of ranges. Bounding it needs either a cap on array ranges or a structure that
files each range once (an interval tree with a column-sorted secondary index), which costs more
code than this patch.

## 0007 Collect CSV fields without a String for empty fields

**Problem.** The CSV splitter builds every field of a record as a `String` in a `Vec<String>`,
empty or not, and the importer then skips the empty ones and the ones past column 16,384
(`csv.rs:88-131, 151-157`). A line of delimiters costs a 24-byte slot per delimiter.

**Fix.** The splitter hands over each record as its non-empty fields inside the grid with their
column (`Vec<(u32, String)>`). An empty field, or one past the last column, only advances the
column. A record still ends the same way (a line break, or the end of the text after a field, a
delimiter or an opening quote).

**Test.** A unit test pins the records for empty, quoted-empty and trailing fields, a blank
line, a last line without a line break, and a line wider than the grid. A CSV with those shapes
opens with the same cells, and a line of 16,386 fields keeps the first 16,384 columns; the model
JSON and the saved bytes match the unpatched reader.

## 0008 Hold formulas to 8,192 characters, evaluate chains in a loop, and free trees without recursion

**Problem.** Left-associative operator chains (`1+1+…`, `,` unions inside parentheses) and
postfix `%` are built in a loop (`parser.rs:155-185`), so a formula's tree is as deep as its
longest chain, and nothing limits a formula's length (Excel's limit is 8,192 characters).
Printing, evaluating, adjusting, cloning and freeing a tree all recurse. A 100,000-term
`=1+1+…` (200 KB) aborts the process with a stack overflow even on a 16 MiB thread, and
`catch_unwind` can't catch that. Such a formula arrives through a typed cell, a CSV or JSON
import (`range.setValues` turns text starting with `=` into formulas), a file, or Replace
(`edit.replace` re-parses each cell's text after replacing, so each Replace can double a
formula). Separately, the evaluator counts every level of a chain against its depth guard of
400 (`eval.rs:20,185`), so `=A1+A2+…` with more than about 400 terms gives `#CALC!`, where Excel
gives the sum.

**Fix.**
- `parse` refuses a formula longer than 8,192 characters, without its `=` (`MAX_FORMULA_CHARS`,
  exported), counted as the formula shows (`display_chars`, exported): the `_xlfn.`, `_xlws.`,
  `_xludf.` and `_xlpm.` prefixes files add don't count, and `_xlfn.ANCHORARRAY(x)` and
  `_xlfn.SINGLE(x)` count as `x#` and `@x`. GridCraft's writer adds those, so without this a
  formula typed at the limit with newer functions (`XLOOKUP`) would be saved longer than the
  limit and read back as `#NAME?`. Text over eight times the limit is refused before
  tokenizing. A refusal is an ordinary parse error: a formula from a file keeps its
  text and evaluates to `#NAME?`, typed input reports "There's a problem with this formula",
  Replace keeps the replaced text as text, and a CSV import fails. Only real nesting
  (parentheses, calls, prefix operators) counts against the parser's depth limit of 256, as
  before; a chain doesn't.
- The evaluator walks a left-leaning chain of binary operators, and a chain of unary operators,
  in a loop: it evaluates the innermost operand, then applies each operator in turn with its
  right operand, in the order the recursion used (`binary_with` and `unary_with` take the
  evaluated left operand). A chain counts as one level against the guard of 400 and uses no
  stack per element.
- `Expr` has a `Drop` that frees its tree iteratively. Leaves are freed in place; only children
  with children of their own go through a list, so a shallow tree allocates nothing. Because a
  type with a `Drop` can't be taken apart by value, the places that did (`Expr::map` and the
  closures given to it, `prefix_params`, a few `let Expr::Ref(r) = parse(…)`) rewrite the
  expression in place or borrow it, with the same results.

**Still recursive.** Printing, the reference adjusters, `Expr::map`, cloning and comparing, and
the xlsx writer and reader recurse over a chain. At 8,192 characters the deepest chain (`1%%%…`,
8,191 levels) needs a thread with a large stack; GridCraft's tests run it on 16 MiB in a debug
build.

**Not covered.** A formula that grows past the limit after it was entered (a column inserted
before its references, a sheet it names renamed) is stored and saved longer than the limit;
GridCraft reads it back as `#NAME?`. Excel refuses such an edit. Senko refuses it too, by
checking the cells each command changed (GridCraft's own `CellStore::diff`, which skips the
bands an edited copy still shares) and undoing the command.

**Test.** Formula unit tests: 8,192 characters (counted as characters) parse and 8,193 don't;
the limit counts the shown form (an 8,189-character formula of `XLOOKUP` calls parses with and
without `_xlfn.`; `SORT`, `LET` parameters, `A1#` and `@` are counted as shown; `_xlfn.` inside
a string counts);
chains of every kind parse and print back unchanged (`A1+…` with 300 terms, 4,096 `1+` terms,
8,191 `%`, a 2,001-element union), while 300 nested parentheses or calls are still refused; a
100,000-term formula is refused on a 512 KiB thread; the longest `%` chain and 200,000-level
trees of every node kind are freed on a 512 KiB thread. Engine tests: a 100,000-term formula
through `cell.set`, `data.fromTextCsv` and a Replace that grows 200 terms into 100,000, on a
512 KiB thread, is refused each time and no cell holds a formula; the longest chain of each kind
(`A1+`, `+`, `-`, `*`, `^`, `&`, `=`, `%` and a union inside `SUM`) is set, evaluated to the
right value, recalculated, filled down, shifted by a row insert, saved and read back with the
same formula and value on a 16 MiB thread, then freed on a 512 KiB thread; a 300-term sum saved
and read back evaluates; the 8,189-character `XLOOKUP` formula saves with its prefixes and reads
back parsed. Without the patch the 100,000-term test aborts, and the `A1+` chain
evaluates to `#CALC!`. Senko's reader pins (model, values, warnings and saved bytes of every test
file) are unchanged.

## 0009 Read LET and LAMBDA parameters without their file prefix

**Problem.** The writer adds Excel's `_xlpm.` prefix to every LET and LAMBDA parameter
(`fmla.rs`, `prefix_params`), and the reader takes it off again in names, conditional formats,
validations, tables and charts (`fmla::from_file`). Cell formulas, though, are read with
`Formula::new` (`sheet_read.rs:571, 583, 591, 609`), which keeps it, and the next save prefixes
the prefixed name again. `=LET(x,1,x+1)` reads back as `LET(_xlpm.x,1,_xlpm.x+1)`, then
`LET(_xlpm._xlpm.x,…)`, and so on. The value doesn't change, but the formula bar shows the
prefixed names, and each save and read adds six characters per parameter use, so a formula
near Excel's limit soon passes it (0008) and reads back as `#NAME?`.

**Fix.** Cell formulas (plain, shared masters and their followers, and array formulas) are read
through `fmla::formula_from_file`, which parses the text once and, only when the text holds
`_xlpm.`, strips the prefix the way `from_file` does. Formulas without it read exactly as
before, with no extra work.

**Test.** Three write-and-read cycles of five LET and LAMBDA formulas (two parameters, a
LET-bound LAMBDA called by name, a name outside the LET's scope) give back the same text each
time, and the saved sheet never holds `_xlpm._xlpm.`. A hand-written sheet with a plain, a
shared (master and follower) and an array formula reads without prefixes. Without the patch
both tests fail with `LET(_xlpm.x,1,_xlpm.x+1)`.

## 0010 Keep the Normal style, and measure column widths in its digits

**Problem.** The reader maps the first cell format (`cellXfs[0]`, the Normal style) to
GridCraft's own default style, Calibri 11 (`read.rs:129`), and skips the `Normal` named style
(`styles.rs:338-340`), so the workbook's Normal font is lost. In a workbook whose Normal font
is Arial 10 (older Excel files, Google Sheets exports) or Aptos Narrow 11 (Excel 365), every
unformatted cell comes out in Calibri 11 while a formatted one (a bold header, `fontId` 1) keeps
the file's face: one sheet shows two typefaces and two sizes. A save writes Calibri 11 as the
Normal font. Column widths are stored in characters of the Normal font, but are always converted
with Calibri 11's 7 px digit (`tables.rs:274-293`, `sheet_read.rs:173-181`).

**Fix.** `StyleTable::set_default` replaces style 0 and keeps every other id; the reader gives
it `cellXfs[0]`. `tables::max_digit_px` measures the Normal font's maximum digit width: the
face's digit advance (from its `hmtx` table, for ten common faces; Calibri's for others) at the
font's pixel size, rounded. Calibri 11, Aptos Narrow 11 and Arial 10 give 7, Excel's value, so
widths in those workbooks read as before. The reader converts `width`, `defaultColWidth`,
`baseColWidth` and a sheet's unstated default with it (`col_width_to_px_at`,
`base_col_width_px`, with the padding `2 × ceil(d / 4) + 1` that is 5 px at 7), and the writer
converts back with the same digit (`px_to_col_width_at`) and leaves out a default width equal to
the base one. At a 7 px digit every function gives what it gave before. Other faces and sizes
are an estimate of what Excel measures with the installed font (Arial 12: 9 px).

**Test.** The Normal font of an Arial 10 workbook is the default style, a bold cell is Arial 10
bold, widths are as before, and all three survive a save. An Arial 12 workbook's default width
is 80 px and a 20.71-character column 186 px, and both save and read back the same. Widths
round-trip at digit widths 6, 7, 8, 9 and 12; `set_default` keeps the other styles' ids and
interns the new default as id 0. Senko's reader pins are unchanged (their Normal style is
GridCraft's default); Senko's two Arial 10 and Aptos Narrow 11 test files are tested against
the patched reader only (`reader_patches.rs`).

## 0011 Publish the `.xls` Workbook stream for a pre-scan

**Problem.** The `.xls` reader decodes a shared formula again for every cell that uses it
(`xls/mod.rs`, `worksheet`: each `Pending` follower runs `decode` on its master's tokens), and
every copy keeps its own text and expression tree. A follower is a 31-byte `FORMULA` record with
a `PtgExp`, so a few kilobytes of followers of one 8,000-character master build gigabytes: 81 KB
built about 1.6 GB when Senko measured it. The reader's `Budget` counts cells, records and text,
not formula copies, and no caller can count them first: the compound-file reader (`cfb.rs`) and
the record framing are private, and a caller that reads the stream with another compound-file
library may not see the bytes this reader parses (a hostile directory can hold two `Workbook`
entries).

**Fix.** `xls_workbook_stream(bytes)` returns the `Workbook` stream exactly as `read_xls` reads
it: the same `Compound::open` and `root_stream("Workbook")`, which `read_xls_with` now calls. A
caller walks its records and bounds the decoding and the kept formulas before calling
`read_xls`. Nothing the reader does changes. Upstream could go further and charge each follower
its master's size in `Budget`, which would bound the cost inside the reader too.

**Test.** The stream comes back for a mini-stream and a regular-sector workbook, `None` for a
BIFF5 `Book` stream, an error for a file that isn't a compound file, and the workbook still
reads. Senko's pre-scan (`policy/xls.rs`) refuses the 1.6 GB shape (84 KB, 2,500 followers) and a
decoding flood before GridCraft reads them.

## Found, not patched

- **`formulas.evaluateFormula` needs memory that grows with the square of the formula's length**
  (`engine/src/cmd/formulas.rs:510-516`): it clones every `Binary`, `Call` and `Ref` subtree
  before taking the first 200 steps, so a chain's copies add up quadratically. One query on an
  8,192-character `=1&1&…` peaked at 1.63 GB. The fix is to collect the references and clone
  only the steps it returns. Senko blocks the command until then (R5).
- **Sheet names Excel refuses are accepted** (`model/src/workbook.rs:125-150`,
  `Workbook::check_sheet_name` and `sheet_index`). Senko checks every new or renamed sheet itself
  (`senko-sheets-engine` `names`, spec ruling 23), so these are only proposed upstream:
  - The 31-character limit counts Unicode scalar values; Excel counts UTF-16 code units, so a
    name with characters outside the Basic Multilingual Plane (emoji) can be too long for Excel.
  - Names are compared with `eq_ignore_ascii_case`, so `ÄBC` and `äbc` (or `ΣΟΦΙΑ` and `σοφια`)
    can name two sheets; Excel compares them without regard to case in every script.
  - A copy's name (`sheet.move` with `copy`, `engine/src/cmd/sheet.rs:800-802`) is made unique
    as `"{name} ({k})"` and only then cut to 31 characters, so a copy of a sheet with a
    31-character name gets that same name. Excel shortens the base name first (`…xxxx (2)`).
    Senko refuses such a copy as a name clash.
- **Some sheet names are printed without the quotes they need** (`formula/src/printer.rs:10-20`,
  `needs_quotes`). Names that read as R1C1 references are left bare: `R1C1!B2`, `R!B2`, `C!B2`,
  `RC!B2` (Excel quotes these, because in R1C1 notation they are references; `R1`, an A1
  reference, is quoted). Names with letters outside ASCII are left bare too: `Résumé!B2`,
  `Ünï!B2`, `日本!B2`. Spec ruling 23 lists `Résumé` as a gap; whether Excel's reader needs the
  quotes there is for the Excel for the web kit (`src/shared/sheets/excel-check`) to confirm.
  Seen in a session and after a save and reopen. The fix is to quote any name that
  `CellRef::parse` or an R1C1 parse accepts, and (if Excel confirms) any name with a character
  outside ASCII letters, digits, `_` and `.`.
- **`home.accounting` ignores its `symbol` parameter** (`engine/src/cmd/format.rs:136-138`): the
  catalog offers `{range?, symbol?: "$"}`, but the command always sets the dollar accounting
  code. Senko's editors send the code with their currency symbol through `home.numberFormat`
  (`src/shared/sheets/editing-commands.md`).
- **`home.deleteSheet` refuses to delete a hidden sheet while one sheet is visible**
  (`engine/src/cmd/sheet.rs:691-693`): the check counts visible sheets before the deletion, not
  after it, so it refuses whenever only one sheet is visible, whichever sheet is deleted. The
  check should count the visible sheets other than the one being deleted.
