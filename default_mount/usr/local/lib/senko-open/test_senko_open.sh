#!/bin/sh
# Contract tests for the guest command `senko-open`.
# Spec: docs/cleanroom/shared/senko-open.md. Each test is named after the rule it pins.
#
#   sh test_senko_open.sh [path-to-senko-open]
#
# The script under test is $1, else $SENKO_OPEN, else ../../bin/senko-open beside this
# folder. It is run as `$SENKO_OPEN_SH <script> ...` (default /bin/sh), so a copy without
# the executable bit can be tested, and so one file can be tried under several shells:
#
#   for s in /bin/sh dash "busybox sh"; do SENKO_OPEN_SH="$s" $s test_senko_open.sh; done
#
# Nothing is opened: the command only writes bytes, and they go to files in a temporary
# folder that is removed at the end.

set -u

here=$(cd "$(dirname "$0")" && pwd)
script=${1:-${SENKO_OPEN:-$here/../../bin/senko-open}}
case "$script" in
    /*) ;;
    *) script=$(pwd)/$script ;;
esac
if [ ! -f "$script" ]; then
    echo "test_senko_open: no script at $script" >&2
    exit 2
fi

# The shell that runs the script, with its first word made absolute so that it can
# still be found when a test empties the environment.
set -- ${SENKO_OPEN_SH:-/bin/sh}
first=$(command -v "$1") || { echo "test_senko_open: no shell $1" >&2; exit 2; }
shift
shell_cmd=$first${1:+ $*}
set --

tmp=$(mktemp -d) || exit 2
trap 'rm -rf "$tmp"' EXIT
trap 'exit 2' HUP INT TERM
mkdir "$tmp/cwd"
cd "$tmp/cwd" || exit 2

passed=0
failed=0
current=
broken=

ESC=$(printf '\033')
BEL=$(printf '\007')
NL='
'

# --- helpers -----------------------------------------------------------------

# Runs the script with the given arguments; stdout, stderr and status are kept.
run() {
    $shell_cmd "$script" "$@" >"$tmp/out" 2>"$tmp/err" </dev/null
    rc=$?
}

# Start a new expectation: both streams empty.
want_reset() {
    : >"$tmp/want_out"
    : >"$tmp/want_err"
}

# One record for the host, as bytes: ESC ] 1337 ; SenkoOpenURL= payload BEL LF.
want_marker() {
    printf '\033]1337;SenkoOpenURL=%s\007\n' "$1" >>"$tmp/want_out"
}

want_out_line() {
    printf '%s\n' "$1" >>"$tmp/want_out"
}

want_err_line() {
    printf '%s\n' "$1" >>"$tmp/want_err"
}

# The two stdout lines of an argument opened as a web page.
want_browser() {
    want_marker "$1"
    want_out_line "Opened in Senko browser: $1"
}

# The two stdout lines of an argument opened as a preview; $1 is the payload.
want_preview() {
    want_marker "$1"
    want_out_line "Opened in Senko preview: $1"
}

want_ignored() {
    want_err_line "senko-open: not a URL or chat resource, ignoring: $1"
}

want_not_previewable() {
    want_err_line "senko-open: not a previewable resource: $1"
}
want_refused() {
    want_err_line "senko-open: refusing an argument with control characters"
}
# run + check for a single argument that must be refused for its control bytes.
refused_case() {
    want_reset
    want_refused
    run "$1"
    check 0
}

fail() {
    broken=1
    echo "  FAIL $current: $1"
}

same_bytes() {
    # $1 label, $2 wanted file, $3 actual file
    if ! cmp -s "$2" "$3"; then
        fail "$1 differs"
        echo "    wanted:"
        od -c "$2" | sed 's/^/      /'
        echo "    got:"
        od -c "$3" | sed 's/^/      /'
    fi
}

# Compares status and both streams with the expectation.
check() {
    [ "$rc" -eq "$1" ] || fail "exit status $rc, wanted $1"
    same_bytes stdout "$tmp/want_out" "$tmp/out"
    same_bytes stderr "$tmp/want_err" "$tmp/err"
}

# run + check for a single argument that must be opened as a web page.
browser_case() {
    want_reset
    want_browser "$1"
    run "$1"
    check 0
}

# run + check for a single argument that must be handed over unchanged as a preview.
preview_case() {
    want_reset
    want_preview "$1"
    run "$1"
    check 0
}

# run + check for a single guest path: $1 argument, $2 payload.
path_case() {
    want_reset
    want_preview "$2"
    run "$1"
    check 0
}

# run + check for a single argument that must be ignored.
ignored_case() {
    want_reset
    want_ignored "$1"
    run "$1"
    check 0
}

t() {
    current=$1
    broken=
    "$1"
    if [ -z "$broken" ]; then
        passed=$((passed + 1))
        echo "ok   $1"
    else
        failed=$((failed + 1))
        echo "FAIL $1"
    fi
}

# --- I: invocation -----------------------------------------------------------

# I1: runs under plain sh with an empty environment: no PATH, so no outside program.
test_I1_runs_with_an_empty_environment() {
    want_reset
    want_browser "https://example.test/a"
    want_preview "senko://workspace/b.md"
    want_ignored "c"
    env -i $shell_cmd "$script" "https://example.test/a" "/var/senko/workspace/b.md" "c" \
        >"$tmp/out" 2>"$tmp/err" </dev/null
    rc=$?
    check 0

    want_reset
    want_err_line "Usage: senko-open <url-or-path>"
    want_err_line "  url-or-path: http(s):// URL, senko:// URL, or /var/senko/<host>/<path>"
    env -i $shell_cmd "$script" >"$tmp/out" 2>"$tmp/err" </dev/null
    rc=$?
    check 1
}

# I2: standard input is never read, and may be closed.
test_I2_standard_input_is_left_alone() {
    printf 'first line\nsecond line\n' >"$tmp/stdin"
    want_reset
    want_browser "https://example.test/"
    {
        $shell_cmd "$script" "https://example.test/" >"$tmp/out" 2>"$tmp/err"
        rc=$?
        cat >"$tmp/stdin_left"
    } <"$tmp/stdin"
    check 0
    same_bytes "unread standard input" "$tmp/stdin" "$tmp/stdin_left"

    $shell_cmd "$script" "https://example.test/" >"$tmp/out" 2>"$tmp/err" <&-
    rc=$?
    check 0

    want_reset
    want_err_line "Usage: senko-open <url-or-path>"
    want_err_line "  url-or-path: http(s):// URL, senko:// URL, or /var/senko/<host>/<path>"
    {
        $shell_cmd "$script" >"$tmp/out" 2>"$tmp/err"
        rc=$?
        cat >"$tmp/stdin_left"
    } <"$tmp/stdin"
    check 1
    same_bytes "unread standard input (no arguments)" "$tmp/stdin" "$tmp/stdin_left"
}

# I3: no environment variable changes anything.
test_I3_environment_variables_are_not_read() {
    want_reset
    want_browser "https://example.test/a"
    want_preview "senko://shared/x"
    want_preview "senko://workspace/b.md"
    want_ignored "c"
    want_not_previewable "/var/senko/workspace"
    # A broad set of likely names, each with a value that would show in the output.
    env BROWSER=/nonexistent HOME=/nonexistent TERM=dumb LC_ALL=C \
        SENKO_OPEN=wrong SENKO_OPEN_URL=wrong SENKO_URL=wrong \
        a=wrong b=wrong c=wrong e=wrong f=wrong i=wrong n=wrong p=wrong s=wrong u=wrong x=wrong \
        arg=wrong args=wrong url=wrong uri=wrong target=wrong item=wrong value=wrong \
        esc=wrong bel=wrong nl=wrong ESC=wrong BEL=wrong NL=wrong OSC=wrong ST=wrong \
        host=wrong root=wrong path=wrong rel=wrong rest=wrong tail=wrong name=wrong \
        prefix=wrong scheme=wrong payload=wrong marker=wrong record=wrong msg=wrong out=wrong \
        status=wrong rc=wrong prog=wrong me=wrong self=wrong usage=wrong \
        $shell_cmd "$script" "https://example.test/a" "senko://shared/x" \
        "/var/senko/workspace/b.md" "c" "/var/senko/workspace" \
        >"$tmp/out" 2>"$tmp/err" </dev/null
    rc=$?
    check 0
}

# I4: arguments are text. Nothing is looked up, created or changed on disk, and the
# working directory plays no part.
test_I4_the_filesystem_is_not_consulted() {
    printf 'x\n' >note.md
    mkdir folder
    ls -A >"$tmp/listing_before"

    # A file that exists here, by relative and by absolute name: still not a resource.
    ignored_case "note.md"
    ignored_case "./note.md"
    ignored_case "$tmp/cwd/note.md"
    ignored_case "folder"
    ignored_case "."
    # A guest path that cannot exist on the machine running this test: handed over all
    # the same, and so is one that names a folder.
    path_case "/var/senko/workspace/no-such-file-4f1c.md" "senko://workspace/no-such-file-4f1c.md"
    path_case "/var/senko/workspace/folder/" "senko://workspace/folder/"

    ls -A >"$tmp/listing_after"
    same_bytes "working directory listing" "$tmp/listing_before" "$tmp/listing_after"
    rm -r note.md folder
}

# I5 (Review Focus 5, unknown option): there are no options. Anything starting with a
# dash is an argument like any other, is ignored, and the status is 0.
test_I5_options_are_ordinary_arguments() {
    ignored_case "-h"
    ignored_case "--help"
    ignored_case "-x"
    ignored_case "--unknown-option"
    ignored_case "--version"
    ignored_case "-"
    ignored_case "--"

    # "--" does not end anything: it is reported, and what follows is handled as usual.
    want_reset
    want_ignored "--"
    want_browser "https://example.test/"
    want_ignored "-h"
    run "--" "https://example.test/" "-h"
    check 0
}

# I6: the class of an argument is decided by its first characters alone, compared
# exactly (upper and lower case differ).
test_I6_classes_are_exact_prefixes() {
    # The shortest members of each class.
    browser_case "http://"
    browser_case "https://"
    browser_case "about:"
    preview_case "senko://"

    # Different case: not recognised.
    ignored_case "HTTP://example.test/"
    ignored_case "Https://example.test/"
    ignored_case "ABOUT:blank"
    ignored_case "SENKO://workspace/a"
    ignored_case "Senko://workspace/a"
    ignored_case "/VAR/SENKO/workspace/a"
    ignored_case "/var/Senko/workspace/a"

    # Near misses.
    ignored_case "http:/example.test"
    ignored_case "http:example.test"
    ignored_case "https//example.test"
    ignored_case "http"
    ignored_case "about"
    ignored_case "senko:/workspace/a"
    ignored_case "senko:workspace/a"
    ignored_case "example.test"
    ignored_case "www.example.test/a"
    ignored_case " https://example.test/"
    ignored_case "x https://example.test/"
    ignored_case "var/senko/workspace/a"
    ignored_case "//var/senko/workspace/a"
    ignored_case "/var/senkos/workspace/a"
    ignored_case "/var/senko"
}

# I7: the messages name `senko-open` whatever name the file was run under.
test_I7_messages_do_not_follow_the_invoked_name() {
    mkdir "$tmp/names"
    cp "$script" "$tmp/names/xdg-open"
    want_reset
    want_err_line "Usage: senko-open <url-or-path>"
    want_err_line "  url-or-path: http(s):// URL, senko:// URL, or /var/senko/<host>/<path>"
    $shell_cmd "$tmp/names/xdg-open" >"$tmp/out" 2>"$tmp/err" </dev/null
    rc=$?
    check 1

    want_reset
    want_ignored "nothing"
    want_not_previewable "/var/senko/shared"
    $shell_cmd "$tmp/names/xdg-open" "nothing" "/var/senko/shared" >"$tmp/out" 2>"$tmp/err" </dev/null
    rc=$?
    check 0
    rm -r "$tmp/names"
}

# --- O: what is written ------------------------------------------------------

# O1: the record for the host, byte for byte, spelled out here without the helpers.
test_O1_marker_bytes() {
    printf '\033]1337;SenkoOpenURL=https://example.test/\007\nOpened in Senko browser: https://example.test/\n' >"$tmp/want_out"
    : >"$tmp/want_err"
    run "https://example.test/"
    check 0
    # 27 ] 1 3 3 7 ; then the key, and BEL + LF straight after the payload.
    first_bytes=$(od -An -tu1 -N6 "$tmp/out" | tr -s ' \n' ' ' | sed 's/^ //; s/ $//')
    [ "$first_bytes" = "27 93 49 51 51 55" ] || fail "record starts with bytes: $first_bytes"
}

# O2 (Review Focus 5, spaces and quotes): the payload and the message carry the
# argument's bytes untouched.
test_O2_arguments_are_passed_verbatim() {
    browser_case "https://example.test/a b/c d.html?q=two words"
    browser_case "https://example.test/it's \"quoted\""
    browser_case "http://example.test/\"double\"/'single'/\`tick\`"
    browser_case "https://example.test/trailing space "
    browser_case "https://example.test/%20already%2Fencoded?x=1&y=2#frag;z"
    browser_case "https://example.test/ünï/日本語/🙂"
    browser_case 'https://example.test/back\slash\n\t\033\\'
    browser_case 'https://example.test/%s%d%%%c\0'
    browser_case 'https://example.test/$HOME/$(id)/${x}/`id`'
    browser_case "https://example.test/-n -e"
    preview_case "senko://workspace/my file's \"draft\".md"
    path_case "/var/senko/workspace/my file's \"draft\" (2).md" "senko://workspace/my file's \"draft\" (2).md"
    path_case '/var/senko/workspace/%s\n$x' 'senko://workspace/%s\n$x'

    # No filename expansion and no word splitting on the way through.
    : >a.txt
    : >b.txt
    browser_case "https://example.test/*"
    browser_case "about:*"
    preview_case "senko://workspace/*"
    path_case "/var/senko/workspace/* ? [ab].txt" "senko://workspace/* ? [ab].txt"
    ignored_case "*"
    ignored_case "a b   c"
    rm a.txt b.txt
}

# O12: an argument holding a control byte (the two that end a record, a line break,
# a tab, DEL, any other byte from 1 to 31) is refused whatever its class, without
# repeating it, and the run goes on (fixed known bugs S1 and S4).
test_O12_control_bytes_are_refused() {
    TAB=$(printf '\011')
    DEL=$(printf '\177')
    SOH=$(printf '\001')
    refused_case "https://example.test/a${BEL}b"
    refused_case "https://example.test/a${ESC}\\b"
    refused_case "https://example.test/a${ESC}]1337;SenkoOpenURL=other:thing${BEL}"
    refused_case "https://example.test/line one${NL}line two"
    refused_case "https://example.test/tab${TAB}here"
    refused_case "https://example.test/del${DEL}"
    refused_case "about:${SOH}"
    refused_case "senko://workspace/a${NL}b${BEL}c"
    refused_case "/var/senko/workspace/a${NL}b${ESC}c"
    refused_case "plain${BEL}text${NL}more"
    # The arguments around a refused one are handled as usual, in order.
    want_reset
    want_browser "https://example.test/one"
    want_refused
    want_preview "senko://workspace/two"
    run "https://example.test/one" "x${NL}senko-open: forged line" "senko://workspace/two"
    check 0
}

# O3: a web address.
test_O3_web_urls() {
    browser_case "http://example.test"
    browser_case "https://example.test/path?query=1#top"
    browser_case "https://user:secret@example.test:8443/"
    browser_case "http://127.0.0.1:8080/index.html"
    browser_case "http://localhost"
    browser_case "about:blank"
    browser_case "about:anything at all"
    browser_case "https://"
}

# O4 (Review Focus 5, app scheme): a senko:// address goes through as it is, whatever
# follows the scheme.
test_O4_app_scheme_urls() {
    preview_case "senko://workspace/report.md"
    preview_case "senko://attachments/chart.png"
    preview_case "senko://shared/a/b/c.pdf"
    preview_case "senko://no-such-root/x"
    preview_case "senko://workspace"
    preview_case "senko://workspace/"
    preview_case "senko:///x"
    preview_case "senko://workspace/../../elsewhere"
    preview_case "senko://settings?open=1#f"
}

# O5: a guest path with something after its first folder: `/var/senko/` becomes
# `senko://`, and the rest is not touched.
test_O5_guest_paths() {
    path_case "/var/senko/workspace/report.md" "senko://workspace/report.md"
    path_case "/var/senko/attachments/chart.png" "senko://attachments/chart.png"
    path_case "/var/senko/shared/a/b/c.pdf" "senko://shared/a/b/c.pdf"
    path_case "/var/senko/anything/x" "senko://anything/x"
    path_case "/var/senko/workspace/noextension" "senko://workspace/noextension"
    path_case "/var/senko/workspace/a//b" "senko://workspace/a//b"
    path_case "/var/senko/workspace/a/" "senko://workspace/a/"
    path_case "/var/senko/workspace/a.md?x#y" "senko://workspace/a.md?x#y"
}

# O5: edge shapes of a guest path, kept as they are (known bugs S2 and B5): an empty
# first folder, nothing after the folder's slash, and dot-dot.
test_O5_guest_path_edges() {
    path_case "/var/senko/workspace/" "senko://workspace/"
    path_case "/var/senko//x" "senko:///x"
    path_case "/var/senko//" "senko:///"
    path_case "/var/senko///" "senko:////"
    path_case "/var/senko/workspace/../../etc/hostname" "senko://workspace/../../etc/hostname"
    path_case "/var/senko/../x" "senko://../x"
    path_case "/var/senko/./x" "senko://./x"
    path_case "/var/senko/workspace/senko://x" "senko://workspace/senko://x"
}

# O6: `/var/senko/` followed by a name with no slash after it: refused on stderr,
# nothing for the host, and the run goes on.
test_O6_guest_folder_without_a_path() {
    want_reset
    want_not_previewable "/var/senko/workspace"
    run "/var/senko/workspace"
    check 0

    want_reset
    want_not_previewable "/var/senko/"
    run "/var/senko/"
    check 0

    want_reset
    want_not_previewable "/var/senko/a file.md"
    run "/var/senko/a file.md"
    check 0

    want_reset
    want_not_previewable "/var/senko/.."
    want_browser "https://example.test/"
    run "/var/senko/.." "https://example.test/"
    check 0
}

# O7 (Review Focus 5, file: URL): everything else is reported on stderr and skipped;
# nothing is written for the host.
test_O7_everything_else_is_ignored() {
    ignored_case "file:///var/senko/workspace/report.md"
    ignored_case "file:///etc/passwd"
    ignored_case "file://localhost/etc/passwd"
    ignored_case "file:/etc/passwd"
    ignored_case "FILE:///etc/passwd"
    ignored_case "tel:+15550100"
    ignored_case "mailto:someone@example.test"
    ignored_case "ftp://example.test/a"
    ignored_case "intent://example.test#Intent;scheme=https;end"
    ignored_case "javascript:alert(1)"
    ignored_case "data:text/html,hello"
    ignored_case "content://media/1"
    ignored_case "app-settings:"
    ignored_case "/etc/passwd"
    ignored_case "/root/report.md"
    ignored_case "/tmp/a.html"
    ignored_case "report.md"
    ignored_case "./report.md"
    ignored_case "../workspace/report.md"
    ignored_case "workspace/report.md"
    ignored_case "~/report.md"
    ignored_case "two words"
}

# O7: an empty argument is an argument: it is ignored, and it is not "no arguments".
test_O7_empty_argument() {
    want_reset
    want_err_line "senko-open: not a URL or chat resource, ignoring: "
    run ""
    check 0

    want_reset
    want_err_line "senko-open: not a URL or chat resource, ignoring: "
    want_err_line "senko-open: not a URL or chat resource, ignoring: "
    run "" ""
    check 0
}

# O8 (Review Focus 5, no arguments): two usage lines on stderr, nothing on stdout,
# status 1.
test_O8_no_arguments() {
    : >"$tmp/want_out"
    printf 'Usage: senko-open <url-or-path>\n  url-or-path: http(s):// URL, senko:// URL, or /var/senko/<host>/<path>\n' >"$tmp/want_err"
    run
    check 1
}

# O9: several arguments are handled one by one, left to right; each one's lines are
# complete before the next one's start, on one stream and across the two.
test_O9_several_arguments_in_order() {
    want_reset
    want_browser "https://example.test/1"
    want_preview "senko://workspace/2.md"
    want_preview "senko://attachments/3.png"
    want_browser "about:blank"
    want_browser "https://example.test/1"
    want_ignored "nope"
    want_not_previewable "/var/senko/workspace"
    want_ignored "file:///x"
    want_ignored "-h"
    run "nope" "https://example.test/1" "/var/senko/workspace" "senko://workspace/2.md" \
        "file:///x" "/var/senko/attachments/3.png" "about:blank" "-h" "https://example.test/1"
    check 0

    # Both streams into one file: the lines come in argument order.
    {
        printf '%s\n' "senko-open: not a URL or chat resource, ignoring: nope"
        printf '\033]1337;SenkoOpenURL=%s\007\n' "https://example.test/1"
        printf '%s\n' "Opened in Senko browser: https://example.test/1"
        printf '%s\n' "senko-open: not a previewable resource: /var/senko/workspace"
        printf '\033]1337;SenkoOpenURL=%s\007\n' "senko://workspace/2.md"
        printf '%s\n' "Opened in Senko preview: senko://workspace/2.md"
        printf '%s\n' "senko-open: not a URL or chat resource, ignoring: file:///x"
        printf '\033]1337;SenkoOpenURL=%s\007\n' "senko://attachments/3.png"
        printf '%s\n' "Opened in Senko preview: senko://attachments/3.png"
    } >"$tmp/want_both"
    $shell_cmd "$script" "nope" "https://example.test/1" "/var/senko/workspace" \
        "senko://workspace/2.md" "file:///x" "/var/senko/attachments/3.png" \
        >"$tmp/both" 2>&1 </dev/null
    rc=$?
    [ "$rc" -eq 0 ] || fail "exit status $rc, wanted 0"
    same_bytes "stdout and stderr together" "$tmp/want_both" "$tmp/both"
}

# O9: the same argument twice is handed over twice; nothing is de-duplicated.
test_O9_duplicates_are_repeated() {
    want_reset
    want_browser "https://example.test/"
    want_browser "https://example.test/"
    want_preview "senko://workspace/a.md"
    want_preview "senko://workspace/a.md"
    want_ignored "x"
    want_ignored "x"
    run "https://example.test/" "https://example.test/" "/var/senko/workspace/a.md" \
        "senko://workspace/a.md" "x" "x"
    check 0
}

# O10: with at least one argument the status is 0, even when every argument was
# ignored or refused.
test_O10_status_is_zero_with_any_argument() {
    want_reset
    want_ignored "a"
    want_not_previewable "/var/senko/x"
    want_ignored "file:///b"
    want_ignored "--help"
    run "a" "/var/senko/x" "file:///b" "--help"
    check 0
}

# O11: many arguments, long arguments: no limit of its own.
test_O11_no_limits() {
    long=x
    n=0
    while [ "$n" -lt 12 ]; do
        long=$long$long
        n=$((n + 1))
    done
    browser_case "https://example.test/$long"
    path_case "/var/senko/workspace/$long" "senko://workspace/$long"

    want_reset
    set --
    n=0
    while [ "$n" -lt 200 ]; do
        set -- "$@" "https://example.test/$n" "skip-$n"
        want_browser "https://example.test/$n"
        want_ignored "skip-$n"
        n=$((n + 1))
    done
    run "$@"
    check 0
}

# --- W: when a stream cannot be written --------------------------------------

# W1: stdout closed and something to hand over: the run stops there with a failing
# status; later arguments are not reported on stderr either.
test_W1_closed_stdout_stops_the_run() {
    $shell_cmd "$script" "https://example.test/" "later-argument" >&- 2>"$tmp/err" </dev/null
    rc=$?
    [ "$rc" -ne 0 ] || fail "exit status 0 with stdout closed"
    if grep "later-argument" "$tmp/err" >/dev/null; then
        fail "went on to the next argument after the failed write"
    fi

    $shell_cmd "$script" "/var/senko/workspace/a.md" "later-argument" >&- 2>"$tmp/err" </dev/null
    rc=$?
    [ "$rc" -ne 0 ] || fail "exit status 0 with stdout closed (guest path)"
    if grep "later-argument" "$tmp/err" >/dev/null; then
        fail "went on to the next argument after the failed write (guest path)"
    fi
}

# W2: stdout closed but nothing to write there: unaffected.
test_W2_closed_stdout_is_harmless_when_unused() {
    : >"$tmp/want_err"
    want_ignored "one"
    want_not_previewable "/var/senko/two"
    want_ignored "-h"
    $shell_cmd "$script" "one" "/var/senko/two" "-h" >&- 2>"$tmp/err" </dev/null
    rc=$?
    [ "$rc" -eq 0 ] || fail "exit status $rc, wanted 0"
    same_bytes stderr "$tmp/want_err" "$tmp/err"

    printf 'Usage: senko-open <url-or-path>\n  url-or-path: http(s):// URL, senko:// URL, or /var/senko/<host>/<path>\n' >"$tmp/want_err"
    $shell_cmd "$script" >&- 2>"$tmp/err" </dev/null
    rc=$?
    [ "$rc" -eq 1 ] || fail "exit status $rc, wanted 1 (no arguments)"
    same_bytes "stderr (no arguments)" "$tmp/want_err" "$tmp/err"
}

# W3: stderr closed and a message due there: the run stops with a failing status, and
# the arguments after it are not handed over.
test_W3_closed_stderr_stops_the_run() {
    want_reset
    want_browser "https://example.test/before"
    $shell_cmd "$script" "https://example.test/before" "ignored" "https://example.test/after" \
        >"$tmp/out" 2>&- </dev/null
    rc=$?
    [ "$rc" -ne 0 ] || fail "exit status 0 with stderr closed"
    same_bytes stdout "$tmp/want_out" "$tmp/out"

    $shell_cmd "$script" "/var/senko/workspace" "https://example.test/after" \
        >"$tmp/out" 2>&- </dev/null
    rc=$?
    [ "$rc" -ne 0 ] || fail "exit status 0 with stderr closed (refused folder)"
    : >"$tmp/want_out"
    same_bytes "stdout (refused folder)" "$tmp/want_out" "$tmp/out"

    $shell_cmd "$script" >"$tmp/out" 2>&- </dev/null
    rc=$?
    [ "$rc" -ne 0 ] || fail "exit status 0 with stderr closed (no arguments)"
    same_bytes "stdout (no arguments)" "$tmp/want_out" "$tmp/out"
}

# W4: stderr closed but nothing to write there: unaffected.
test_W4_closed_stderr_is_harmless_when_unused() {
    want_reset
    want_browser "https://example.test/"
    want_preview "senko://workspace/a.md"
    $shell_cmd "$script" "https://example.test/" "/var/senko/workspace/a.md" \
        >"$tmp/out" 2>&- </dev/null
    rc=$?
    [ "$rc" -eq 0 ] || fail "exit status $rc, wanted 0"
    same_bytes stdout "$tmp/want_out" "$tmp/out"
}

# --- run ---------------------------------------------------------------------

t test_I1_runs_with_an_empty_environment
t test_I2_standard_input_is_left_alone
t test_I3_environment_variables_are_not_read
t test_I4_the_filesystem_is_not_consulted
t test_I5_options_are_ordinary_arguments
t test_I6_classes_are_exact_prefixes
t test_I7_messages_do_not_follow_the_invoked_name
t test_O1_marker_bytes
t test_O2_arguments_are_passed_verbatim
t test_O3_web_urls
t test_O4_app_scheme_urls
t test_O5_guest_paths
t test_O5_guest_path_edges
t test_O6_guest_folder_without_a_path
t test_O7_everything_else_is_ignored
t test_O7_empty_argument
t test_O8_no_arguments
t test_O9_several_arguments_in_order
t test_O9_duplicates_are_repeated
t test_O10_status_is_zero_with_any_argument
t test_O11_no_limits
t test_O12_control_bytes_are_refused
t test_W1_closed_stdout_stops_the_run
t test_W2_closed_stdout_is_harmless_when_unused
t test_W3_closed_stderr_stops_the_run
t test_W4_closed_stderr_is_harmless_when_unused

echo "senko-open: $passed passed, $failed failed ($shell_cmd $script)"
[ "$failed" -eq 0 ]
