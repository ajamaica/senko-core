# Recorded benchmark baselines

Point-in-time medians, not live figures. Compare instruction counts across a code
change on one machine; compare seconds only within the same column. Both columns
below ran on an Apple-silicon Mac: the CLI is the shipping `fast` binary on a fresh
pinned Alpine rootfs; the simulator is the Debug app build (slower profile, app
overhead, and its own store, so `grep`/`find` touch different files). Real on-device
silicon numbers are still owed and will be added as a column via the RPC transport.

| Case | mac-local-fast (s) | sim-duo-debug (s) | Guest instructions (mac-local-fast) |
|---|---:|---:|---:|
| `baseline-true` | 0.01 | 0.03 | 0 M |
| `sh-loop-20k` | 2.26 | 2.93 | 305 M |
| `fork-exec-100` | 0.14 | 0.21 | 17 M |
| `pipeline-sort-50k` | 2.18 | 2.86 | 340 M |
| `grep-r-etc` | 1.52 | 1.10 | 243 M |
| `find-usr` | 0.16 | 0.05 | 12 M |
| `write-read-16m` | 0.19 | 0.27 | 35 M |
| `sha256-8m` | 3.76 | 5.17 | 763 M |
| `gzip-4m` | 6.00 | 8.00 | 969 M |
| `tar-etc` | 0.18 | 0.14 | 25 M |
| `python-startup` | 0.29 | not run | 39 M |
| `python-json-hash` | 5.78 | not run | 936 M |
| `python-sqlite-20k` | 1.55 | not run | 206 M |
| `python-regex-text` | 2.12 | not run | 351 M |
| `node-startup` | 0.74 | not run | 115 M |
| `node-loop-5m` | 10.60 | not run | 2,117 M |
| `node-json` | 5.64 | not run | 887 M |
| `node-crypto-8m` | 2.17 | not run | 382 M |

- **mac-local-fast**: cli on macOS (Apple silicon), 2026-11-09T03:46:10Z, repeat 3, e1872c00abce
- **sim-duo-debug**: rpc on iOS 27.1 simulator (Apple silicon host), 2026-11-09T03:47:53Z, repeat 3, {"app": null, "version": null, "build": null, "buildDate": "2026-11-07T20:20:14Z"}

Reading the numbers:

- **The interpreter costs 100–200 M guest instructions per hot second.** A plain ash
  loop of 20k iterations is ~2.3 s; 8 MiB of SHA-256 is ~3.8 s; a 5M-iteration JS loop
  under V8 is ~10.6 s. Process creation is cheap (100 fork+exec in 0.14 s) and
  syscall/I/O-bound cases are near-native (16 MiB write+read in 0.19 s, tar in 0.18 s).
- **This is why the native-command strategy targets CPU-hot, not I/O-bound, work**.
  The high-instruction rows — hashing, JSON, regex, codecs — are the ones a native command
  removes from the interpreter; the low-instruction rows would gain nothing.

## senko-hash built-in (`builtin-hash-mac-fast.json`)

The first native built-in command (`senko-hash`), measured on the `fast` CLI over
8 MiB, median of 3. Each file case creates the 8 MiB file with interpreted `head`
first, so both columns carry that cost; the difference is the hashing that
`senko-hash` moves off the interpreter.

| Case | Seconds | Guest instructions |
|---|---:|---:|
| `senko-hash-file-8m` | 2.01 | 337 M |
| `sha256sum-file-8m` (baseline it replaces) | 8.55 | 763 M |
| `senko-hash-pipe-8m` | 3.05 | 337 M |
| `sha256-8m` (busybox pipe baseline) | 5.01 | 763 M |

Reading an 8 MiB file and hashing it is **4.3× faster** (2.0 s vs 8.6 s), saving
the ~425 M instructions the interpreted hash would cost; the hashing itself leaves
the interpreter. Through a pipe the interpreted producer dominates, so the
end-to-end win is ~1.6×. Prefer `senko-hash < file` when the input is a file.
