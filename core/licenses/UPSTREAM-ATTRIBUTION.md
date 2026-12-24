# Upstream code in senko-core

## GridCraft

- Source: https://github.com/storytold/gridcraft at `fc9fd456b70041e7beced6d295085b83349c3ea3`
  (v0.20.0, 2026-11-29), with Senko's patch set applied (below). `deps/prepare_gridcraft_patched.sh`
  checks the pin out and applies the patches; cargo builds the crates from that tree.
- Modified: eighteen patches in `src/shared/core/patches/gridcraft/`. 0001 to 0004 add items
  Senko calls and change nothing a file reads as (`api-only.txt` lists them); 0005 to 0011 fix
  editing, formula and calculation behaviour; 0012 to 0016 change how the reader measures column
  widths and bound the memory a hostile workbook can make it copy (0018 too); 0017 carries an upstream
  fix made after the pin. `patches/gridcraft/UPSTREAM.md` has the reason and the test for each, and
  what became of the patches the earlier pin carried. They carry GridCraft's license
  (MIT OR Apache-2.0) like the code they change, and the patched files keep their upstream form
  apart from the patched lines (GridCraft's files have no per-file license headers).
  - `0001`: `xls_workbook_stream` returns the `.xls` `Workbook` stream exactly as the reader
    reads it, so the open policy can bound the reader's work first.
  - `0002`: an optional `read-stats` feature counts part reads, for Senko's tests only.
  - `0003`: the reader's built-in number format table is public (`builtin_format`).
  - `0004`: `io::open_bytes_as_stored` opens a file with the row heights it stores, without
    fitting rows to their text.
  - `0005`: dotted numbers are a date only with a four-digit year, so `1.2.3` stays text.
  - `0006`: a formula's parse error names a token by its text.
  - `0007`: a defined name or table name that is refused says which rule it broke.
  - `0008`: `cell.get`'s `input` has a leading apostrophe on text that would otherwise be read
    back as a number, a date or a formula.
  - `0009`: a text paste that does not fit on the sheet is refused instead of cut off.
  - `0010`: formulas are held to 8,192 characters as shown (`display_chars`), and unions are
    evaluated in a loop.
  - `0011`: one recalculation copies a block that several formulas read as an array at most
    twice.
  - `0012`: column widths are read and written in the digits of the workbook's Normal font.
  - `0013`: a parsed pivot cache is shared by its PivotTables.
  - `0014`: the copies of conditional-format ranges are capped for the whole workbook.
  - `0015`: the copies of a hyperlink over a range are charged to one budget for the workbook.
  - `0016`: comment author and person names are cut to 255 characters.
  - `0017`: a chart made by a command takes Excel's default style 2 instead of the greyscale
    style 1 (upstream commit `07275e86`, after the pin).
  - `0018`: a table part a sheet names many times is read once, and table columns are held to
    one budget for the workbook.
- Crates linked: gridcraft-core, gridcraft-numfmt, gridcraft-formula, gridcraft-functions,
  gridcraft-model, gridcraft-calc, gridcraft-xlsx, gridcraft-chart, gridcraft-engine, and
  gridcraft-pdf and gridcraft-math through the engine. Not used: gridcraft-ui-egui,
  gridcraft-mcp and the apps.
- craft-libs: at this pin GridCraft reads and writes files through the craft-* crates of
  https://github.com/storytold/craft-libs at `8fa4db64a9bb943520259ea95331a303ba788f21`
  (MIT OR Apache-2.0, unmodified; the same project family). `DEPENDENCIES.md` lists each one.
  Senko's patches cannot reach that code, so its limits are GridCraft's own and Senko's open
  policy, which runs before it.
- Equations: gridcraft-math lays equations out with the RaTeX crates (MIT). Their published
  archives have no license text, so the repository's is committed under `licenses/native/`;
  ratex-font holds glyph metrics that follow KaTeX's (MIT, text attached), and no font file.
- Data: GridCraft's regional formats (`crates/core/src/region.rs`) follow Unicode CLDR under
  the Unicode License v3, and its PDF writer holds advance widths from Adobe's Core 14 font
  metrics; both are numbers typed into the source. The Unicode license is in `NOTICE-GridCraft` and
  Adobe's terms are in `ATTRIBUTION-GridCraft.md`; both files ship.
- License: MIT OR Apache-2.0, at the licensee's option. Senko (GPL-3.0) takes it under MIT and
  ships both texts (`LICENSE-MIT`, `LICENSE-APACHE`) and GridCraft's `NOTICE`
  (`NOTICE-GridCraft`).
- Brand: the ArtCraft name, wordmark and logos in upstream `docs/brand/` are trademarks of the
  ArtCraft Team, are not covered by the license, and are not used in Senko. No bundled
  upstream assets are used: the fonts GridCraft's `NOTICE` lists belong to its desktop UI
  (egui), which Senko does not build, and craft-fonts is never embedded (`CRAFT_FONTS_DIR` is
  unset by `scripts/env.sh`, and `senko-core` refuses to compile with it set).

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
