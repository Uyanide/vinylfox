#!/usr/bin/env bash
set -euo pipefail

CLAUDE_PROJECT_DIR=$(realpath "$(dirname "$0")/..")
export CLAUDE_PROJECT_DIR
hooks="$CLAUDE_PROJECT_DIR/.claude/hooks"
if [[ $1 == session-start ]]; then
    exec "$hooks/docs-index.sh"
fi
input=$(cat)

if [[ $(jq -r .tool_name <<<"$input") == Bash ]]; then
    # Check direct commands even when they run entirely inside the sandbox.
    if [[ $1 == pre ]]; then
        command=$(jq -r '.tool_input.command' <<<"$input")
        while IFS= read -r prefix; do
            if [[ $command == "$prefix" || $command == "$prefix"[[:space:]]* ]]; then
                jq -n --arg prefix "$prefix" '{hookSpecificOutput: {
                    hookEventName: "PreToolUse", permissionDecision: "deny",
                    permissionDecisionReason: ("Project policy prohibits " + $prefix)
                }}'
                exit 0
            fi
        done < <(jq -r '.permissions.deny[] | select(startswith("Bash(") and endswith(" *)")) | .[5:-3]' \
            "$CLAUDE_PROJECT_DIR/.claude/settings.json")
    else
        "$hooks/docs-snapshot.sh" <<<"$input"
    fi
    exec "$hooks/check-new-commits.sh" "$1" <<<"$input"
fi

# Codex sends one patch for all files, including both ends of a move.
while IFS= read -r path; do
    [[ $path == /* ]] || path="$PWD/$path"
    path=$(realpath -ms -- "$path")
    if [[ $1 == post && $path != "$CLAUDE_PROJECT_DIR/docs/"* ]]; then continue; fi
    file=$(jq -n --arg path "$path" '{tool_input: {file_path: $path}}')
    if [[ $1 == post ]]; then
        exec "$hooks/docs-snapshot.sh" <<<"$file"
    fi
    decision=$("$hooks/check-write.sh" <<<"$file")
    if [[ -n $decision ]]; then
        echo "$decision"
        exit 0
    fi
done < <(jq -r '.tool_input.command // .tool_input.patch // .tool_input.input // empty' <<<"$input" |
    sed -nE 's/^\*\*\* ((Add|Update|Delete) File|Move to): //p')
