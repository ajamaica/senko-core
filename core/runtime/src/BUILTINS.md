# Built-in native commands

A built-in is a small command implemented in host Rust inside the runtime (see
`builtins.rs` and the driver in `native.rs`). When a guest `exec`s its stub path,
the runtime replaces the guest process and services the command itself, reading
guest standard input and writing guest standard output/stderr through the
inherited descriptors. Pipes, redirection and exit status behave as for any
process. Because the work runs as native code, it never passes through the
interpreter, so it is dramatically faster than the equivalent guest binary on
CPU-heavy input. This is the mechanism behind the native-command strategy.

Built-ins work identically through the CLI (`senko-run`) and both mobile
embedders with no platform code: the runtime registers their stubs at setup and
drives them in its own run loop. Only streaming, non-interactive commands belong
here — a command must take arguments and standard input and produce output and an
exit status in one shot.

## `senko-hash`

Streams standard input through a hash and prints `<hex>  -`, matching coreutils
`sha256sum`/`sha512sum` so it is a drop-in for pipelines and `$(...)` captures.

```sh
printf abc | senko-hash              # sha256 (default)
senko-hash sha512 < bigfile          # sha512
```

- Algorithms: `sha256` (default) and `sha512`. `sha1`, `md5` and `base64` are
  deferred (they would add dependencies); an unsupported name exits 2 with a
  message naming the supported set.
- Input is standard input only; a file argument is not accepted (`senko-hash <
  file`). This keeps the command streaming and its surface small.
- The digest is updated per 64 KiB chunk, so input of any size costs constant
  memory. Output is a single line, identical to coreutils including the `  -`
  filename for standard input.

Measured on the `fast` CLI build over 8 MiB (`sha256`): reading an 8 MiB file and
hashing it costs about 0.18 M guest instructions versus about 425 M for busybox
`sha256sum` (~45× faster wall-clock), because the hashing itself leaves the
interpreter. Through a pipe the interpreted producer (`head`/`cat`) dominates, so
the end-to-end win is about 2×; prefer `senko-hash < file` when the input is a
file. See `bench/cases.json` (`senko-hash-file-8m`, `senko-hash-pipe-8m`,
`sha256sum-file-8m`).

## Adding another built-in

1. Implement it in `builtins.rs` as a streaming command: parse argv, accept
   `update(&[u8])` chunks of standard input, and produce output bytes on finish.
   Add it to the `Builtin` enum and the `COMMANDS` stub-path list.
2. Keep the pure logic unit-tested there against known vectors or the tool it
   replaces.
3. Add an Alpine acceptance case in `tests/check_alpine.py` that compares the
   built-in to the guest tool on the pinned rootfs, and a `bench/cases.json`
   case in a new or existing group proving the speedup.
4. If the model should prefer it, add one soft line to the agent prompt
   (`AgentPrompt.swift` and the Android twin).
