#!/bin/sh
# Contract tests for the guest profile and the MCP CLI wrapper.
# Spec: docs/cleanroom/ios/tail-browser-background.md (holes 34 to 36 and the
# guest script section). Each test is named after the hole or rule it pins.
#
#   sh test_guest_scripts.sh
#
# On the build machine it finds the scripts in the repository: both platforms'
# profiles, and the MCP wrapper in the shared folder. Inside a guest it tests
# /etc/profile.d/senko.sh
# and /usr/local/bin/senko-mcp-cli. Override with PROFILES="a b" and WRAPPERS="c d".
#
# Nothing is installed and nothing leaves the machine: the wrapper runs a copy
# whose folder points into a temporary directory, with stand-in python3 and apk.

set -u

here=$(cd "$(dirname "$0")" && pwd)
repo_src=$(cd "$here/../../../../../.." 2>/dev/null && pwd)

pick() {
    found=
    for candidate in "$@"; do
        [ -f "$candidate" ] && found="$found $candidate"
    done
    printf '%s' "$found"
}

if [ -z "${PROFILES:-}" ]; then
    PROFILES=$(pick "$repo_src/ios/default_mount/etc/profile.d/senko.sh" \
                    "$repo_src/android/app/src/main/assets/default_mount/etc/profile.d/senko.sh")
    [ -n "$PROFILES" ] || PROFILES=$(pick /etc/profile.d/senko.sh)
fi
if [ -z "${WRAPPERS:-}" ]; then
    WRAPPERS=$(pick "$here/../../bin/senko-mcp-cli")
    [ -n "$WRAPPERS" ] || WRAPPERS=$(pick /usr/local/bin/senko-mcp-cli)
fi
if [ -z "$PROFILES" ] || [ -z "$WRAPPERS" ]; then
    echo "test_guest_scripts: profile or wrapper not found" >&2
    exit 2
fi

sh_path=$(command -v sh) || exit 2
tmp=$(mktemp -d) || exit 2
trap 'rm -rf "$tmp"' EXIT
trap 'exit 2' HUP INT TERM

passed=0
failed=0

check() {
    # check <test name> <label> <expected> <actual>
    if [ "$3" = "$4" ]; then
        passed=$((passed + 1))
    else
        failed=$((failed + 1))
        printf 'FAIL %s (%s): expected [%s], got [%s]\n' "$1" "$2" "$3" "$4"
    fi
}

# Prints one exported variable after sourcing the profile in an empty environment.
profile_value() {
    env -i HOME=/home/tail PATH=/usr/bin:/bin "$sh_path" -c \
        '. "$1" >/dev/null 2>&1; eval "printf %s \"\${$2-<unset>}\""' tail "$1" "$2"
}

