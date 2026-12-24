# Senko Presentations

DeckCraft integration in the existing `senko-core` shared library. Source pin:
`99f845c691382f9d6e38d224cd19b617ac49096d` (0.20.0). Full desktop parity is the
acceptance target. The native implementation is delivered; exhaustive runtime parity certification remains open.

- `engine`: safe Rust session adapter over the actual DeckCraft model, command
  registry, raster renderer and native/PPTX/PDF/outline I/O. No desktop egui.
- `bridge`: `sd_call` with opaque handles, bounded owned buffers and
  revision-checked prepare/persist/commit. Native calls borrow their inputs while a dedicated 16 MiB-stack Rust worker executes, avoiding small GCD/JVM thread-stack overflows. Header/module in `../include`.
- `parity`: 268 source-backed baseline rows and explicit completion requirements.
- `../licenses`: the combined core notices, including DeckCraft attribution and fallback font texts, bundled identically in both apps.
- iOS: `src/ios/Decks`, serial actor, SwiftUI library/editor, native Files/share.
- Android: `com.usesenko.app.decks`, retained serial owner, Compose library/editor,
  JNI shim, system document picker/share and actual folding-feature coordinates.

The native library/editor supports local projects, rich Unicode text and table cells,
254 224 typed forms for  upstream operations, canvas tools, clipboard, fonts, master/layout
editing, charts, review, media playback, presenter/external audience surfaces, export and
printing, and assistant offloads. Touch layouts cover phones, tablets and folding windows.
The model, codecs, animation and I/O run in the shared library offline on device.
See `docs/plans/2026-10-12-deckcraft-presentations.md` for the source pin, touch map,
completed evidence and the remaining release-certification gates.

## Command checks

The pinned engine reads command parameters leniently: a value it cannot use is dropped and the
command carries on with a default or with the selection. `engine/src/admit.rs` checks every edit
first, so the assistant and the editor get an error that says what to send instead. It refuses
object ids that are not on the slide, numbers the engine would ignore, words outside a parameter's
choices, colors it cannot read, indexes past the end and bytes that are not a picture. It also
selects the objects a text formatting command names (the engine only formats the selection), and
formats one table cell when `cell` is given. A batch that fails says which edit stopped it.

The editors send the same commands, so a check must not refuse what they send.
`engine/src/host_commands.rs` replays every catalog form, every gallery tile and the commands
written out in Swift and Kotlin, from each kind of selection, with and without the checks; add a
command there when an editor starts sending a new one. Three rules come from it. A picture, media
or ungroup command that names an object of the wrong kind is refused, but sent for the selection it
stays the quiet no-op the engine makes of it. `transition.set` replaces an option left over from
another transition with the new transition's own. `show.setup` with one end of the range keeps the
other end where it is.

## Validation

Use the project's scoped Rust 1.95.0 toolchain. Prepare GridCraft first because
all engines share one locked workspace. After `cargo fetch --locked`, this suite
runs its dependencies offline:

```sh
sh scripts/tests/test_deckcraft.sh
```

The suite runs the engine's workflow tests, its command checks (`engine/tests/command_contract.rs`),
the editors' commands (`engine/src/host_commands.rs`), the large-presentation regression test (`engine/tests/complex_deck.rs`) and the bridge tests, then
fmt, Clippy, the actual C ABI against `libsenko_core.a`, and the deterministic dependency notice check.
Two very large cases in `complex_deck.rs` are `#[ignore]`d for their running time; run them with
`cargo test -p senko-decks-engine --test complex_deck -- --ignored`. The broader
`scripts/tests/test_senko_core_rust.sh` includes Decks as workspace members.

`deps/build_senko_core_{ios,android}.sh` builds all default engines together;
Decks adds `sd_call` and `NativeDecks.call` to the same archive/JNI library. Device
coverage includes `DeckNativeTest` under Android instrumentation. Fold layout
geometry has a pure JVM test. Neither test is a substitute for real posture QA.

A separate iOS QA bundle builds the unchanged production presentation screen and
worker using Senko's actual palette, without replacing the user's Senko install:

```sh
sh scripts/probes/deckcraft/build_ios.sh
```

It is an editor integration harness, not a full Senko app build. Its dedicated
phone/iPad simulators and exported images live outside the tracked app resources.
Both full apps build. The QA probes exercise project isolation, assistant revisions,
shared undo/redo, Unicode editing, native/PPTX/PDF exports, property prefills and presenter
return through the production models. Physical hinges, connected displays, audio routes,
screen readers and exhaustive native variants still need runtime certification.
