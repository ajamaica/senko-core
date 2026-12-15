# Upstream: Lapce

Pin: `f66ffaa95387794205c35864517de70958b9ea8d` (https://github.com/lapce/lapce)

Linked from crates (not copied): `floem-editor-core` at floem rev
`31fa8f444c37f4c314f47d88c23ffdbc25f2ab53` (`default-features = false`, feature `serde`),
and `lapce-xi-rope` 0.3.2.

## Copied files

| Upstream path | Local path | Changes |
|---|---|---|
| `LICENSE` | `LICENSE` | none |
| `lapce-proxy/src/buffer.rs` | `lapce-proxy/src/buffer.rs` | none; reference only, not compiled (it depends on lsp-types and lapce-rpc) |
| `lapce-core/src/syntax/edit.rs` | `lapce-core/src/syntax/edit.rs` | none; reference only, not compiled |
| `lapce-core/src/syntax/util.rs` | `lapce-core/src/syntax/util.rs` | none; reference only, not compiled |

## Adapted code

| Local file | Derived from | Changes |
|---|---|---|
| `../../engine/src/buffer.rs` | `lapce-proxy/src/buffer.rs` (`Buffer::new`, `load_file`, `save`) | Rewritten without LSP/RPC types. Adds encoding detection (UTF-8, UTF-8 BOM, UTF-16 BOM, Windows-1252 fallback), binary/read-only classification and size limits, UTF-16 column conversion, and atomic save (temp file in the same folder, then rename) with disk-change detection by mtime and size, replacing the `.bak` copy and in-place truncate. Task 2: each buffer also holds its `Language` (from the path, then a shebang) and its syntax tree, which edits keep in step and undo/redo reset. |
| `../../engine/src/syntax/edit.rs` | `lapce-core/src/syntax/edit.rs` | `SyntaxEdit::from_delta`/`from_factored_delta` (which factored a `RopeDelta`) replaced by `input_edits`, built from one edit batch's validated, sorted, non-overlapping byte ranges and returned last-to-first. `point_at_offset` fixed: Lapce measured the column back from the next line's start; it is now the byte column from the line's start, clamped to the text. `traverse` counts bytes, not chars, as tree-sitter `Point` columns are bytes. `create_insert_edit`/`create_delete_edit` folded into one replace edit. |
| `../../engine/src/syntax/util.rs` | `lapce-core/src/syntax/util.rs` | Ported to tree-sitter 0.27 (same `TextProvider` shape); the node's start is clamped to the rope as well as its end. Comments reworded. |

## Not forked (MPL-2.0)

Lapce's `lapce-core/src/syntax/mod.rs` and `lapce-core/src/syntax/highlight.rs` are not
Apache-2.0: their headers put them under MPL-2.0 as code taken from Helix, and both use `unsafe`.
They are not copied, kept here, or used as a source. `../../engine/src/syntax/mod.rs`
(tree upkeep, lazy incremental parse with a time budget, brackets, folds, selection growth) and
`../../engine/src/syntax/highlight.rs` (capture-to-scope mapping and per-line painting into
`Span`s) are written for Senko and only fill the same role. Lapce's `LapceLanguage` (with
`libloading` grammars and downloaded queries) is replaced by the static table in
`../../engine/src/languages.rs`, and `lapce_rpc::style` by `Span`/`SCOPES`. Grammar and query
licenses are in `../../engine/queries/LICENSES.md`.

## Written fresh (no Lapce code)

Project files and search (Task 3) fill the role of Lapce's file listing and global search in
`lapce-proxy/src/dispatch.rs`, but no code from that file is copied or adapted: there is no
local copy of it at the pin, and the Senko versions were written directly on the crates' public
APIs. `../../engine/src/project.rs` lists one folder level with `ignore::WalkBuilder` (project
`.gitignore`, `.ignore` and hidden-file rules; no parent, global or `info/exclude` ignore
files, so nothing outside the root is read; links never followed), detects changes by
comparing per-folder `{name → (mtime, size)}` snapshots (no `notify`), and creates, renames and trashes entries. `../../engine/src/search.rs`
searches with `grep-searcher` and `grep-regex` over the same walker, with include/exclude globs,
binary and size skips, a match cap and cancellation, and replaces through `Workspace::edit` for
open files. Crates: `ignore`, `grep-searcher`, `grep-matcher`, `grep-regex` (all
`Unlicense OR MIT`).

`../../engine/src/clone.rs` (Phase 2, anonymous shallow clone) is written for Senko on `git2`'s
public API and copies no Lapce code; Lapce's own git code in `lapce-proxy` is not a source for
it. It links `git2` 0.21 with vendored libgit2 (GPL-2.0 with its linking exception, approved 2026-11-06; its bundled xdiff is
LGPL-2.1-or-later, approved 2026-11-25) and vendored OpenSSL (on Android built with the NDK's weak-symbol switch, set in
`deps/build_senko_core_android.sh`); Lapce's own `git2` dependency and
features are not used.

`../../engine/src/commands.rs` (Phase 2, editor commands and in-buffer find) is written for
Senko on `floem-editor-core`'s public API (MIT, linked as above): `RopeText` queries, grapheme
and word movement (`move_word_backward_deletion`, `select_word`), `get_char_property` and the
bracket tables in `util`. Its behaviour follows floem's `Action::do_edit` with Lapce's defaults
(auto-closing pairs, auto-indent, soft-tab backspace, line comments), but no floem or Lapce code
is copied, and `do_edit` is not called: it edits the buffer in place in several steps, so each
command is planned as one batch of byte ranges and applied through the same path as
`Workspace::edit`. Typed-character undo grouping is Senko's own (see `buffer.rs`, `Typing`).
`Workspace::find` reuses `search.rs`'s matcher on the live buffer.

## Never linked

floem (UI), lapce-app, wasmtime*, wasi-common, alacritty_terminal, interprocess,
libloading, and Lapce's build.rs. (`git2` is linked since Phase 2, for `clone.rs` only, with
Senko's own feature set.)
