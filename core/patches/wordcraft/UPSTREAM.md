# WordCraft fixes, proposed upstream

Senko builds WordCraft at `30993ffb3f3ec710e0a285865e4de731518687ae` with the patches in this
folder, in order, applied by `deps/prepare_wordcraft_patched.sh` (through `deps/prepare_patched_upstream.sh`,
which also prepares GridCraft). Each section below is written to become an upstream issue or pull
request. Nothing has been opened upstream yet.

The patches apply to the commit above, in order. With 0001 alone, `cargo test --locked -p wordcraft-fonts` in the
patched tree gives 32 passed, 0 failed (as at the commit: the change is behind
`target_os = "ios"` and `"android"`, which the desktop tests don't build for).

| Patch | Files | Lines |
|---|---|---|
| 0001 no system font folders on iOS and Android | fonts: `fontdb.rs` | +3 −2 |
| 0002 keep the East Asian font and language | doc: `props.rs`, `resolve.rs`; docx: `read/props.rs`, `write/props.rs`, `tests/east_asian.rs` | +129 −12 |
| 0003 East Asian fallback by language | fonts: `cjk.rs` (new), `lib.rs`, `fontdb.rs`; layout: `para.rs`; engine: `cmd/mod.rs` | +298 −13 |
| 0004 PDF embeds fonts from shared bytes | fonts: `fontdb.rs`, `lib.rs`; pdf: `lib.rs` | +43 −2 |
| 0005 squash the undo steps since a mark | engine: `session.rs`, `lib.rs`, `tests.rs` | +82 −1 |

0002 to 0004 apply to the commit with `patch -p1` in order. They and WordCraft's own tests were built and run
on 2026-10-13 (`wordcraft-fonts`, `wordcraft-docx` with `east_asian`, `wordcraft-layout`, `wordcraft-pdf` and
`wordcraft-engine` pass); the typed-text marking of 0003 is tested in Senko's `docs/engine/tests/languages.rs`.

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

## 0002: keep the East Asian font and language

**What.** Run properties gain `font_ea` (`w:rFonts/@w:eastAsia`) and `lang_ea`
(`w:lang/@w:eastAsia`). The reader keeps them, the writer writes them back in schema order, they
inherit, overlay and compare like the other run properties, and they reach `ResolvedChar`.

**Why.** At the pinned commit the reader ignores both attributes, so a save drops a Japanese,
Chinese or Korean document's East Asian font and language, and every Word document's default
`w:eastAsia` font in `docDefaults` (Senko's quality report found it gone from every fixture).

**Upstream proposal.** The same fields. Later WordCraft commits already read and write `font_ea`;
`lang_ea` is still missing there.

**Behavior.** Documents without East Asian properties are unchanged. Tests:
`crates/docx/tests/east_asian.rs` (runs and document defaults, read and round trip).

## 0003: East Asian fallback by language

**What.** `FontDb::fallback_styled_lang` ranks the loaded faces that cover a character by East
Asian tradition (Japanese, Simplified Chinese, Traditional Chinese, Korean) before weight. The
tradition is the character's own (kana, hangul, bopomofo), else the run's (`w:lang/@w:eastAsia`,
else `w:lang`), else the host's first East Asian language (`cjk::set_preferred_languages`). Layout
passes the run's language. Typed East Asian text gets the host's East Asian language, and typed
right-to-left text its right-to-left language, when the run has none.

**Why.** The fallback took the first covering face by weight closest to Regular, whatever the
language. With an iPhone's CJK fonts loaded, Japanese drew in Apple SD Gothic Neo (Korean) and
Traditional Chinese in PingFang SC: the glyphs exist, but Han characters take the wrong
country's forms.

**Upstream proposal.** A language parameter on the fallback lookups and a way for an embedding to
say which languages its user reads.

**Behavior.** Non-CJK fallback is unchanged (the tradition rank is 0 for every face). Tests:
`crates/fonts/src/cjk.rs` (tags, characters, family ranks, precedence).

## 0004: PDF embeds fonts from shared bytes

**What.** `FontFace::shared_data` returns a face's file bytes without a copy, and PDF export gives
krilla those instead of `face.data().to_vec()`.

**Why.** krilla embeds only the glyphs a PDF uses, but the export first copied each used face's
whole file. A CJK fallback face copied tens of megabytes per export on a phone (Senko's quality
report: PDF export of a Korean document cost +58 MiB).

**Upstream proposal.** The same accessor and call.

**Behavior.** The PDF bytes are unchanged. Test: `fontdb::shared_data_tests` (an added face
shares its file's buffer).

## 0005: squash the undo steps since a mark

**What.** `Session::undo_mark` records where the undo history stands (its depth, the steps the
undo limit has pushed out so far, the document and the selection). `Session::squash_undo(&mark,
label)` replaces every step pushed since with one step named `label` that goes back to the marked
document and selection, clears redo and closes the typing group, and returns how many steps it
replaced. The document, the selection and `rev` stay as they are.

**Why.** Senko's Ask Senko makes one Undo per chat message however many changes the agent made
(`WD_HISTORY_SQUASH`). `edit_snapshot` + `restore` + `checkpoint` fold them only while at most
`SNAPSHOT_HEAD` (4) steps leave a full stack: past that, `restore` truncates to the old depth, so
some folded steps stay under the new one and the next Undo brings part of the agent's work back
(seen in Senko's `docs/engine/tests/history.rs` at 510 + 12 steps). `squash_undo` counts the
evicted steps, so the fold is exact however many there were.

**Upstream proposal.** The same pair, for any embedding that groups an agent's or a macro's
changes into one Undo.

**Behavior.** Nothing changes unless an embedding calls it. Tests: `tests::squash_undo_folds_the_steps_since_the_mark_even_at_the_undo_limit`
(written for upstream; Senko's workspace can't run WordCraft's own tests, so it was not run here) and
Senko's `docs/engine/tests/history.rs`, which runs it through `DocsDocument`.
