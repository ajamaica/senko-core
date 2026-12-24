# WordCraft fixes, proposed upstream

Senko builds WordCraft at `e059dd7ec2d5477a367195d7789ad085a39a8368` (release v0.22.0) with the
patches in this folder, in order, applied by `deps/prepare_wordcraft_patched.sh` (through
`deps/prepare_patched_upstream.sh`, which also prepares GridCraft). Each section below is written
to become an upstream issue or pull request. Nothing has been opened upstream yet.

| Patch | Files | Lines |
|---|---|---|
| 0001 no system font folders on iOS and Android | fonts: `fontdb/names.rs` | +3 −2 |
| 0002 East Asian fallback by language | fonts: `cjk.rs` (new), `lib.rs`, `fontdb/fallback.rs`, `fontdb/fallback_data.rs`, `fontdb/tests.rs`, `fontdb/tests/sysfonts.rs`; doc: `resolve.rs`; layout: `para/builder.rs`; engine: `cmd.rs` | +387 −37 |
| 0003 PDF embeds fonts from shared bytes | fonts: `fontdb.rs`, `fontdb/face.rs`, `fontdb/tests.rs`, `lib.rs`; pdf: `exporter.rs` | +60 −5 |
| 0004 squash the undo steps since a mark | engine: `session/history.rs`, `tests.rs` | +75 −0 |
| 0005 the language-pack store is a feature | engine: `Cargo.toml`, `packs.rs` | +22 −10 |

The patches apply to the commit above with `git apply`, in order. They were written on a checkout
of v0.22.0 and WordCraft's own tests were run there on 2026-12-24, on macOS:

- `cargo test --locked -p wordcraft-fonts`: 163 passed, 1 failed
  (`fontdb::tests::a_thai_run_with_latin_falls_back_to_one_face`). The same test fails on the
  unpatched commit on that machine: it depends on the system's Thai fonts.
- `cargo test --locked -p wordcraft-pdf`: 138 passed, 2 failed
  (`lao_repeated_sara_am_raw_tounicode_has_no_extra_nikhahit`, `lao_text_extracts_correctly`). Both
  fail on the unpatched commit on that machine too (the system's Lao fonts).
- `cargo test --locked -p wordcraft-engine --lib -- squash_undo steps_since_a_mark`: 2 passed.
- `cargo check -p wordcraft-engine --no-default-features` for the host, `aarch64-apple-ios` and
  `aarch64-linux-android`, and with default features for the host: all build.

The typed-text marking of 0002 is tested in Senko's `docs/engine/tests/languages.rs`, and 0004 in
Senko's `docs/engine/tests/history.rs`.

## Dropped at v0.22.0

**Keep the East Asian font and language** (0002 of the set over `30993ffb`). WordCraft now reads
and writes `w:rFonts/@w:eastAsia` (`font_ea`, with its theme slot `font_ea_theme`) and
`w:lang/@w:eastAsia` (`lang_ea`) itself, in craft-libs' `craft-docx`. The patch's own test
(`crates/docx/tests/east_asian.rs`: runs and document defaults, read and round trip), ported to
the new test layout, passed on the unpatched v0.22.0 (3 passed, 0 failed), so the patch was
dropped. The one piece upstream doesn't have, `ResolvedChar::lang_ea`, moved into 0002 below,
which is what uses it.

## 0001: no system font folders on iOS and Android

**What.** `system_font_dirs()` returns no folders on iOS and Android, as it already does on wasm.

**Why.** On iOS and Android the function falls through to the Linux branch and lists
`/usr/share/fonts`, `/usr/local/share/fonts`, `$HOME/.fonts` and `$HOME/.local/share/fonts`.
`FontDb::global()` scans those the first time a lookup needs the system catalog: a document that
names a family the database lacks (Calibri, Aptos, Times New Roman), the font list, or the
fallback for a character no loaded face covers. On a phone none of those folders holds anything an
app may use (an iOS app's `HOME` is its own container, and Android apps can't list
`/system/fonts` reliably), so the scan finds nothing, but it still walks the file system from the
engine's thread whenever a document asks for an unknown family. An embedding app gets its fonts
from its host, which reads the files it may read and passes their bytes to `FontDb::add_font`.

**Upstream proposal.** The same one-line condition, or a public way to build `FontDb::global()`
with no font folders (for example a `FontDb::set_global_font_dirs` that must be called before
first use), so any embedding, not only mobile, can keep the engine off the file system.

**Behavior.** Desktop and wasm builds are unchanged. On iOS and Android, `FontDb::families()` and
lookups see the bundled fonts and whatever the host added; the catalog stays empty.

## 0002: East Asian fallback by language

**What.** `FontDb::fallback_styled_lang` and `FontDb::fallback_for_run_lang` rank the loaded faces
that cover a character, or a whole run, by East Asian tradition (Japanese, Simplified Chinese,
Traditional Chinese, Korean) before weight. The tradition is the character's own (kana, hangul,
bopomofo), else the run's (`w:lang/@w:eastAsia`, else `w:lang`), else the host's first East Asian
language (`cjk::set_preferred_languages`). `ResolvedChar` gains `lang_ea`, and layout passes the
run's language. Typed East Asian text gets the host's East Asian language, and typed right-to-left
text its right-to-left language, when the run has none.

