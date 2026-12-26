#!/usr/bin/env bash
# File writes from Claude and individual patch paths from Codex.
set -euo pipefail

path=$(jq -r '.tool_input.file_path // .tool_input.notebook_path // empty')
[[ -n $path ]] || exit 0
root=${CLAUDE_PROJECT_DIR:?}
path=$(realpath -ms -- "$path")
if [[ $path == "$root/README.md" || $path -ef "$root/README.md" ]]; then
    reason="Only the user edits the root README.md. Suggest wording in chat."
elif [[ $path == "$root/docs/"*/* ]]; then
    reason="docs/ stays flat, without subdirectories. Denied: $path"
else
    exit 0
fi
jq -n --arg reason "$reason" '{hookSpecificOutput: {hookEventName: "PreToolUse",
    permissionDecision: "deny", permissionDecisionReason: $reason}}'
