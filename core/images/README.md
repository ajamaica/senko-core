# Senko Images

PhotoCraft joins Videos in `src/shared/core`: one workspace, one `Cargo.lock`,
one `libsenko_core.a` per iOS SDK and one `libsenko_core_jni.so` per Android ABI.
The image bridge remains an `rlib` with the same `si_call` ABI and `SenkoImages`
module. Both native apps use the core build scripts; there is no separate image
Rust library. See [the shared core](../README.md) for build configuration.

## Native editor integration

The pinned PhotoCraft v0.7.0 engine drives Senko's native SwiftUI and Compose
editors. `workspace::Workspace` provides native documents, command discovery,
layers, masks, editable text, painting, selections, channels, Quick Mask,
Bezier paths, transforms, image import/export and embedded Smart Objects.
Projects live in `/var/senko/shared/Images/*.pcraft`; Files and chat previews open
editable projects. The `senko-images` tool uses the same live coordinator as UI.

Prepared agent edits persist atomically before committing one **Senko Edit**
undo step. The Adjust tool commits its dials and looks with `SI_COMMIT_STEPS`
(`Workspace::commit_steps`): several steps as one undo step under the host's
label ("Adjust"), all or nothing. Its looks tiles read `SI_LAYER_PREVIEW`
(`Workspace::layer_preview`): a layer thumbnail with up to 16 adjustment or
filter steps applied to a private copy, never the live canvas. Failed agent persistence leaves both the live document and prior file
unchanged. Failed manual saves retain dirty work for retry. Forms and gestures
capture their opening identity and reject concurrent stale edits. Permission
requests expire, queue without replacing an active prompt, and ignore late grants.

`image.trim` takes Senko's own `"basedOn": "border"` (`border.rs`): it crops to the
photo inside a scan's plain white or black paper, allowing for noise, tint and dust.
Upstream's modes need edges of exactly one colour.

Import preflight bounds decoded pixels, native tile data and nesting, SVG data
URLs/compression, ORA layers, RAW previews, PDN serialization and Affinity metadata.
These limits constrain accepted inputs; they do not guarantee peak process RSS.

Full mobile validation on main `40b06af1` before the Videos-completion rebase
to `4f20b4db` (current core checks are recorded in the progress document):

- Shared workspace tests, formatting and Clippy pass: 24 Images workspace tests,
  eight import-bound tests, 10 compatibility roundtrips and five bridge tests.
- C, Swift and JNI harnesses pass against the umbrella library; independent PNG
  decoding checks exported pixels. Combined JNI tests exercise both engine orders.
- Android: 2,190 unit tests and 19 native integration tests pass. The one Docs
  prompt test the user asked to leave unchanged is excluded from the final unit
  run; the earlier full run reproduced its known failure. The full unsigned
  Android Release APK passes R8, with one optimized JNI library and preserved native names.
- iOS: 48 integration/permission tests and all five editor UI tests pass. Optimized
  simulator/device libraries and the full unsigned iPhone Release archive build.
- A host 24-MP paint/render/save/reopen probe passes with matching pixel checksum:
  7.13 seconds and about 516.5 MiB peak RSS. This is a sparse host fixture, not a
  physical-phone performance guarantee.

App QA records (in git history)
cover app QA and validation. Physical-device memory pressure, display-profile
fidelity, external desktop plugins and upstream unimplemented features are not
claimed by this port. The app exposes the actual command registry and reports
unsupported engine/host commands rather than substituting fake results.

Native reopen preserves saved layer IDs. Inspection includes top-to-bottom
`layerPath` indices; commands can use `params.layerPath` instead of `params.layer`.
`senko-images inspect PROJECT --contents '[[0]]'` reads embedded Smart Object
contents in a private session. Each additional array traverses a nested Smart
Object. Use `layer.smartObjects.editContents` with those layer paths in a batch,
then target its inspected child layers; contents save outward automatically.
Paths refer to the current layer order at each command step. Inspection keeps
the same project version token and never changes the user's canvas or pending edit.
Settings forms retain their opening identity and disable Apply after a concurrent
edit. The worker checks the same identity before execution; native tests confirm
a stale manual draft preserves the agent's pixels and file, and a fresh draft works.

CI prepares the pinned compiler with `scripts/ci/prepare_images_rust.py`, using
checksum-pinned rustup and isolated Cargo/Rustup directories under ignored build
output. iOS builds the required SDK archive; Android Gradle discovers this
compiler and builds the real JNI library. Local macOS bootstrap/reuse and
environment discovery checks passed. The previous standalone hosted Linux run
passed; the unified-core CI job will run on the updated PR.

The `senko-images inspect` response includes both `revision` and `version`. Agent
`edit` and `place` require `--revision REVISION --version VERSION`; inspect again
after any stale error. The version identifies the live session or hashes the
closed canonical file, so revision 1 after reopen cannot match an older session.

