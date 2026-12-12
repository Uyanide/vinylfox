#!/usr/bin/env bash
# Checks the commit messages a Bash command writes and reports the bad ones back.
#
# check-new-commits.sh pre     PreToolUse: records the jj operation before the command
# check-new-commits.sh post    PostToolUse: checks the messages written since that operation
set -euo pipefail

input=$(cat)
cmd=$(jq -r '.tool_input.command // empty' <<<"$input")
ws='[[:space:]]'
writes="(^|[;&|(]|$ws)(jj$ws+(commit|ci|describe|desc|new|split|squash)|git$ws+commit)($ws|$)"
[[ $cmd =~ $writes ]] || exit 0

cd "${CLAUDE_PROJECT_DIR:?}"
saved="${TMPDIR:-/tmp}/check-new-commits-$(jq -r '.tool_use_id // "last"' <<<"$input")"

if [[ $1 == pre ]]; then
    jj op log --no-graph --ignore-working-copy -n1 -T 'id' >"$saved"
    exit 0
fi

[[ -f $saved ]] || exit 0
op=$(<"$saved")
rm -f "$saved"

# Without --ignore-working-copy, so that jj imports what `git commit` made.
new=$(jj log --no-graph -r "mutable() & ~description(exact:\"\") & ~at_operation($op, all())" \
    -T 'commit_id ++ " " ++ change_id ++ "\n"')

report=""
while read -r commit change; do
    [[ -n $commit ]] || continue
    msg=$(jj log --no-graph --ignore-working-copy -r "$commit" -T description)
    # Commits rebased under a rewritten ancestor keep the message they had.
    before=$(jj --at-op "$op" log --no-graph --ignore-working-copy \
        -r "present(change_id($change))" -T description 2>/dev/null || true)
    [[ $msg != "$before" ]] || continue
    report+=$(scripts/check-commit-msg <<<"$msg" | sed "s/^message/${change:0:8}/")$'\n' || true
done <<<"$new"

report=$(sed '/^$/d' <<<"$report")
if [[ -n $report ]]; then
    jq -n --arg r "$report" '{decision: "block",
        reason: "Commit subjects do not follow Conventional Commits; reword them:\n\($r)"}'
fi
