## Working style

- Evidence before conclusions: read the relevant source code (dependencies, reference projects) and write small probes to measure when needed. Back every conclusion with its source (file:line, issue, measurement) and say whether it comes from reading code or from running it. Answer what the material can answer yourself; bring the user only decisions that are genuinely theirs.
- Keep abstraction levels apart: NetEase is one provider among others. Describe general mechanisms (queue, cache, ReplayGain, playlist sync, ...) in provider-neutral terms; NetEase-specific details belong to the NetEase provider only. Judge an abstract interface by whether the abstraction is sound, independent of whether any provider uses it today.
- The license (currently undetermined) can change at any time: compare dependencies and reference code on technical merit alone.

## Rules

- VCS is jj (colocated with git); git commands are fine. A detached HEAD in git is the normal state under jj: expected, not something to report or fix. Never move `master` (or any bookmark) on the side.
- Committed files and commit messages never reference milestones (e.g. `M1.4`) or anything that exists only in `docs/` (file names, section names, terms defined there).
- Commit messages are written in English and follow Conventional Commits (`type(scope): summary`); UI text they quote (e.g. a pane's name) stays as the UI shows it. The body explains what changed and why; it never reports routine verification (tests, fmt, clippy, CI passing).
- Never push anything (no `jj git push`, no `git push`); pushing is left to the user.
- Half-width punctuation in every file, everywhere, except in UI text literals, which may use full-width punctuation (e.g. 「」 quotes), and in quotes of them. Characters that are data themselves (e.g. separator literals) stay as they are.
- Code comments and doc comments are written in English; UI text they quote stays as the UI shows it.
- In code files (source, comments, string literals, manifests), the project name appears only in Cargo package names and the identity section of `crates/app/src/consts.rs`; everything else refers to it through those constants or the crate aliases `engine` / `provider`. Docs and log output may mention it freely.
- Comments stay short: one comment paragraph (doc comments included) is at most 2 lines; when there is more to say, split into paragraphs or a list.
- Comments, doc comments, and docs carry information the reader cannot get from names, types, or code. Define things by what they are (the membership criterion), not by listing what they are not; a negative statement stays only when a reader would plausibly expect the excluded thing, and then it gives the reason or the actual behavior. Put a trap next to the code that enforces it, not in the interface description.
- Comments and docs state the current behavior; what changed and why belongs in the commit message. Words such as "no longer", "previously", "fixed", "instead of the old ..." signal history leaking in.
- Tests stay lean: test only behavior that can realistically break.
- Constants with real decision value are named, never inlined. Where one lives follows from what it is, not from who uses it:
  - Project identity and names shared across domains (data-dir files, ids written to the store): `consts.rs`.
  - Defaults and valid ranges of config keys: the config schema, next to their key; Settings reads them from there.
  - Default key bindings: the key table. UI text: the strings module.
  - Visual tokens (colors, spacing, text styles), named by role, never by size: the UI theme. They exist so that every view looks the same.
  - Everything else (tuning values, mechanism parameters, values taken from a spec or a reference): the top of the module that implements it.
  - Values constrained together (a time budget split across threads) sit in one place with the constraint stated, at their lowest common owner.
- UI text: every literal the UI shows (tests aside) lives in the strings module; key spellings and config keys are shown as the config writes them. Lower layers' error text never reaches the screen: they hand the UI structured values, the UI words what happened in its own strings, and the error text goes to the log only.
- `docs/` is intentionally in `.gitignore` (local cross-session working memory, not version-controlled). Keep it flat: one file per system domain records only what the code does today, `roadmap.md` holds what is decided but not built, `open.md` what is undecided or unverified; an item lives in exactly one of them and moves from `roadmap.md` to its domain file when built. Never add subdirectories, dated files, or per-task specs/plans. Update in place (never layer/append overrides), prune details once expressed in code, and record only what code cannot show (rationale, rejected alternatives, non-obvious invariants, measured external traps); exclude execution logs, checklists, and redundant context.