The earlier foundation description below documents the retained legacy
`ImageSession` compatibility API; its limited PNG rules do not describe the new
Workspace API used by the app.

---

# Senko Images engine foundation

This is a bounded Rust adapter over actual PhotoCraft engine commands, IO, native
format and CPU composition. This section documents the retained compatibility
API, which is narrower than the Workspace API used by the native apps.
The [native bridge](bridge/README.md) is part of the unified Senko core.

PhotoCraft source: https://github.com/storytold/photocraft/tree/fd351918e52f31df3f692a063c5db959bc5c9365
(version 0.7.0). All direct PhotoCraft dependencies use that immutable git
revision. Cargo.lock pins the complete resolved graph. There are no local path
patches, substitute raster algorithms, mock codecs or UI/shell dependencies.
The upstream checkout was inspected read-only.

## API and exact scope

`ImageSession` owns one private `photocraft_engine::Session`. Its Rust ownership
and `&mut self` mutation methods serialize access; callers should keep it on a
worker thread. Dropping it releases document/history state. Returned bytes and
previews are owned values; no upstream mutable document or command dispatcher is
exposed.

- `import_png(&[u8])`: static RGB/RGBA **8-bit** PNG bytes. This initial scope
  rejects palette/grayscale/16-bit images, APNG, ICC and compressed/text metadata.
  Accepted chunks: IHDR, IDAT, IEND, sRGB, gAMA, cHRM, pHYs. It never silently
  downsamples intake. Header preflight uses `png`; actual document import uses
  `photocraft_io::import`. Upstream import warnings are available via
  `import_warnings()`.
- `apply(expected_revision, Operation)` and `apply_json(expected_revision, str)`:
  the table below is the entire allowlist. Invalid or stale requests never reach
  the upstream engine. JSON requires an object with an `op` tag, exact parameter
  names/types, and no extra fields. NaN/infinity, fractional/zero/oversized
  dimensions and arbitrary rotations are rejected. Upstream failures restore
  the document/history snapshot; caught unwinding panics return `Error::Panic`.
- `revision()` starts at 1 and advances after each successful command, including
  undo/redo and accepted no-op edits. Rejected commands do not advance it. A
  revision is **session-local**: callers must also retain their session identity
  when routing asynchronous edits. Reopening begins a fresh sequence/history;
  old session requests must never be routed to a new session by revision alone.
- `preview()`: actual `photocraft_compose::render`, converted by upstream to
  row-major straight-alpha RGBA8 at full document size, with dimensions/revision.
  This is an unprofiled raster preview, not a display-profile-managed mobile
  renderer. No GPU, thumbnail cache, viewport scaling or cancellation API yet.
- `save_native()`: actual lossless `.pcraft` ZIP bytes using
  `photocraft_format::save_to_bytes`. Saves document data, not undo history or
  adapter revision. No disk writes and no saved/dirty bookkeeping. The platform
  store must atomically persist these bytes, associate the saved revision with
  the correct session, and preserve previous bytes on failure.
- `open_native(&[u8])`: actual upstream loader, with bounded manifest preflight
  and decompression limits. Supports one RGB/U8 raster layer with RGBA8 surface,
  whose tiles lie inside the canvas. Rejects additional layers, auxiliary channel
  surfaces, selections, profiles, patterns, layer comps/snapshots, timeline,
  masks, effects, fill caches, video and auxiliary geometry (guides, paths, notes,
  measurement state and slices). Exact raster content bounds must fit the canvas,
  including pixels in partial edge tiles. Resolution/light/opacity values are
  validated before loading. It does not claim general desktop
  `.pcraft` interoperability. Fresh IDs are allocated on reopen.
- `export_png()`: actual `photocraft_io::export`, leaving the editable document
  unchanged. XMP/free-form text embedding is disabled. Unexpected export warnings
  become errors. Opaque output can be RGB; transparent output retains alpha.

| Operation / JSON `op` | Parameters | Actual Session command |
|---|---|---|
| `Resize` / `resize` | integer-valued `width`, `height`, each 1–2048 | `image.imageSize`, nearest resampling |
| `Rotate` / `rotate` | `degrees`: 90, 180 or 270 clockwise | `image.imageRotation.90cw`, `.180`, `.90ccw` |
| `FlipHorizontal` / `flip_horizontal` | none | `image.imageRotation.flipCanvasHorizontal` |
| `FlipVertical` / `flip_vertical` | none | `image.imageRotation.flipCanvasVertical` |
| `Invert` / `invert` | none | `image.adjustments.invert` |
| `Undo` / `undo` | none; must have history | `edit.undo` |
| `Redo` / `redo` | none; must have redo state | `edit.redo` |

