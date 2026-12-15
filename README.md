<p align="center">
  <img src=".github/readme/senko-cat.png" width="120" alt="Senko's cat">
</p>

<h1 align="center">senko-core</h1>

The shared core of [Senko](https://github.com/ajamaica/senko-apps), a personal
AI computer for iOS and Android. It holds the Rust engines behind Docs, Sheets,
Slides, Photos, Videos and Code, Senko's Linux runtime, and the guest files,
cards, prompts and test cases both apps share.

<p>
  <img src=".github/readme/office.jpg" width="250" alt="A budget sheet, a Docs travel guide and a photo being edited in Senko">
  <img src=".github/readme/voice-video.jpg" width="250" alt="Live translation and a video timeline editor in Senko">
</p>

## What's inside

| Path | What it is |
|---|---|
| `core/` | The Rust workspace that builds `libsenko_core`, linked into the iOS app and wrapped for Android. See [core/README.md](core/README.md). |
| `core/runtime/` | Senko's Linux runtime: a Rust AArch64 userspace interpreter that runs Alpine binaries on both phones. It replaced iSH and PRoot. |
| `core/sheets`, `core/docs`, `core/decks`, `core/images`, `core/videos` | Sheets, Docs, Slides, Photos and Videos, built on pinned GridCraft, WordCraft, DeckCraft, PhotoCraft and FilmCraft, with mobile limits and one C ABI each. |
| `core/code/` | Senko Code: buffers, undo, syntax, project tree and search. |
| `default_mount/` | Files the Linux guest starts with, including the `senko-open` and `senko-mcp-cli` commands. |
| `blocks/` | The rich cards a reply can show (maps, charts, weather, checklists and more), with one contract both apps follow. |
| `integrations/` | The catalog of connected services (GitHub, Notion, Linear and others). |
| `sheets/`, `docs/`, `decks/`, `images/`, `videos/`, `code/`, `browser/` | What both apps share for each app: agent prompts, UI ids, test cases and fixtures. |
| `style/` | The shared Senko Style tokens. |

## Building

senko-core is built as the `src/shared` submodule of
[senko-apps](https://github.com/ajamaica/senko-apps). Follow that repository's
`BUILDING.md`. Some build scripts expect the apps repository's `deps/` folder
next to this one.

## History

Senko began as a fork of [OpenMinis](https://github.com/OpenMinis/OpenMinis)
and has since been rewritten. The senko-apps README
[tells the story](https://github.com/ajamaica/senko-apps#history-a-rewrite-of-openminis).
The shared guest tools that came from OpenMinis were rewritten in that work.

## License

GNU General Public License v3, see [LICENSE](LICENSE). Bundled and linked
components keep their own licenses: see [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)
and `core/licenses/`.
