# shellcheck shell=sh
# Sourced after the caller sets DEFAULT_PROFILE. Keep Cargo's profile and output
# directory together; dev is the only supported profile whose directory differs.
CORE_PROFILE="${SENKO_CORE_PROFILE:-$DEFAULT_PROFILE}"
case "$CORE_PROFILE" in
    release|fast) PROFILE_DIR="$CORE_PROFILE" ;;
    dev) PROFILE_DIR=debug ;;
    *) echo "SENKO_CORE_PROFILE must be release, fast or dev" >&2; exit 1 ;;
esac
