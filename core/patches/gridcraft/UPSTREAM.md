# GridCraft reader fixes, proposed upstream

Senko builds GridCraft at `fb3737aa0308114dc14afd1dc4960a939bc34eed` with the twenty-four patches
in this folder. The first seven make the xlsx or CSV reader do less redundant work; the eighth
limits formula length and evaluates operator chains in a loop (0008), which changes which
formulas parse (over 8,192 characters as shown) and which evaluate (chains over about 400
elements); the ninth makes the xlsx reader take the `_xlpm.` prefix off LET and LAMBDA
parameters in cell formulas, as it already does everywhere else, so a formula reads back as it
was saved (0009); the tenth keeps the workbook's Normal style as the default style and measures
column widths in its font's digits (0010), which changes how a workbook whose Normal font isn't
Calibri 11 reads; the eleventh publishes the `.xls` reader's `Workbook` stream so a caller can
bound the reader's work before it reads (0011), and changes nothing the reader does. The last
seven fix what editing a workbook showed (0012 to 0018): a typed validation list that a saved
file no longer held as a list, rule formulas left behind by structural edits, a slow search on
every large edit, formula errors about text the user never typed, a range reference Excel reads
and GridCraft refused, version numbers read as dates, and CSV files that lost their dates. Six more
came from the same work (0019 to 0024): name refusals that did not say why, comments and links
left behind by a sort, rules and charts left behind by a cut and paste, text that lost its
apostrophe when read, a paste that dropped what ran past the sheet's edge, and a table copied
out of its sheet once for every lookup into it.
Apart from those thirteen, the model, its JSON form, the values, the warnings and the saved
bytes stay the same, with one difference at a limit: a part read once counts once against
GridCraft's 1 GB package total, so a file that repeated reads pushed over that total now opens
(0001). Each section below is written to become
an upstream issue or pull request. Nothing has been opened upstream yet.

