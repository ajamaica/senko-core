# Skill archive contract and rewrite record

Scope: skill ZIP encoding/decoding shared by iOS and Android. Native adapters own
URLs/streams, filesystem enumeration, installation, and database metadata. This
component does not replace the runtime interpreter or other ZIP consumers.

## Observable contract

- Retain UTF-8 names, directory markers and file bytes. Preserve iOS central-directory
  order and Android local-record order, including archives where those differ.
- Read stored and deflated entries, including streaming data descriptors and ZIP64
  local size fields. Write stored archives for iOS sync and deflated Android exports.
- Accept ordinary comments and extra fields. Do not extract links or special files.
- Maximum 2,048 entries, 20 MiB archive bytes, 40 MiB expanded bytes. These are the
  existing iOS import limits and Android UI/expanded limits; enforce them at the
  shared boundary and on exports, so exports can be imported again.
- Reject absolute paths, backslashes, colons, NULs, dot/parent/empty components,
  duplicate names, and file/directory prefix conflicts. Preserve case distinctions
  in the codec; native filesystem policies remain separate.
- Validate end records, directory count/extent, local headers/names, payload bounds,
  sizes, and CRC before returning entries. Reject unsupported/encrypted methods.
- No document/metadata publication occurs on malformed input. Installation failure
  atomicity after successful decoding is a separate native-storage concern.

## Design sources and provenance

The replacement composes the pinned `zip` crate with bounded skill-specific
validation and the existing shared `senko-zip-envelope` end-record validator.
Swift and Kotlin only marshal the shared ABI. It is not a line-by-line port of the
previous Swift ZIP reader/writer or Android ZipInputStream/ZipOutputStream loops.
The implementer has inspected those implementations to establish behavior; this
is not a clean-room claim. Tests, review, Git history and similarity measurements
provide supporting evidence, not proof of independent provenance or relicensing.

Format authority: PKWARE APPNOTE 6.3.10, sections 4.3 and 4.4:
https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT
API authority: the source documentation of pinned zip 3.0.0 in Cargo's registry
(`read.rs`, `write.rs`), https://github.com/zip-rs/zip2.

## Dependency and licensing review

The workspace remains GPL-3.0-only; this change does not relicense it. The new
component inherits that existing declaration. Its third-party ZIP implementation
is pinned by Cargo.lock to zip 3.0.0 (MIT). Compression/checksum dependencies are
already in the workspace and bundled app notices. Their exact resolved inventory
and notice checks must be recorded with validation before completion.

No new SPM packages, Gradle artifacts, or bundled native libraries are required.
The existing libsenko_core contains the Rust component; the Android JNI shim and
Swift C-module declaration are project code. Android java.util.zip is retained
only as an independent test producer/consumer for this component.

MIT release readiness remains unproven until the remaining inherited code and all
Cargo, SPM, Gradle and bundled native dependency obligations are reviewed.

## Validation (2026-10-20)

- `scripts/tests/test_skill_archives.sh`: real Rust C ABI, Swift adapter, Kotlin/JNI
  adapter, Python ZIP readback, 27 existing Android reader/filesystem tests, and
  four isolated tests of the complete iOS SkillStore. The owner harness changes
  only initialization, temporary paths, clock, and the dirty-event sink.
- 46 independently generated archives cover stored/deflated payloads, signed and
  unsigned descriptors, ZIP64 local sizes, comments, UTF-8/binary data, empty files,
  differing directory/local order, bounds, CRC, overlapping records and unsafe paths.
- `scripts/tests/skill-archives/mobile.py`: the same corpus passes on an iOS 27.0
  simulator built with Xcode 27.1 and Android API 35 arm64 through the production
  JNI shim. The 27 Kotlin tests also pass on Android's runtime, not only the JVM.
- Swift reads all 50 bundled catalog archives. Before this replacement, three of
  the four owner tests fail (five assertions): corrupt local imports publish files,
  malformed sync archives publish metadata, and false-empty archives prune siblings.
- Rust unit/integration tests additionally exercise 2,048 random byte sequences,
  every truncated packet prefix, writer/count/size limits and C ABI ownership/error
  handling. `cargo clippy ... --all-targets -- -D warnings` passes.
- Repository gates: 14 policy tests, OOXML boundary scan, project plist validation,
  and whitespace checks. Full app UI test suites and release APK/IPA builds were
  not run for this component.

To run the host suite, set `JAVA_HOME` and `CARGO_TARGET_DIR` and execute the shell
script above. Kotlin 2.1.0 and JUnit 4.13.2 are read from the existing Gradle cache.
For mobile runs, source `src/shared/core/scripts/env.sh`, set `DEVELOPER_DIR` on
macOS, then run `mobile.py ios <simulator-id>` or `mobile.py android <serial>`.
Use disposable test devices; the harness does not access application containers.

## Resolved dependency review

The normal dependency subtree contains zip 3.0.0 (MIT), zlib-rs 0.6.8 (Zlib),
simd-adler32 0.3.10 (MIT), zopfli 0.8.4 (Apache-2.0), and the existing
MIT/Apache-2.0 choices for bumpalo, cfg-if, crc32fast, equivalent, flate2, hashbrown,
indexmap and log; memchr offers Unlicense or MIT. See the exact versions and
notices in `../core/licenses/DEPENDENCIES.md` and the bundled license texts.
No third-party Cargo.lock versions or checksums changed.

`licenses.py --check` and its 40 tests pass for all four mobile targets. The
inventory now has 14 project crates and the same 424 linked third-party crates;
the 246 bundled notice texts are unchanged. This checks the current project's
license policy, not whether the entire product can be released under MIT.

The SPM resolved manifest is unchanged; this code uses Foundation and an existing
Rust static library, with no package additions. Gradle dependency declarations and
lockfiles are unchanged; the new task builds host JNI for existing unit tests.
The Android SDK supplies stream/file APIs; no Java ZIP implementation is bundled
by this component. The native build scripts add the new project JNI shim to the
existing library and verify its exported symbol. No bundled third-party native
payload, font, or asset was added or changed.

## Remaining work

- Rust: archive validation/encoding is centralized. Shared installation planning
  and filesystem transaction coordination have not been moved into Rust.
- iOS: native SkillStore still owns metadata, enumeration, sibling writes and
  pruning. A write failure after successful ZIP validation can still leave a
  partial installation; that requires its own filesystem/database transaction work.
- Android: native SkillArchiveFiles/SkillRepository still own installation and
  metadata publication. Their failure atomicity also remains separate work.
- Project-wide: remaining inherited modules and the complete SPM, Gradle, Cargo and
  bundled native provenance/licensing audit are not complete. Attribution numbers
  cannot establish permission to relicense those components.

## Attribution evidence

Against main at `f21ca35b`, plain `git blame -c` reports 203 fewer lines assigned
to the inherited author set (Open Minis, ethan, Ethan, Ethan Wang). In the changed
production-file scope, `git blame -c -w -M -C` reports 227 fewer such lines. These
are author-attribution measurements; neither demonstrates legal independence.

Tracked production source under `src`, excluding dedicated test files and fixtures,
changes from 244,613 / 606,218 attributed lines (40.3507%) to 244,410 / 606,493
(40.2989%). The denominator grows by 275 lines for the shared validation and native
interfaces. The percentage decrease is therefore not solely removed inherited
code, and it does not measure MIT release readiness. Translation resources and
build manifests are outside this source-extension metric.

This component was selected for a documented format, existing cross-platform
fixtures, a pinned ZIP dependency already in the app, and an immediately reusable
Rust boundary. Larger agent/tool-orchestration modules remain; they were not
rewritten alongside this component.
