# senko-core

The shared core of [Senko](https://github.com/ajamaica/senko-apps): the Rust
engines behind Docs, Sheets, Slides, Photos, Videos, Code and the Linux runtime,
plus the guest files, skills and editor assets both apps ship.

It is consumed by the iOS and Android apps as the `src/shared` submodule of
[senko-apps](https://github.com/ajamaica/senko-apps); build it from there (see
that repository's `BUILDING.md`). Some build scripts expect the apps
repository's `deps/` folder next to it.

## License

GNU General Public License v3, see [LICENSE](LICENSE). Bundled and linked
components keep their own licenses: see [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)
and `core/licenses/`.
