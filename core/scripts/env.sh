# Sourced by the senko-core build and test scripts. The caller sets ROOT (the repository root).
# Reuse the repo-owned compiler prepared by Images CI for every engine.
# Explicit caller homes always win; the old root name remains a CI compatibility alias.
if [ -z "${SENKO_IMAGES_RUST_ROOT:-}" ] && [ -x "$ROOT/build/photocraft-rust/cargo/bin/rustup" ]; then
    export SENKO_IMAGES_RUST_ROOT="$ROOT/build/photocraft-rust"
fi
if [ -n "${SENKO_IMAGES_RUST_ROOT:-}" ]; then
    export CARGO_HOME="${CARGO_HOME:-$SENKO_IMAGES_RUST_ROOT/cargo}"
    export RUSTUP_HOME="${RUSTUP_HOME:-$SENKO_IMAGES_RUST_ROOT/rustup}"
fi
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export PATH="$CARGO_HOME/bin:$PATH"
export RUSTUP_TOOLCHAIN=1.95.0
# Local builds share one target directory and one cache of built archives, both in the main
# checkout, so a new worktree doesn't compile the core again. CI (CI is set) and
# SENKO_CORE_SHARED=0 keep both in this checkout. An explicit CARGO_TARGET_DIR always wins.
SENKO_CORE_HOME="$ROOT"
if [ -z "${CI:-}" ] && [ "${SENKO_CORE_SHARED:-1}" != 0 ]; then
    COMMON=$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
    CORE_MAIN=
    case "$COMMON" in
        */.git) CORE_MAIN="${COMMON%/.git}" ;;
        */.git/modules/*)
            # The main checkout is a submodule of another repository: its git directory is
            # outside it and records where it is (core.worktree, relative to that directory).
            CORE_MAIN=$(git config --file "$COMMON/config" core.worktree 2>/dev/null || true)
            case "$CORE_MAIN" in
                ''|/*) ;;
                *) CORE_MAIN=$(CDPATH= cd -- "$COMMON/$CORE_MAIN" 2>/dev/null && pwd) || CORE_MAIN= ;;
            esac ;;
    esac
    if [ -n "$CORE_MAIN" ] && [ -d "$CORE_MAIN/deps" ]; then SENKO_CORE_HOME="$CORE_MAIN"; fi
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$SENKO_CORE_HOME/deps/.cache/core-target}"
SENKO_CORE_PREBUILT="${SENKO_CORE_PREBUILT:-$SENKO_CORE_HOME/deps/.cache/core-prebuilt}"
# 1 to 4 jobs: fat-LTO rustc processes are large. Above 4 is capped at 4; below 1 is an error.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
case "$CARGO_BUILD_JOBS" in
    ''|*[!0-9]*) echo "CARGO_BUILD_JOBS must be a whole number from 1 to 4, not '$CARGO_BUILD_JOBS'" >&2; exit 1 ;;
esac
[ "$CARGO_BUILD_JOBS" -ge 1 ] || { echo "CARGO_BUILD_JOBS must be at least 1, not $CARGO_BUILD_JOBS" >&2; exit 1; }
if [ "$CARGO_BUILD_JOBS" -gt 4 ]; then
    echo "CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS is above 4; using 4" >&2
    export CARGO_BUILD_JOBS=4
fi
# GridCraft and WordCraft embed craft-fonts (CJK) when this is set. Never in Senko builds.
unset CRAFT_FONTS_DIR
# WordCraft's proofing crate embeds a craft-i18n checkout's dictionaries and hyphenation patterns
# when these are set. Never in Senko builds either.
unset CRAFT_I18N_DIR CRAFT_I18N_REQUIRED CRAFT_PROOF_EMBED
mkdir -p "$CARGO_TARGET_DIR"
# SENKO_SKIP_DISK_GUARD=1 skips this check (for example when the build is known to be cached).
if [ "${SENKO_SKIP_DISK_GUARD:-0}" != 1 ]; then
    FREE_KB=$(df -Pk "$CARGO_TARGET_DIR" | awk 'NR==2 {print $4}')
    [ "$FREE_KB" -ge 6291456 ] \
        || { echo "Need at least 6 GiB free for the Rust build (SENKO_SKIP_DISK_GUARD=1 skips this check)" >&2; exit 1; }
fi
MANIFEST="$ROOT/src/shared/core/Cargo.toml"

# One script at a time per target directory, outside CI: worktrees share it, and a second
# build would replace the archive the first is still checking and installing. The lock is a
# directory holding its holder's pid and is released when the calling script exits; a lock
# whose holder is gone is taken over. Scripts started by the holder inherit it.
if [ -z "${CI:-}" ] && [ "${SENKO_CORE_LOCK_HELD:-}" != "$CARGO_TARGET_DIR" ]; then
    SENKO_CORE_LOCK="$CARGO_TARGET_DIR/.senko-build.lock"
    CORE_WAITED=0
    while ! mkdir "$SENKO_CORE_LOCK" 2>/dev/null; do
        CORE_HOLDER=$(cat "$SENKO_CORE_LOCK/pid" 2>/dev/null || true)
        CORE_STALE=0
        if [ -n "$CORE_HOLDER" ]; then
            kill -0 "$CORE_HOLDER" 2>/dev/null || CORE_STALE=1
        elif [ -n "$(find "$SENKO_CORE_LOCK" -maxdepth 0 -mmin +1 2>/dev/null)" ]; then
            CORE_STALE=1
        fi
        # The rename is atomic, so one waiter moves a stale lock; a lock another waiter has
        # taken in between (another pid) is put back.
        if [ "$CORE_STALE" = 1 ] && mv "$SENKO_CORE_LOCK" "$SENKO_CORE_LOCK.stale.$$" 2>/dev/null; then
            if [ "$(cat "$SENKO_CORE_LOCK.stale.$$/pid" 2>/dev/null || true)" = "$CORE_HOLDER" ]; then
                rm -rf "$SENKO_CORE_LOCK.stale.$$"
            else
                mv "$SENKO_CORE_LOCK.stale.$$" "$SENKO_CORE_LOCK" 2>/dev/null || rm -rf "$SENKO_CORE_LOCK.stale.$$"
            fi
            continue
        fi
        if [ $((CORE_WAITED % 60)) -eq 0 ]; then
            echo "Waiting for another senko-core build (pid ${CORE_HOLDER:-unknown}) in $CARGO_TARGET_DIR" >&2
        fi
        sleep 2
        CORE_WAITED=$((CORE_WAITED + 2))
    done
    echo "$$" > "$SENKO_CORE_LOCK/pid"
    export SENKO_CORE_LOCK_HELD="$CARGO_TARGET_DIR"
    trap 'rm -rf "$SENKO_CORE_LOCK"' EXIT
    trap 'exit 130' INT TERM
fi

# The cache of built archives (fast profile, outside CI). A key names the Rust sources as they
# are on disk, the target and what the caller passes about its toolchain; a worktree whose
# key is already built takes that archive and skips the compile.
core_sum() { if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi; }
# core_prebuilt_key <target> [toolchain facts...]: prints the key, or nothing when the cache is off.
core_prebuilt_key() {
    [ -z "${CI:-}" ] && [ "${SENKO_CORE_SHARED:-1}" != 0 ] && [ "$CORE_PROFILE" = fast ] || return 0
    [ "$(git -C "$ROOT" rev-parse --show-toplevel 2>/dev/null || true)" = "$ROOT" ] || return 0
    CORE_SOURCES=$(cd "$ROOT" && git ls-files -co --exclude-standard -z -- src/shared/core | xargs -0 shasum -a 256 2>/dev/null | core_sum | cut -c1-64)
    CORE_KEY=$( { printf '%s\n' "$CORE_SOURCES" "$RUSTUP_TOOLCHAIN" "${RUSTFLAGS:-}" "${CARGO_ENCODED_RUSTFLAGS:-}" "$@"; env | grep '^CARGO_PROFILE_' | sort; } | core_sum | cut -c1-20)
    echo "$1-$CORE_KEY"
}
# core_prebuilt_find <key>: prints the cached archive's path, or nothing.
core_prebuilt_find() {
    [ -n "$1" ] && [ -f "$SENKO_CORE_PREBUILT/$1/libsenko_core.a" ] || return 0
    touch "$SENKO_CORE_PREBUILT/$1"
    echo "$SENKO_CORE_PREBUILT/$1/libsenko_core.a"
}
# core_prebuilt_store <key> <archive>: keeps the archive and drops all but the 8 newest.
core_prebuilt_store() {
    [ -n "$1" ] || return 0
    mkdir -p "$SENKO_CORE_PREBUILT/.tmp.$$"
    core_copy "$2" "$SENKO_CORE_PREBUILT/.tmp.$$/libsenko_core.a"
    rm -rf "$SENKO_CORE_PREBUILT/$1"
    mv "$SENKO_CORE_PREBUILT/.tmp.$$" "$SENKO_CORE_PREBUILT/$1"
    ls -1t "$SENKO_CORE_PREBUILT" | tail -n +9 | while read -r CORE_OLD; do rm -rf "$SENKO_CORE_PREBUILT/$CORE_OLD"; done
}
# A copy-on-write clone where the file system has one (APFS), so copies cost no disk.
core_copy() { cp -c "$1" "$2" 2>/dev/null || cp "$1" "$2"; }
