#!/usr/bin/env bash
# PostToolUse: snapshots the docs/ repository, so that every change to it is in its op log, and
# reports files its README does not list or that outgrew their limit.
# File writes outside docs/ skip it; a Bash command may touch docs/ by any path, so it always runs.
set -euo pipefail

path=$(jq -r '.tool_input.file_path // .tool_input.notebook_path // empty')
docs="${CLAUDE_PROJECT_DIR:?}/docs"
[[ -z $path || $path == "$docs"/* ]] || exit 0
[[ -d $docs/.jj ]] || exit 0

jj -R "$docs" util snapshot --quiet >/dev/null 2>&1 || true

# docs/README.md lists the files, as: - `name` (N bytes): ...; one without a size has no limit.
readme="$docs/README.md"
[[ -f $readme ]] || exit 0
declare -A limits
while read -r name limit; do
    limits[$name]=$limit
done < <(sed -nE 's/^- `([^`]+)`( \(([0-9]+) bytes\))?:.*/\1 \3/p' "$readme")

report=""
while IFS= read -r -d '' file; do
    name=${file#"$docs"/}
    size=$(wc -c <"$file")
    if [[ ! -v limits[$name] ]]; then
        report+="- docs/$name: not listed in docs/README.md"$'\n'
    elif [[ -n ${limits[$name]} ]] && ((size > limits[$name])); then
        report+="- docs/$name: $size bytes, at most ${limits[$name]}"$'\n'
    fi
done < <(find "$docs" \( -name .jj -o -name .git \) -prune -o -type f -print0)

if [[ -n $report ]]; then
    jq -n --arg r "$report" '{decision: "block", reason: $r}'
fi