is_android() { case "$1" in *android*) return 0 ;; *) return 1 ;; esac; }
is_ios() { case "$1" in */ios/*) return 0 ;; *) return 1 ;; esac; }

# --- profile -----------------------------------------------------------------

for profile in $PROFILES; do
    label=$profile
    check test_profile_prompt "$label" '\u@senko:\w\$ ' "$(profile_value "$profile" PS1)"
    check test_profile_history_file "$label" /home/tail/.ash_history "$(profile_value "$profile" HISTFILE)"
    check test_profile_env_file "$label" /home/tail/.ashrc "$(profile_value "$profile" ENV)"
    check test_H34_history_size "$label" 1000 "$(profile_value "$profile" HISTSIZE)"
    out=$(env -i HOME=/home/tail PATH=/usr/bin:/bin "$sh_path" -c '. "$1"' tail "$profile" 2>&1)
    check test_profile_is_silent "$label" "" "$out"
    if is_android "$profile"; then
        check test_H35_pager "$label" less "$(profile_value "$profile" PAGER)"
        check test_android_browser "$label" /usr/local/bin/senko-open "$(profile_value "$profile" BROWSER)"
        check test_android_uv_link_mode "$label" symlink "$(profile_value "$profile" UV_LINK_MODE)"
    elif is_ios "$profile"; then
        check test_ios_sets_no_pager "$label" '<unset>' "$(profile_value "$profile" PAGER)"
        check test_ios_leaves_browser_to_the_host "$label" '<unset>' "$(profile_value "$profile" BROWSER)"
        check test_ios_sets_no_uv_link_mode "$label" '<unset>' "$(profile_value "$profile" UV_LINK_MODE)"
    else
        pager=$(profile_value "$profile" PAGER)
        [ "$pager" = '<unset>' ] || check test_H35_pager "$label" less "$pager"
    fi
done

# --- MCP wrapper ---------------------------------------------------------------

n=0
for wrapper in $WRAPPERS; do
    n=$((n + 1))
    label=$wrapper
    work=$tmp/w$n
    mkdir -p "$work/bin"
    sed "s#/var/senko/mcp-servers#$work/mcp-servers#g" "$wrapper" > "$work/senko-mcp-cli"
    # A python3 that has no httpx and, run as the CLI, prints its arguments.
    cat > "$work/bin/python3" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "-c" ]; then exit 1; fi
shift
printf 'cli:%s\n' "$*"
EOF
    cat > "$work/bin/apk" <<'EOF'
#!/bin/sh
printf 'apk:%s\n' "$*"
EOF
    chmod +x "$work/bin/python3" "$work/bin/apk"
    out=$(PATH="$work/bin:/usr/bin:/bin" "$sh_path" "$work/senko-mcp-cli" list --json 2>"$work/err")
    rc=$?
    check test_wrapper_runs_the_cli "$label" "cli:list --json" "$out"
    check test_wrapper_status "$label" 0 "$rc"
    check test_wrapper_stderr_is_empty "$label" "" "$(cat "$work/err")"
    log=$work/mcp-servers/mcp-cli.log
    check test_wrapper_creates_its_folder "$label" yes "$([ -d "$work/mcp-servers" ] && echo yes || echo no)"
    first=$(sed -n 1p "$log" 2>/dev/null)
    stamp=$(printf '%s' "$first" | sed -n 's/^\[\([0-9]\{4\}-[0-9]\{2\}-[0-9]\{2\} [0-9]\{2\}:[0-9]\{2\}:[0-9]\{2\}\)\] .*$/\1/p')
    check test_H36_log_line_starts_with_a_timestamp "$label" yes "$([ -n "$stamp" ] && echo yes || echo no)"
    check test_H36_log_line_text "$label" "Installing py3-httpx..." "${first#\[$stamp\] }"
    check test_wrapper_logs_the_install_output "$label" "apk:add --quiet py3-httpx" "$(sed -n 2p "$log" 2>/dev/null)"
    # A second run appends.
    PATH="$work/bin:/usr/bin:/bin" "$sh_path" "$work/senko-mcp-cli" >/dev/null 2>&1
    check test_H36_log_appends "$label" 4 "$(wc -l < "$log" | tr -d ' ')"
    # The helper on its own: one line with its arguments joined by a space, nothing printed,
    # and nothing printed either when the log cannot be opened.
    sed -n '/^_log()/,/^}/p' "$work/senko-mcp-cli" > "$work/log-helper.sh"
    alone=$work/alone.log
    out=$(LOG=$alone "$sh_path" -c '. "$1"; _log a b' tail "$work/log-helper.sh" 2>&1)
    check test_H36_log_alone_prints_nothing "$label" "" "$out"
    line=$(sed -n 1p "$alone" 2>/dev/null)
    check test_H36_log_alone_text "$label" "a b" "$(printf '%s' "$line" | sed 's/^\[[^]]*\] //')"
    check test_H36_log_alone_one_line "$label" 1 "$(wc -l < "$alone" | tr -d ' ')"
    out=$(LOG=$work/missing/dir/x.log "$sh_path" -c '. "$1"; _log a b' tail "$work/log-helper.sh" 2>&1)
    check test_H36_log_unwritable_prints_nothing "$label" "" "$out"
done

total=$((passed + failed))
echo "guest scripts: $passed passed, $failed failed ($total checks)"
[ "$failed" -eq 0 ]
