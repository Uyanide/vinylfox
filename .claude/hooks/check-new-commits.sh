#!/usr/bin/env bash
# Checks the commit messages a Bash command writes and reports the bad ones back. When the
# command commits to the main repository while docs/ has uncommitted changes, it asks for a
# docs/ commit to go with it.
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

at=$(jj log --no-graph --ignore-working-copy -r @ -T commit_id)
committed=""
report=""
while read -r commit change; do
    [[ -n $commit ]] || continue
    msg=$(jj log --no-graph --ignore-working-copy -r "$commit" -T description)
    # Commits rebased under a rewritten ancestor keep the message they had.
    before=$(jj --at-op "$op" log --no-graph --ignore-working-copy \
        -r "present(change_id($change))" -T description 2>/dev/null || true)
    [[ $msg != "$before" ]] || continue
    # A commit is made when a message lands on a change that had none, other than the working copy.
    [[ -n $before || $commit == "$at" ]] || committed=1
    report+=$(scripts/check-commit-msg <<<"$msg" | sed "s/^message/${change:0:8}/")$'\n' || true
done <<<"$new"

# `jj describe` then `jj new` commits without a new message: the working copy the command
# started from is left behind with a description.
old_at=$(jj --at-op "$op" log --no-graph --ignore-working-copy -r @ -T change_id)
[[ -z $(jj log --no-graph --ignore-working-copy \
    -r "present(change_id($old_at)) & ~@ & ~description(exact:\"\")" -T change_id) ]] || committed=1

report=$(sed '/^$/d' <<<"$report")
reason=""
if [[ -n $report ]]; then
    reason="Commit subjects do not follow Conventional Commits; reword them:"$'\n'"$report"
fi

docs="$CLAUDE_PROJECT_DIR/docs"
if [[ -n $committed && -d $docs/.jj ]]; then
    pending=$(jj -R "$docs" diff --summary 2>/dev/null || true)
    if [[ -n $pending ]]; then
        [[ -z $reason ]] || reason+=$'\n\n'
        reason+="The main repository got a commit; commit docs/ with it (jj -R docs commit -m ...):"$'\n'"$pending"
    fi
fi

if [[ -n $reason ]]; then
    jq -n --arg r "$reason" '{decision: "block", reason: $r}'
fi
