. "$ROOT/src/shared/core/scripts/env.sh"
export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-4}"
case "$RAYON_NUM_THREADS" in [1-4]) ;; *) echo "Rayon threads must be 1..4" >&2; exit 1;; esac
sh "$ROOT/deps/prepare_gridcraft_patched.sh"
sh "$ROOT/deps/prepare_wordcraft_patched.sh"
