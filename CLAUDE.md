## Working style

- Start from `docs/`: before researching, designing or editing, read the relevant `docs/*.md` files for project positioning, non-goals, local reference paths, rationale and measured traps.
- Evidence before conclusions: read the relevant source code (dependencies, reference projects) and write small probes to measure when needed. Back every conclusion with its source (file:line, issue, measurement) and say whether it comes from reading code or from running it. Answer what the material can answer yourself; bring the user only decisions that are genuinely theirs.
- Keep abstraction levels apart: NetEase is one provider among others. Describe general mechanisms (queue, cache, ReplayGain, playlist sync, ...) in provider-neutral terms; NetEase-specific details belong to the NetEase provider only. Judge an abstract interface by whether the abstraction is sound, independent of whether any provider uses it today.
- The license (currently undetermined) can change at any time: compare dependencies and reference code on technical merit alone.

## Rules

- VCS is jj (colocated with git); git commands are fine. A detached HEAD in git is the normal state under jj: expected, not something to report or fix.
- Commit each completed unit of work without waiting for a separate request. Leave a fresh jj working-copy change for the next task. Commits without bookmarks may be rewritten when organizing related changes.
- The main repository's files and commit messages never reference milestones (e.g. `M1.4`) or anything that exists only in `docs/` (file names, section names, terms defined there).
- Commit messages are written in English; UI text they quote (e.g. a pane's name) stays as the UI shows it. The body explains what changed and why; it never reports routine verification (tests, fmt, clippy, CI passing).
- Half-width punctuation in every file, everywhere, except in UI text literals, which may use full-width punctuation (e.g. 「」 quotes), and in quotes of them. Characters that are data themselves (e.g. separator literals) stay as they are.
- Code comments and doc comments are written in English; UI text they quote stays as the UI shows it.
- Comments, doc comments, and docs carry information the reader cannot get from names, types, or code. Define things by what they are (the membership criterion), not by listing what they are not; a negative statement stays only when a reader would plausibly expect the excluded thing, and then it gives the reason or the actual behavior. Put a trap next to the code that enforces it, not in the interface description.
- Comments and docs state the current behavior; what changed and why belongs in the commit message. Words such as "no longer", "previously", "fixed", "instead of the old ..." signal history leaking in.
- Tests stay lean: test only behavior that can realistically break.
- Constants with real decision value are named, never inlined. Where one lives follows from what it is, not from who uses it:
  - Project identity and data-dir file names: app's `consts.rs`. Names shared across crates live in the lowest crate that uses them.
  - Defaults and valid ranges of config keys: the config schema, next to their key; Settings reads them from there.
  - Default key bindings: the key table. UI text: the strings module.
  - Visual tokens (colors, spacing, text styles), named by role, never by size: the UI theme. They exist so that every view looks the same.
  - Everything else (tuning values, mechanism parameters, values taken from a spec or a reference): the top of the module that implements it.
  - Values constrained together (a time budget split across threads) sit in one place with the constraint stated, at their lowest common owner.
- UI text: every literal the UI shows (tests aside) lives in the strings module; key spellings and config keys are shown as the config writes them. Lower layers' error text never reaches the screen: they hand the UI structured values, the UI words what happened in its own strings, and the error text goes to the log only.
- `docs/` is intentionally in `.gitignore` (cross-session working memory). It is a jj repository of its own: run every VCS command on it as `jj -R docs ...`. Hooks snapshot it after every change (`jj -R docs util snapshot`), so edits need no commit of their own. Commit docs (`jj -R docs commit -m ...`) when asked to commit, and with every main repository commit while docs has changes; docs changes alone are committed by themselves. Docs commit messages need not follow Conventional Commits and are written in English; they carry what the files themselves must not: why a statement changed, why a conclusion was dropped. Keep it flat: one file per system domain records only what the code does today, `roadmap.md` holds what is decided but not built, `open.md` what is undecided or unverified; an item lives in exactly one of them and moves from `roadmap.md` to its domain file when built. Never add subdirectories, dated files, or per-task specs/plans. Update in place (never layer/append overrides), prune details once expressed in code, and record only what code cannot show (rationale, rejected alternatives, non-obvious invariants, measured external traps); exclude execution logs, checklists, and redundant context.
