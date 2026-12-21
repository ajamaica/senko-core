# Runtime benchmarks

Wall-clock timings for the interpreter on fixed shell, I/O, Python and Node
workloads. The point is a number that can be checked into the tree and compared
across changes and devices, so claims about runtime speed stop living in memory
notes. These are not a Linux-compatibility suite (`compat/` and `tests/` are) and
not a performance *target*: the interpreter is far slower than native, and the
job here is to say how much, where, and whether a change moved it.

## What it measures

`cases.json` holds one `/bin/sh -c` command per case, grouped:

- **shell** — pure interpreter work and process creation (ash loop, 100 fork+exec,
  a sort pipeline, `grep -r`, `find`). The arithmetic cases sum 0 through 19,999
  in BusyBox awk and, when installed, Bash. Both should print 199990000.
- **io** — bytes through the file store and busybox codecs (16 MiB write+read,
  SHA-256 over 8 MiB, gzip, tar).
- **python** / **node** — startup and a few representative library workloads.
  Skipped automatically where the interpreter is not installed.

Each case runs `--repeat` times; the report keeps every sample and the median.
`baseline-true` is process+shell+store-open overhead to subtract from the rest.
Through the CLI transport each run also reports the exact count of guest
instructions interpreted (`senko-run --stats`), which is deterministic and does
not depend on the host's speed — the most stable number to compare across a
code change on one machine.

## Running it

Against the CLI on a host (needs an extracted ARM64 Alpine rootfs; a persistent
`--storage` dir is required for the python/node groups, which install with apk):

```sh
# One-time: extract the pinned rootfs and install the interpreters.
python3 - <<'PY'
import sys; sys.path.insert(0, "src/shared/core/runtime/tests")
from prepare_alpine import prepare
print(prepare("/tmp/senko-bench"))
PY
# ... then `apk add python3 nodejs` once into --storage with --network host.

python3 src/shared/core/runtime/bench/run.py \
  --label mac-m3-fast --runner deps/.cache/core-target/fast/senko-run \
  --rootfs /tmp/senko-bench/alpine-... --storage /tmp/senko-bench/store \
  --memory-mib 512 --rootfs-mib 512 --report /tmp/senko-bench/mac.json
```

Against a running Debug build on a simulator or a physical device, through the
debug RPC (`docs/debug-rpc/README.md`) — this is how device numbers are taken,
since the app, not this script, owns the interpreter there:

```sh
python3 tools/debug-rpc/senko_rpc.py --url http://127.0.0.1:8321 \
  --token-file /tmp/dev-token.json pair --plain       # device: iproxy first
python3 src/shared/core/runtime/bench/run.py \
  --label iphone-17-pro --rpc http://127.0.0.1:8321 \
  --token-file /tmp/dev-token.json --report results/iphone-17-pro.json
```

The RPC transport measures the command's own duration as the app reports it, so
device timings exclude pairing and transport. It carries no instruction count
(the app does not expose it).

## Reporting

`report.py` turns one or more report files into a Markdown table, one column per
label, plus the guest-instruction column from the first CLI report:

```sh
python3 src/shared/core/runtime/bench/report.py results/*.json
```

## Recorded baselines

`results/` holds committed baselines. Treat each as a point-in-time measurement
on the named machine and binary, not a live figure: re-run on the same machine to
compare a change, and compare instruction counts rather than seconds across
different hardware. Use the shipping `fast` profile (not `dev`) and run cases
sequentially; parallel runs inflate every timing several times over.
