#!/usr/bin/env bash
# PostToolUse: snapshots the docs/ repository, so that every change to it is in its op log.
# File writes outside docs/ skip it; a Bash command may touch docs/ by any path, so it always runs.
set -euo pipefail

path=$(jq -r '.tool_input.file_path // .tool_input.notebook_path // empty')
docs="${CLAUDE_PROJECT_DIR:?}/docs"
[[ -z $path || $path == "$docs"/* ]] || exit 0
[[ -d $docs/.jj ]] || exit 0

jj -R "$docs" util snapshot --quiet >/dev/null 2>&1 || true
