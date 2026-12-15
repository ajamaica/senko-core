# Model invocation options

Scope: the per-call options consumed by `senko-model-use`: explicit raw
passthrough, standard chat extras, implicit image extras, image generation
settings, Gemini generation settings, and endpoint selection. Provider lookup,
message/media loading, HTTP execution, credentials, cancellation, and filesystem
authorization remain native and are not part of this replacement.

## Behavioral specification

Decode an input object into one immutable options snapshot. Invalid input and
non-object input select defaults. Native JSON decoding remains at the boundary
to preserve Foundation and Android JSONObject accepted input syntax and scalar
representations. Opaque provider values cross Rust as raw JSON, preserving native numeric precision
and nested data without recursive value conversion. Shared Rust owns field precedence, validation, defaults,
reserved-key filtering, warnings, and generation-config projection.

- A `passthrough` object activates raw mode even when empty. Defaults are POST,
  merge, empty body/headers, and no endpoint. Supported methods: GET, POST, PUT,
  DELETE, PATCH (case insensitive, no trimming). Body mode accepts merge/replace.
- Raw body must be an object; headers must be an object of strings. Invalid
  members emit the existing caller-visible warnings and are omitted. Raw endpoint
  must be a nonempty trimmed string. Wrongly typed passthrough and envelope-like
  misspellings warn without activating raw mode.
- Standard chat uses only explicit `extra_body` and `extra_headers`. Image mode
  combines unreserved top-level keys with explicit extra_body (explicit wins).
  Legacy endpoint_path belongs only to image extras. Preserve arbitrary nested
  values and JSON null inside bodies. Warning text is a caller-visible contract;
  order among object members is unspecified, but validation phases retain order.
- Image n defaults to 1 and is clamped to at least 1. Top-level n/size/quality
  override generation_config n or number_of_images, size or image_size, quality.
  A nonempty top-level prompt overrides the message-derived prompt.
- Endpoint precedence: image_endpoint, endpoint, generation_config.image_endpoint.
  Symbolic aliases map to auto, images_generations, chat_completions. A trimmed
  absolute path from the first two keys is the custom endpoint. iOS still maps
  a host-prefixed path back to a guest path with its native runtime adapter.
- iOS Gemini generation_config moves image aliases into imageConfig and preserves
  other keys. Explicit camelCase aliases win a duplicate snake_case alias, making
  an old dictionary-iteration ambiguity deterministic. This does not enable a
  generation_config path on Android that was previously unsupported.

## Compatibility boundary

The platforms have established differences. Retain them rather than silently
changing existing calls: iOS reports explicit null option fields as invalid;
Android treats null option fields as absent (null header values still warn).
iOS casts string fields strictly and accepts empty size/quality overrides.
Android uses JSONObject scalar coercions and ignores empty string overrides.
iOS numeric casts and Android optInt conversions are supplied as native facts;
Rust chooses precedence and applies the count bound. These native facts do not
select routes, merge bodies, or generate warnings.

## Implementation and provenance

The replacement is designed around a decoded snapshot and reusable validators,
not a translation of either native function collection. The implementer inspected
the previous code to establish behavior; this is not a clean-room claim.
History and similarity measurements are supporting evidence only.

Primary references:
- JSON values and object semantics: https://www.rfc-editor.org/rfc/rfc8259
- Native coercions: https://developer.android.com/reference/org/json/JSONObject
- Native decoding: https://developer.apple.com/documentation/foundation/jsonserialization
- C/JNI byte arrays: https://docs.oracle.com/en/java/javase/17/docs/specs/jni/functions.html

License follows the workspace declaration (proprietary). The component uses
the workspace's existing serde/serde_json versions. No SPM/Gradle/native
third-party addition is intended. The `raw_value` feature retains opaque JSON payloads without numeric coercion.
No third-party Cargo.lock version/checksum changes, SPM changes, Gradle dependency
changes, or bundled third-party native additions are introduced.

## Validation (2026-10-21)

- `scripts/tests/test_model_options.sh`: eight Rust contract/ABI tests, Clippy,
  and 617 synthetic request cases through the production Swift and Kotlin/JNI
  adapters. The harness exercises their typed accessors as used by the callers.
- `scripts/tests/model-options/mobile.py`: the same corpus runs on iOS 27.0
  (Xcode 27.1) and Android API 35 arm64. Historical decoder snapshots are obtained
  from `5b18c600` into temporary build files and executed on each matching runtime.
  This includes native null/numeric/string coercions, malformed input, field
  precedence, warning text, methods, endpoints, arbitrary nested extras, and
  integer precision. Warning order among object members is not compared.
- Independently authored Rust assertions verify body separation/precedence,
  state isolation, raw mode activation, invalid types, platform null differences,
  deterministic alias collisions, 256 nested payload levels, 39-digit numbers,
  1,024 malformed byte sequences, and repeated C buffer ownership/release.
- 40 license tests and the four-target inventory check pass. The linked inventory
  has 17 own crates and 469 third-party crates/273 bundled notice texts (counts
  since Senko Code's clone; model-options adds no crate).
  serde 1.0.229 and serde_json 1.0.154 retain their MIT/Apache-2.0 choices and
  existing transitive notices. `raw_value` adds no package.
- Full Android `:app:compileDebugKotlin` passes, including the default-feature
  optimized Rust library, all JNI shims and their exact export allowlist.
- Repository checks: 14 architecture/OOXML policy tests, OOXML boundary scan,
  project plist validation, and whitespace checks. The full Swift bridge parses;
  the production adapter compiles and executes on the simulator. This does not
  claim a full iOS app build, UI suite, or release IPA/APK validation.

The differential decoders are test oracles only, not code included in either app.
The historical iOS host-path conversion is replaced by an identity in this
isolated parser oracle; the production owner still applies its existing
`toLinuxPath` authorization/runtime path integration. Live HTTP/model calls and
provider credentials are outside these tests.

## Remaining work

- Rust: consolidate model selection, provider-independent message decoding,
  invocation planning, and tool orchestration in later scoped components.
- iOS: inherited provider execution, media conversion/storage, and other native
  offload code remain. The user-excluded ContentView.swift is unchanged.
- Android: inherited provider routing, media/file integration, and other native
  offload code remain.
- Project-wide: attribution/provenance and dependency licensing review remain
  incomplete. This component does not establish MIT release readiness.


## Attribution and similarity evidence

Against main `5b18c600`, consistent plain `git blame -c` production-source
accounting decreases from 244,410 / 606,493 (40.2989%) to 243,681 / 606,308
(40.1910%): **729 fewer inherited-attributed lines**, with the denominator
shrinking by 185 lines. The changed production scope with `-c -w -M -C` falls
from 3,787 to 3,057 inherited-attributed lines (730 fewer). Author set: Open Minis,
ethan, Ethan, Ethan Wang. The source metric excludes dedicated tests/fixtures,
translation resources, and build manifests; inline production tests remain.

An exact trimmed-line comparison of the new Rust resolver with the previous two
native owner files finds four single-line matches and no longer block after
blank/delimiter-only lines are excluded. This is especially weak evidence across
languages and does not detect algorithmic derivation. Required option names,
warning messages, and observable precedence are retained intentionally. Neither
this check nor changed Git authorship proves independent provenance or licensing.
