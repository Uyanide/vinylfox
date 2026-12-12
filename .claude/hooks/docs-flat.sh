#!/usr/bin/env bash
# PreToolUse on file writes: denies files in subdirectories of docs/, which stays flat.
set -euo pipefail

path=$(jq -r '.tool_input.file_path // .tool_input.notebook_path // empty')
docs="${CLAUDE_PROJECT_DIR:?}/docs/"
rest=${path#"$docs"}
if [[ $rest != "$path" && $rest == */* ]]; then
    jq -n --arg p "$path" '{hookSpecificOutput: {hookEventName: "PreToolUse",
        permissionDecision: "deny",
        permissionDecisionReason: "docs/ stays flat, without subdirectories. Denied: \($p)"}}'
fi