All twenty-four apply in order to the commit above, and each prefix of the series builds. With
them, GridCraft's tests for the ten library crates give 579 passed, 0 failed, 1 ignored: the 546
at the commit plus thirty-three tests these patches add. No upstream test's expectation changed.
With the first eleven, `cargo check --workspace --all-targets` (the UI, the MCP server and the
apps included) and `cargo fmt --check` are clean, and clippy reports nothing new. The last thirteen
were checked on the library crates only (tests, `cargo fmt --check`, and clippy on the five
crates they touch); they change no signature the UI or the MCP server uses. (0022 changes what
the UI's cell editor starts from for text that needs an apostrophe, and 0024 adds two methods
with default bodies to the calc crate's `Host` trait and a field to `Calc`.)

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
| 0012 store a typed validation list in quotes | engine: `cmd/data.rs`, a test | +40 −5 |
| 0013 rule formulas follow structural edits | engine: `cmd/sheet.rs`, a test | +159 −0 |
| 0014 large edits skip the blocked-spill search | calc: `recalc.rs`; engine: a test | +37 −3 |
| 0015 report the problem in the formula as typed | formula: `parser.rs`; engine: `cmd/edit.rs`, a test | +44 −2 |
| 0016 read a range with its sheet on both corners | formula: `lexer.rs`, `parser.rs`, a test; engine: a test | +52 −1 |
| 0017 dotted numbers are dates only with a full year | core: `parse.rs` (with its test) | +14 −1 |
| 0018 write dates and formatted numbers to CSV as they read | engine: `display.rs`, `io.rs`, a test; xlsx: `csv.rs`, `lib.rs` | +81 −8 |
| 0019 a refused name says which rule it broke | engine: `cmd/formulas.rs`, `cmd/insert.rs`, a test | +59 −14 |
| 0020 comments, notes and links travel in a sort | engine: `cmd/data.rs`, a test | +49 −0 |
| 0021 rules and charts follow a cut and paste | engine: `cmd/edit.rs`, `cmd/sheet.rs`, a test | +49 −3 |
| 0022 `cell.get` gives text its apostrophe | engine: `display.rs`, `cmd/edit.rs`, `cmd/inspect.rs`, a test | +66 −8 |
| 0023 refuse pasted text past the sheet's edge | engine: `cmd/edit.rs`, a test | +26 −0 |
| 0024 keep the array of a block read again | calc: `eval.rs`, `recalc.rs`; engine: a test | +118 −2 |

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

## 0012 Store a typed validation list in quotes

**Problem.** `data.validation` with `type: "list"` and the entries typed as `formula1`
(`Tea,Coffee,Cocoa`) stored them as typed (`engine/src/cmd/data.rs`, `validation`). In memory
that works: `list_items` takes text that is not a reference as the entries. The xlsx writer
writes a literal list only when the text starts with a quote (`xlsx/src/sheet_write.rs`,
`validation_formula`), so the file held `<formula1>Tea,Coffee,Cocoa</formula1>`, which is a
formula. The reader gave it back as `=Tea,Coffee,Cocoa`; the drop-down was empty and every entry
was refused, in GridCraft and in Excel.

**Fix.** The command stores a list typed as its entries in quotes (`"Tea,Coffee,Cocoa"`), the
form the model documents. A source that starts with `=` or reads as a range or a name is stored
as before. The test for "entries, not a reference" moved from `list_items` into `literal_list`,
which both use.

**Test.** A typed list, a range and a sheet-qualified range are stored, saved and reopened; the
list still offers its three entries and refuses a fourth.

## 0013 Rule formulas follow structural edits and sheet renames

**Problem.** Inserting or deleting rows, columns or cells moves the ranges of conditional formats
and data validations (`engine/src/cmd/sheet.rs`, `shift_sheet_features`), but `rewrite`, which
adjusts cell formulas, names, chart series and sparklines, never touched the formulas inside
those rules, and neither did `sheet.rename`. After a column was inserted before the data, a rule
on `C2:C5` with `$C2>$F$1` sat on `D2:D5` and still read column C and `$F$1`: it highlighted by
the wrong cells, without an error. A validation bound or list source pointed at the old place,
and a rule reading another sheet kept that sheet's old name after a rename. The saved file
carried the same formulas into Excel.

**Fix.** `rewrite` and `sheet.rename` also adjust, on every sheet, the formulas of `cellIs` and
`expression` rules, the formula thresholds of colour scales, data bars and icon sets, and both
formulas of a validation. The formulas are written as seen from the first cell of their range,
which the edit moves like any cell, so they adjust as a cell formula there does. A literal
validation list, text that does not parse, and a formula the edit leaves alone keep their text.
Not covered: a cut and paste of the cells a rule reads (`engine/src/cmd/edit.rs` calls
`rewrite_all_formulas` directly).

**Test.** Rules and validations of each kind are checked after a column insert, a row insert, a
rename, a delete (`#REF!`) and four undos, and the moved rules still highlight and validate by
the moved cells.

## 0014 A large edit looks for blocked spills only where there are some

**Problem.** For every changed cell, `cells_changed` (`calc/src/recalc.rs`) reads the cells up to
64 rows above and 64 columns to the left of it, looking for anchors showing `#SPILL!` that the
change may free or block: up to 4,225 reads for each cell, whether or not the sheet has a blocked
anchor. Pasting 2,000 rows of 100 values took 3.4 s at `opt-level = 1`, all but 50 ms of it in
that search, and 41 s in an unoptimised build.

**Fix.** An edit of more than 256 cells first finds, in one pass over the formulas, the sheets
that have an anchor showing `#SPILL!`, and searches only on those. Smaller edits, and sheets
with a blocked anchor, work as before. The same paste takes 0.1 s.

**Test.** An anchor blocked by a cell is freed, left alone and blocked again by edits of 9 cells
(the search per cell) and of 400 (the search per sheet).

## 0015 Say what is wrong with the formula as typed

**Problem.** Entry adds up to eight closing parentheses to a formula that does not parse, as
Excel closes them for you (`engine/src/cmd/edit.rs`, `input_to_cell`), and reported the error of
the last attempt: `=1+` and `=` were answered with "unexpected `)`", a character the user never
typed. And the parser printed every token but `)`, `,` and the end in its debug form
(`formula/src/parser.rs`, `describe`): `found Sheet("C2", Some("Data"))`, `unexpected Op("*")`.

**Fix.** The error reported is the one for the text as typed. `describe` names every token by
its text: `` unexpected `*` ``, `` found the sheet name `Other!` ``.

**Test.** Unfinished and broken formulas give the expected messages, a stray `)` the user typed
is still named, and missing parentheses are still added.

## 0016 Read a range that names its sheet on both corners

**Problem.** Excel accepts `Data!C2:Data!C11`, and people and language models write it. The lexer
(`formula/src/lexer.rs`) read the `C2:Data!` in it as a span of sheets from `C2` to `Data`, so
the formula was refused: "expected a reference after the sheet name".

**Fix.** After a sheet prefix the lexer does not take the next `word:word!` as a sheet span, and
the parser joins the two corners into one range reference when both name the same sheet
(`Data!C2:C11`; `'My Data'!A1:'My Data'!B2` too). Corners on two sheets stay two references
under the range operator, which evaluates to `#VALUE!`. `Jan:Mar!A1` reads as before.

**Test.** The forms above parse and print, and a formula using one sums the range.

## 0017 Read dotted numbers as a date only with a four-digit year

**Problem.** `parse_date` (`core/src/parse.rs`) splits on `/`, `-` and `.` alike and reads month,
day, year. `1.2.3` became 2 January 2003 (serial 37623) when typed, pasted or read from a CSV
file, so a column of version or section numbers was silently turned into dates. Excel keeps such
text as text.

**Fix.** Three numbers between dots are a date only when the year has four digits (`3.15.2023`,
`2023.03.15`). Dates with `/` or `-` read as before, two-digit years included.

**Test.** `1.2.3`, `10.0.26`, `3.15.23` and `2.5.1` stay text; the dotted, slashed and dashed
dates give serial 45000.

## 0018 Write dates and formatted numbers to CSV as they read

**Problem.** `write_csv` (`xlsx/src/csv.rs`) writes raw values, so a CSV file with a date column,
opened and saved, came back with `45000` where `3/15/2023` had been, `0.520833333333333` for
`12:30`, `5` for `$5.00` and `0.5` for `50%`. The file no longer said what its numbers were, and
reading it again gave plain numbers. Excel writes what the cells show.

**Fix.** Saving as CSV or TSV (`engine/src/io.rs`) writes a number that has a number format as
the text the cell shows, when reading that text gives the same number back
(`display::file_text`). A date whose shown text does not read back (`dddd, mmmm d`) is written
as ISO. General numbers, and formats that round or add words (`0.00` over 2.456, `0 "kg"`), keep
the raw number, so no digits are lost: this is narrower than Excel, which always writes the
shown text. `write_csv_with` in the xlsx crate takes the field text from its caller, since that
crate has no number formats; `write_csv` writes raw values as before.

**Test.** A CSV with a date, a time, a price, a percentage, a grouped number, a long decimal and
a version number saves byte for byte as it was read, as CSV and as TSV; rounding and worded
formats keep the raw number and an unreadable date format gives ISO.

## 0019 A refused name says which rule it broke

**Problem.** `formulas.defineName` (`engine/src/cmd/formulas.rs`) and `table.rename`
(`engine/src/cmd/insert.rs`) answered every name they refused with "The name that you entered
is not valid." The caller, a person or a program, could not tell an empty name from one with a
space, one that starts with a digit, one with a character names can't hold, one that is too
long or one that reads as a cell reference (`A1`, `R1C1`, `C`).

**Fix.** `name_problem` gives the refusal for a name, naming the rule and the character:
`The name "Total Sales" is not valid: a name can't contain a space (use an underscore or a
period).` Both commands use it, so a table's name follows the rules of a defined name, as in
Excel (it was checked only for a space, a leading digit and a cell reference). Which names are
accepted as defined names is unchanged, but for length, now counted in characters, not bytes.

**Test.** Nine refused names say their rule, seven accepted ones are defined, and a table rename
says the same.

## 0020 Comments, notes and links travel with their cells in a sort

**Problem.** `do_sort` (`engine/src/cmd/data.rs`) moves the cells of the sorted lines, their
in-cell pictures, row heights and floating objects. Comments, notes and hyperlinks stayed at
their addresses, so after a sort a note described another row's cell and a link opened from
another row, in the workbook and in the saved file.

**Fix.** The comments and hyperlinks of the sorted block move with the cell they belong to. One
outside the block stays.

**Test.** A note, a comment and a link are followed through a sort by a key, an undo, and a quick
sort, with a note beside the block that stays.

## 0021 Rules and charts follow cells moved by a cut and paste

**Problem.** A cut and paste (`engine/src/cmd/edit.rs`, `paste_special` with `cut_move`) calls
`rewrite_all_formulas`, which adjusts cell formulas and names for the move. The chart series,
sparklines, conditional formats and validations that read the moved cells kept the old
addresses: a rule highlighted by empty cells, a list offered nothing, a chart went blank.

**Fix.** The paste calls `sheet::rewrite`, the rewrite an inserted or deleted row runs, which
covers all of those (and, since 0013, the formulas of rules). A rule's own range does not move
with cut cells, here or before.

**Test.** A conditional format, two validations (a range and a typed list), a rule on another
sheet and a chart are checked after the cut and paste and after the undo, and the conditional
format still highlights by the moved values.

## 0022 `cell.get` gives text that reads as something else its apostrophe

**Problem.** The model keeps no mark for text typed with an apostrophe: `'007` is stored as the
text `007`, and `cell.get` answered `"input": "007"` (`Cell::input_text`). Typed back as read,
it became the number 7; the text `=SUM(1,2)` became a formula, `3/15/2023` a date and `TRUE` a
boolean. `input` is documented as the raw entry for the formula bar, so an editor that started
from it did the same on Enter.

**Fix.** `display::input_text` puts a leading apostrophe on text that entry would read as
anything but that same text, or that starts with an apostrophe itself. `cell.get` and
`display::edit_text` use it. A cell in the Text format takes what is typed and gets none, and
text that is text anyway (`Tea`, `1.2.3`, `it's`) reads as before. `Cell::input_text` is
unchanged for its other callers (find, replace, spelling, validation).

**Test.** Six such texts read with their apostrophe and stay text when written back; plain text,
numbers, formulas and a Text-format cell read as before.

## 0023 Refuse pasted text that runs past the edge of the sheet

**Problem.** `paste_text` (`engine/src/cmd/edit.rs`) skips every cell whose address is past the
last row or column (`at.offset` is `None`) and still answers with the full count: three columns
pasted at `XFC1` wrote two and said `{"rows": 1, "cols": 3}`.

**Fix.** A text paste that does not fit from its top-left cell is refused before anything
changes, with the size, the cell and the sheet's limits in the message, as inserting rows that
would push data off the sheet is refused.

**Test.** Pastes past the last row, the last column and both are refused and change nothing;
one that ends exactly at `XFD1048576` is pasted.

## 0024 A pass keeps the array of a block that is read again

**Problem.** A function that takes a block as an array gets a copy of it
(`Evaluator::area_value`, `calc/src/eval.rs`, through `Host::range_values`). A whole column is
trimmed to the used range first, but the copy is made for every call: 5,000
`VLOOKUP(A1,A:B,2,FALSE)` over 50,000 rows copied 500 million values in one recalculation, 25 s
at `opt-level = 1`, and again whenever one cell of the table changed.

**Fix.** The workbook does not change during a pass, so `PassHost` keeps the array of a block
the second time it is asked for (`Host::keep_range_array`) and hands the same `Arc` to later
reads (`Host::kept_range_array`). It keeps nothing for a block read once (each formula of a
running total reads its own), for blocks under 256 cells, past 2,000,000 kept cells, after a
circular reference was met in the pass (a cell may hold a stand-in result), or on a sheet with
spilled cells, old or new, where an array formula still to be worked out could change what the
block holds; and it stops answering from what it kept once a formula of the pass spills on the
sheet. The same lookups take 0.7 s. Each lookup still searches its key column from the top;
that part needs an index.

**Test.** 600 lookups (`VLOOKUP`, and `INDEX` with `MATCH`) into 3,000 rows are recalculated and
`Calc::last_range_cells`, the cells copied out of sheets, is at most two copies of each block
(it was 3,600,000). Later recalculations read new values, a formula inside the table gives its
new result, a table that contains its own lookup is still `#CIRC!`, and lookups into a spilled
range read what it spills now.

## Found, not patched

- **Many commands run on the active sheet whatever `sheet` or the range's sheet says.**
  `data.sort`, `data.sortAscending`, `data.sortDescending`, `data.filter`, `view.freezeTopRow`,
  `view.freezeFirstColumn`, `view.freezePanes`, `view.unfreezePanes`, `home.hideRows`,
  `home.unhideRows`, `home.hideColumns`, `home.unhideColumns`, `home.rowHeight`,
  `home.columnWidth` and `home.autofitColumnWidth` read `wb.active()` and never call
  `target_sheet` (`engine/src/cmd/data.rs:104-120` and `166-170`, for the sort), so
  `{"sheet": "Data", "range": "A1:D11"}` or `{"range": "Data!A1:D11"}` sorted, froze or resized
  the sheet on screen instead, and answered as if it had worked. Senko makes the named sheet
  active while a command of the agent's list runs and puts the active sheet back after it
  (`senko-sheets-engine` `params::other_sheet`). Upstream, each command should take its sheet
  from `target_sheet`.
- **A command sent without the parameters it needs opens a dialog and answers `null`.**
  `home.conditionalFormat` without `rule`, `data.validation` without `type`, `data.sort` without
  `keys` and `formulas.defineName` without `name` push a `UiRequest::Dialog` and return success.
  That suits a desktop UI. In a batch nobody answers the dialog, so Senko fails such a command
  (`needs more parameters`). `data.validation` also stores an unknown `type` as "any value" and
  an unknown `operator` as `between`, and `home.borders` ignores a preset it does not know;
  Senko refuses those before the command runs (`senko-sheets-engine` `params::check`).
- **Formulas whose ranges grow with their row are quadratic** (`calc/src/eval.rs`). At
  `opt-level = 1`, 20,000 running sums (`=SUM(A$1:A1)` filled down) took 24 s: each walks the
  stored cells above it (it copies nothing: `visit_range`), 200 million visits in all. One
  change at the head of a 50,000-cell chain those formulas read then took 29 s, 4.5 s of it
  finding the dependents. An exact-match lookup still searches its key column from the top for
  every call (0024 removed the copy, not the search). Excel keeps prefix sums and lookup
  indexes for these. The results are right.
- **`formulas.defineName` with a name that exists replaces it** without a word (the dialog's
  "already exists" check runs only when a name is edited, with `oldName`).
- **A rule's own range does not move with cells that are cut and pasted**, as it does in Excel:
  the conditional format or validation stays on the cells it was on (0021 moves what its
  formulas read).
- **`LEN`, `LEFT`, `MID` and the other text functions count Unicode scalar values**; Excel
  counts UTF-16 code units, so `LEN("😀")` is 1 here and 2 in Excel.
- **A formula with a trailing separator or no arguments is taken where Excel refuses it**:
  `=SUM(` is closed to `=SUM()` and evaluates to `#VALUE!`.
- **A whole-sheet range that includes its own cell is not always a circular reference**:
  `=COUNTA(A:XFD)` in `B1` evaluates instead of giving `#CIRC!`, while `=SUM(1:1048576)` there
  gives `#CIRC!`.
- **`review.newComment` on a cell that has a comment replaces it**, replies included, instead
  of adding a reply or refusing.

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
