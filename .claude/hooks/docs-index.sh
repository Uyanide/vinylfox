#!/usr/bin/env bash
# SessionStart: gives docs/README.md, then the other files with their headings, as docs/ is
# gitignored and skipped by default file search.
set -euo pipefail

docs="${CLAUDE_PROJECT_DIR:?}/docs"
[[ -d $docs ]] || exit 0

shopt -s nullglob
files=("$docs"/*.md)
((${#files[@]} > 0)) || exit 0

index=""
[[ ! -f $docs/README.md ]] || index="$(<"$docs/README.md")"$'\n\n'
index+="Files in docs/ (gitignored):"
for file in "${files[@]}"; do
    [[ $file != "$docs/README.md" ]] || continue
    name=${file#"$CLAUDE_PROJECT_DIR/"}
    summary=$(awk '
        /^```/ { fence = !fence; next }
        fence { next }
        /^# / && !title { title = substr($0, 3); next }
        /^## / { sections = (sections ? sections ", " : "") substr($0, 4) }
        END {
            if (title && sections) printf "%s (%s)", title, sections
            else if (title) printf "%s", title
            else if (sections) printf "%s", sections
        }
    ' "$file")
    if [[ -n $summary ]]; then
        index+=$'\n'"- $name: $summary"
    else
        index+=$'\n'"- $name"
    fi
done

jq -n --arg ctx "$index" '{hookSpecificOutput: {
    hookEventName: "SessionStart",
    additionalContext: $ctx
}}'