**Why.** The fallback takes the first covering face by weight closest to Regular, whatever the
language. With an iPhone's CJK fonts loaded, Japanese drew in Apple SD Gothic Neo (Korean) and
Traditional Chinese in PingFang SC: the glyphs exist, but Han characters take the wrong
country's forms. v0.22.0 added a run-level fallback (`fallback_for_run`), which has the same gap.

**Upstream proposal.** A language parameter on the fallback lookups and a way for an embedding to
say which languages its user reads.

**Behavior.** Non-CJK fallback is unchanged (the tradition rank is 0 for every face); the fallback
caches are keyed by the tradition too. Tests: `crates/fonts/src/cjk.rs` (tags, characters, family
ranks, precedence).

## 0003: PDF embeds fonts from shared bytes

**What.** `FontFace::shared_data` returns a face's file bytes without a copy (`SharedFontData`),
and PDF export gives krilla those, under the same size and variation limits and the same panic
guard as craft-libs' `craft_pdf::write::font`, which it no longer calls.

**Why.** krilla embeds only the glyphs a PDF uses, but `craft_pdf::write::font` first copies each
used face's whole file. A CJK fallback face copies tens of megabytes per export on a phone
(Senko's quality report: PDF export of a Korean document cost +58 MiB).

**Upstream proposal.** The same accessor, and a `craft_pdf::write::font` that takes shared bytes.

**Behavior.** The PDF bytes are unchanged. Test: `fontdb::tests::added_faces_share_their_file`
(an added face shares its file's buffer).

## 0004: squash the undo steps since a mark

**What.** `Session::squash_undo(mark, doc, sel, label)` replaces every undo step pushed since
`mark` (from WordCraft's own `Session::undo_mark`) with one step named `label` that goes back to
`doc` and `sel`, the document and selection when the mark was taken, clears redo and closes the
typing group, and returns how many steps it replaced. The document, the selection and `rev` stay
as they are.

**Why.** Senko's Ask Senko makes one Undo per chat message however many changes the agent made
(`WD_HISTORY_SQUASH`). v0.22.0 has `undo_mark` and `merge_undo_since`, which fold the steps since
a mark into the first of them: that step keeps the first edit's name, and when the undo limit has
pushed the mark's own step out, it no longer goes back to where the mark was taken. `squash_undo`
is built on the two, names the step, and makes it go back to the mark in every case.

**Upstream proposal.** The same function, for any embedding that groups an agent's or a macro's
changes into one Undo.

**Behavior.** Nothing changes unless an embedding calls it. Tests:
`tests::squash_undo_folds_the_steps_since_the_mark_even_at_the_undo_limit` and Senko's
`docs/engine/tests/history.rs`, which runs it through `DocsDocument`.

## 0005: the language-pack store is a feature

**What.** `wordcraft-engine` gets a `font-store` feature, on by default, that holds its
`craft-font-store` and `craft-font-catalog` dependencies and the code in `packs.rs` that uses them
(`use_font_store`, `use_font_store_in`, `Cancel`). Without it the engine is built as it already is
for wasm: language packs come only from what the build embeds.

**Why.** `craft-font-store` downloads language packs: it brings an HTTP client, a TLS stack with
its own roots and an archive reader (`ureq`, `rustls`, `ring`, `webpki-roots`, `tar`,
`cap-primitives`), and `craft-font-catalog` brings `fontique`. An app that embeds the engine and
must not fetch anything by itself, or that ships under a size budget, has no way to leave them
out: `cargo tree -p wordcraft-engine --target aarch64-apple-ios` listed all of them at v0.22.0.
Senko builds the engine with `default-features = false`.

**Upstream proposal.** The same feature.

**Behavior.** Default builds are unchanged. Without the feature nothing in the engine can
download a pack; Senko blocks the commands that list, install and remove packs as well.
