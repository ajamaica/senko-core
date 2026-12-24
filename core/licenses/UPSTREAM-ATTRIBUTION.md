# Upstream code in senko-core

## GridCraft

- Source: https://github.com/storytold/gridcraft at `fb3737aa0308114dc14afd1dc4960a939bc34eed`
  (2026-10-11), with Senko's patch set applied (below). `deps/prepare_gridcraft_patched.sh`
  checks the pin out and applies the patches; cargo builds the crates from that tree.
- Modified: twenty-four patches in `src/shared/core/patches/gridcraft/`. The first seven make the reader
  do less redundant work and keep the model, the values, the warnings and the saved bytes the same
  (one difference at GridCraft's 1 GB package total: a part read once counts once); 0008 and 0009
  change which formulas parse and how LET parameters read back, 0010 how a workbook's Normal
  font and column widths read, 0011 publishes the `.xls` reader's stream for Senko's
  pre-scan without changing what the reader does, and 0012 to 0024 fix editing, formula,
  CSV and calculation behaviour (below). They carry
  GridCraft's license (MIT OR Apache-2.0)
  like the code they change, and the patched files keep their upstream form apart from the
  patched lines (GridCraft's files have no per-file license headers).
  - `0001-read-parts-once`: a drawing, chart, table, comments or threaded-comments part, or a
    worksheet part, reached by several references is read and parsed once, and kept only until
    its last use.
  - `0002-share-pivot-caches`: a parsed pivot cache is shared by its PivotTables.
  - `0003-share-conditional-format-ranges-and-dxfs`: conditional-format rules share their
    ranges and dxf styles.
  - `0004-share-hyperlink-records`: the cells of one hyperlink share one record.
  - `0005-share-comment-author-names`: comments and replies share their authors' names.
  - `0006-index-array-formula-ranges`: an array-range check indexed by row and column instead
    of a scan per cell.
  - `0007-csv-fields-without-empty-strings`: CSV records without a `String` per empty field.
  - `0008-formula-length-limit-and-iterative-chains`: formulas are held to 8,192 characters as
    shown, operator chains are evaluated in a loop, and formula trees are freed without recursion.
  - `0009-xlsx-read-let-parameters-without-file-prefix`: the reader takes Excel's `_xlpm.` prefix
    off LET and LAMBDA parameters in cell formulas, so a formula reads back as it was saved.
  - `0010-xlsx-keep-the-normal-style-font`: the reader keeps the workbook's Normal style as the
    default style, and column widths are read and written in its font's digits.
  - `0011-xlsx-publish-the-xls-workbook-stream`: `xls_workbook_stream` returns the `.xls`
    `Workbook` stream exactly as the reader reads it, so the open policy can bound the reader's
    work first.
  - `0012-engine-store-a-typed-validation-list-in-quotes`: a validation list typed as its
    entries is stored quoted, so a saved file still holds a list.
  - `0013-engine-rule-formulas-follow-structural-edits`: the formulas of conditional formats and
    data validations adjust with inserted and deleted rows and columns and with sheet renames.
  - `0014-calc-large-edits-skip-the-blocked-spill-search`: an edit of many cells searches for
    blocked spills only on sheets that have one.
  - `0015-formula-report-the-problem-in-the-formula-as-typed`: a formula error is about the text
    as typed, and names tokens by their text.
  - `0016-formula-read-a-range-with-its-sheet-on-both-corners`: `Data!A1:Data!B2` parses as a
    range.
  - `0017-core-dotted-numbers-are-dates-only-with-a-full-year`: `1.2.3` stays text.
  - `0018-csv-write-dates-and-formatted-numbers-as-they-read`: CSV and TSV keep dates, times,
    currency and percentages as text that reads back as the same number.
  - `0019-engine-a-refused-name-says-which-rule-it-broke`: a defined name or table name that is
    refused says which rule it broke.
  - `0020-engine-comments-notes-and-links-travel-in-a-sort`: comments, notes and hyperlinks move
    with their cells when a range is sorted.
  - `0021-engine-rules-and-charts-follow-cut-and-paste`: chart series, sparklines and the
    formulas of conditional formats and validations follow cells moved by a cut and paste.
  - `0022-engine-cell-get-gives-text-its-apostrophe`: `cell.get`'s `input` has a leading
    apostrophe on text that would otherwise be read back as a number, a date or a formula.
  - `0023-engine-refuse-pasted-text-past-the-sheet-edge`: a text paste that does not fit on the
    sheet is refused instead of cut off.
  - `0024-calc-keep-the-array-of-a-block-read-again`: one recalculation copies a block that
    several formulas read as an array at most twice.
- Crates linked: gridcraft-core, gridcraft-numfmt, gridcraft-formula, gridcraft-functions,
  gridcraft-model, gridcraft-calc, gridcraft-xlsx, gridcraft-chart, gridcraft-engine, and
  gridcraft-pdf through the engine. Not used: gridcraft-ui-egui, gridcraft-mcp and the apps.
- License: MIT OR Apache-2.0, at the licensee's option. Senko (GPL-3.0) takes it under MIT and
  ships both texts (`LICENSE-MIT`, `LICENSE-APACHE`) and GridCraft's `NOTICE`
  (`NOTICE-GridCraft`).
- Brand: the ArtCraft name, wordmark and logos in upstream `docs/brand/` are trademarks of the
  ArtCraft Team, are not covered by the license, and are not used in Senko. No bundled
  upstream assets are used; craft-fonts is never embedded (`CRAFT_FONTS_DIR` is unset by
  `scripts/env.sh`, and `senko-core` refuses to compile with it set).

## FilmCraft

- Source: https://github.com/storytold/filmcraft at `0800a8b0aa4a703ba42172f415b45a61f8d8a5e1`,
  unmodified (the Videos engine, through `videos/`).
- License: MIT OR Apache-2.0; both texts and FilmCraft's `NOTICE` ship. It compiles in the Inter,
  JetBrains Mono and Noto Serif fonts, whose OFL-1.1 texts ship too. Craft-fonts is never
  embedded, and the ArtCraft brand files are not used.

## PhotoCraft

- Source: https://github.com/storytold/photocraft at `fd351918e52f31df3f692a063c5db959bc5c9365`,
  unmodified (the Images engine, through `images/engine` and `images/bridge`).
- License: MIT OR Apache-2.0; both texts and PhotoCraft's `NOTICE` ship. Its text crate compiles in
  the Inter and JetBrains Mono fonts (deflated by its build script) and the SCOWL English word list
  (`assets/dict/en_US-scowl-50.txt.gz`); their OFL-1.1 and SCOWL texts ship too. Its colour crate
  compiles in PhotoCraft's own synthetic CMYK ICC profile (CC0-1.0, upstream `ATTRIBUTION.md`).
  Craft-fonts is never embedded, and the ArtCraft brand files and Lucide icons are not used.
- Adapted code: `senko-images-engine` (Senko's crate, GPL-3.0-only) includes code adapted from
  PhotoCraft at the same pin: the filesystem command policy (`src/policy.rs`, from the automation
  workspace), the channel view (`src/view.rs`, from `ui-egui/channel_view.rs`), and the import
  preflight grammars and fixtures (`src/bounds.rs`, `src/bounds/affinity_stream.rs`,
  `src/bounds/pdn_nrbf.rs`, `tests/fixtures/pdn.rs`). That code is used under MIT OR Apache-2.0
  and taken under MIT. PhotoCraft's `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE` and `ATTRIBUTION.md`
  are in `photocraft/`, checked byte for byte against the pinned checkout, and ship with the
  crate's entry in `senko-core-licenses.txt`.
- Each upstream `NOTICE` (GridCraft, FilmCraft, PhotoCraft) refers to its `ATTRIBUTION.md` for the
  per-file asset list, so the bundle includes each one (GridCraft's as `ATTRIBUTION-GridCraft.md`).

## Crates GridCraft, FilmCraft, PhotoCraft and Senko depend on

Listed with their licenses in `DEPENDENCIES.md`, generated by `scripts/licenses.py`, which also
writes the one license file each app bundles, `senko-core-licenses.txt`: every linked crate with
its authors, license and exact-version source, the fonts, and each license and notice text.
Symphonia's MPL-2.0 text (`LICENSE-Symphonia.txt`) comes from its 0.5.5 repository because the
published crates leave it out.

## DeckCraft

- Source: https://github.com/storytold/deckcraft at `99f845c691382f9d6e38d224cd19b617ac49096d`
  (0.20.0), unmodified. Senko's `senko-decks-engine` adapts native host behavior,
  including equation formatting and property/presenter controls. Upstream's MIT,
  Apache-2.0, NOTICE and ATTRIBUTION.md texts are committed in `licenses/deckcraft/`.
- The model, renderer, codecs, animation and format writers are the pinned crates.
  Senko wraps them with transactional persistence, bounded sessions and native
  touch surfaces. `decks/parity/` tracks runtime certification separately from
  implementation coverage. The ArtCraft name and brand assets are not used.
