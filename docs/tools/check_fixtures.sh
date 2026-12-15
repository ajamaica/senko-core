#!/usr/bin/env bash
# Checks that every XML part of every fixture and template is well-formed.
# (textutil is not used: it exits 0 even for random bytes.)
set -euo pipefail
DIR="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
status=0
for f in "$DIR"/fixtures/*.docx "$DIR"/templates/*.docx; do
  rm -rf "$WORK/x" && mkdir "$WORK/x"
  if unzip -q "$f" -d "$WORK/x" && find "$WORK/x" \( -name '*.xml' -o -name '*.rels' \) -print0 \
      | xargs -0 xmllint --noout; then
    echo "ok   ${f#"$DIR"/}"
  else
    echo "FAIL ${f#"$DIR"/}"; status=1
  fi
done
exit $status