No JPEG intake/export, blank-project creation, crop, text, brushes, layer editing,
plug-ins, filesystem commands, arbitrary upstream command IDs or assistant
transport is exposed.

## Resource limits and failure boundaries

Inputs: 32 MiB; canvas: 2048 per side (at most 4,194,304 pixels); JSON command:
1024 bytes. Native manifest: 1 MiB with serde's recursion limit enabled; native
blob: 1 MiB; total decoded tile/blob data: 32 MiB. Tile count and coordinates are
checked before loading. History uses upstream's 32-state / 64 MiB budget. The
unused command journal and Fade/scripting side state are cleared after dispatch.
These constrain supported workloads, **not peak process RSS**: codecs,
compositor float buffers, snapshots and undo retain additional allocations.
Panic catching cannot recover allocation aborts, stack overflow, or process
termination. This is not a security isolation boundary for hostile files.

There is no filesystem path argument and no temporary image file. The API does
not make import/render/edit/save/export network requests. Thread-pool sizing and
mobile memory-pressure behavior remain platform integration work.

## Verification and scoped toolchain

Host verified: macOS arm64, `rustc 1.95.0 (59807616e 2026-04-14)` and Cargo 1.95.0.
Homebrew Rust 1.93.1 remains unchanged. The official toolchain was installed under
scratch; no global default or shell profile was changed. Reproduce installation:

```sh
# Optional isolated installation, from the repository root on macOS arm64.
export SENKO_IMAGES_RUST_ROOT="$PWD/deps/.cache/images-rust"
mkdir -p "$SENKO_IMAGES_RUST_ROOT"
curl --fail --location \
  https://static.rust-lang.org/rustup/dist/aarch64-apple-darwin/rustup-init \
  -o "$SENKO_IMAGES_RUST_ROOT/rustup-init"
chmod +x "$SENKO_IMAGES_RUST_ROOT/rustup-init"
CARGO_HOME="$SENKO_IMAGES_RUST_ROOT/cargo" \
RUSTUP_HOME="$SENKO_IMAGES_RUST_ROOT/rustup" \
"$SENKO_IMAGES_RUST_ROOT/rustup-init" \
  -y --no-modify-path --profile minimal --default-toolchain 1.95.0 \
  --component rustfmt --component clippy
```

From the repository root, run `scripts/tests/test_images_engine.sh`. It uses the
caller's Rust installation unless `SENKO_IMAGES_RUST_ROOT` selects an isolated
installation. With rustup it selects 1.95.0 for this command only. Cargo's package
minimum-version check rejects older standalone compilers. Set `CARGO_TARGET_DIR`
to override the ignored default `deps/.cache/images-target`. Equivalent checks:

```sh
export RUSTUP_TOOLCHAIN=1.95.0
export CARGO_TARGET_DIR="$PWD/deps/.cache/images-target"
export CARGO_BUILD_JOBS=4
export RAYON_NUM_THREADS=4
unset CRAFT_FONTS_DIR
cargo test --locked --manifest-path src/shared/core/images/engine/Cargo.toml
cargo fmt --check --manifest-path src/shared/core/images/engine/Cargo.toml
cargo clippy --locked --no-deps --all-targets \
  --manifest-path src/shared/core/images/engine/Cargo.toml -- -D warnings
CARGO_NET_OFFLINE=true cargo test --locked \
  --manifest-path src/shared/core/images/engine/Cargo.toml
```

The script checks for at least 15 GiB free before building. Dev debug information
and incremental builds are disabled in this crate to keep artifacts small. Only
this adapter and its dependency graph are built, never the upstream workspace.

RED, 2026-10-11: wrote integration tests while `src/lib.rs` contained only a
comment. After correcting a test's upstream size-field names, the locked test
command exited 101 with E0432, unresolved `ImageSession`, `Operation`, `Error`.
The four original tests preceded implementation. The first implementation run
had 2 pass / 2 fail: unknown fields on a unit enum variant were being accepted,
and the PNG oracle expected RGBA from an opaque RGB export. Explicit JSON key
validation fixed the former; normalizing the independent PNG decoder to RGBA
fixed the oracle. Four further boundary/rotation/transparency tests were added.

GREEN: the first **8 integration tests passed**; independent review then identified
partial-edge pixels outside the canvas and auxiliary guide geometry that could
make successful edits unsaveable. Two regression tests failed on the original
adapter (8 passed / 2 failed), then passed after rejecting those native inputs.
Final parent verification: **10 integration tests passed**, 0 failed/ignored; no
unit tests or doctests. Formatting and adapter Clippy with warnings denied passed.
The complete harness also passed with `CARGO_NET_OFFLINE=true`. Fixtures are tiny,
generated primary-color PNGs; no private photos or external image fixtures.
Tests:

- `native_roundtrip_undo_redo_and_exact_png`
- `flips_and_nearest_resize_change_real_pixels`
- `rejected_commands_leave_pixels_history_and_revision_unchanged`
- `invalid_imports_are_rejected`
- `remaining_rotations_and_json_dispatch`
- `transparency_survives_native_and_png`
- `oversized_png_and_native_manifests_rejected_before_rendering`
- `stale_json_and_history_branching`
- `native_edge_pixels_outside_canvas_are_rejected`
- `native_auxiliary_geometry_that_can_overflow_is_rejected`

Native roundtrip tests drop the original session, open bytes in a new session,
then export/decode PNG and compare exact dimensions and pixels. The reopened
project is edited again. This proves editable native serialization rather than
saving a flattened preview under a `.pcraft` extension. Local execution logs:
`/Users/jarvis/.hermes/cache/scratch/senko-images-red.log` and
`/Users/jarvis/.hermes/cache/scratch/senko-images-verification.log`.

## Dependency and license audit

Direct dependencies were inspected in the pinned source and locked Cargo
metadata. All use MIT OR Apache-2.0 (equivalent spelling/order in metadata).

| Direct dependency | Purpose | Portability/scope concern |
|---|---|---|
| `photocraft-engine` 0.7.0 | owned Session and command execution | unavoidably includes text, codecs, Wasm plug-in runtime and desktop-capable commands; wrapper exposes only its allowlist |
| `photocraft-io` 0.7.0 | real PNG import/export | broad codec/SVG dependency graph, larger than this API's format scope |
| `photocraft-compose` 0.7.0 | CPU pixel rendering | Rayon and float-buffer memory cost |
| `photocraft-format` 0.7.0 | native in-memory ZIP serialization | zstd decode, native atomic-file support compiled transitively but not called |
| `serde` 1.x | strict operation deserialization | derive proc macros at build time |
| `serde_json` 1.x | command values and bounded manifest preflight | upstream also enables unbounded-depth capability; adapter does not disable recursion limits |
| `thiserror` 2.x | typed adapter errors | proc macros at build time |
| `png` 0.18.x | bounded header preflight and independent test oracle | actual document pixels still imported/exported by PhotoCraft IO |

Every crate Images links, with its exact version, license and source, is listed in
[../licenses/DEPENDENCIES.md](../licenses/DEPENDENCIES.md), generated with the rest of
`senko-core` by `src/shared/core/scripts/licenses.py`. The resolved graph has no egui, eframe,
winit, PhotoCraft UI, automation or GPU crate.

Upstream's MIT/Apache licensing and its `NOTICE` ship verbatim, read from the pinned checkout, in
the one license file each app bundles, `senko-core-licenses.txt`. No trademarked ArtCraft
logos/wordmarks or icon assets were copied into this scope. PhotoCraft's place in the core is
recorded in [../licenses/UPSTREAM-ATTRIBUTION.md](../licenses/UPSTREAM-ATTRIBUTION.md).

The unavoidable upstream text crate embeds Inter and JetBrains Mono fonts (SIL OFL 1.1, deflated
by its build script), plus the SCOWL dictionary. The generator detects both and ships their texts.
The upstream CMS includes an original synthetic CMYK ICC profile attributed CC0-1.0. Optional
`CRAFT_FONTS_DIR` is unset by `scripts/env.sh`, and `senko-core` refuses to build with it set.

Transitive crates add BSD-2-Clause, Zlib, Unicode-3.0 and IJG terms to MIT/Apache. `jpeg-encoder`
requires IJG attribution: its IJG terms and the required statement ship with it. Crates whose
published archives omit their license text (wasmi, wasmparser, zune, alloc-stdlib,
pulp-wasm-simd-flag) use originals committed in `../licenses/native/`, pinned by hash to their
upstream commits. `scripts/tests/test_senko_core_licenses.sh` fails on a license outside the
allowlist, a missing text, or an unlisted embedded font or data file. It is not a vulnerability
audit.

Rust **1.95** is required; upstream's declared minimum was not lowered. Only
macOS arm64 host tests have run. iOS/Android targets, linker requirements, Rust
standard-library targets, system-font discovery, thread pools, memory budgets,
app sandbox behavior and binary size are unverified. The upstream engine brings
code for plug-ins, files and other formats even though it cannot be dispatched
through this wrapper. A later bridge must implement explicit session identity,
owned-buffer release, panic boundaries, permissions and worker scheduling, and
prove native builds before mobile support can be advertised.

The iOS build helper defaults to optimized release artifacts. Set
`SENKO_IMAGES_PROFILE=debug` only when explicitly building or reusing a debug
archive. The mobile harness stages executables in the selected simulator data
folder so external build-cache volumes cannot stall its loader.
