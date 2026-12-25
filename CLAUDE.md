## Scope

- A terminal music player for local files and streaming, for general users, not for the author's setup. Linux first, then macOS and Windows.
- One instance per data directory; a second one exits with an error rather than forwarding commands.
- Not wanted: themes, desktop notifications, track downloading, AB loop, crossfade, scrobbling, i18n, plugins, falling back to another provider's audio, an ffmpeg or libmpv decoder for formats symphonia lacks, context menus, drag reordering.
- The play history stays local and plain: no statistics, no filtering by plays, no reports to a platform, no setting to turn it off.
- Remote platforms are for listening: playback, search, the user's playlists and likes, recommendations, stations, lyrics, covers. No check-in, comments, social features, podcasts or videos. Nothing is written to a platform.

## Working style

- Before researching, designing or editing, read `ARCHITECTURE.md`, then the header of each module you touch.
- Evidence before conclusions: read the relevant source code (dependencies, reference projects) and write small probes to measure when needed. Back every conclusion with its source (file:line, issue, measurement) and say whether it comes from reading code or from running it. Answer what the material can answer yourself; bring the user only decisions that are genuinely theirs.
- Keep abstraction levels apart: NetEase is one provider among others. Describe general mechanisms (queue, cache, ReplayGain, playlist sync, ...) in provider-neutral terms; NetEase-specific details belong to the NetEase provider only. Judge an abstract interface by whether the abstraction is sound, independent of whether any provider uses it today.

## Changing behavior and structure

- For a fix, show a reachable trigger, the broken promise, who is affected and how they recover. Separate observed harm from possible harm. Reproduce the smallest case where practical. Check saved data after restart. Rare irreversible loss can outweigh frequent inconvenience.
- For a refactor, trace one real change across all implementations. Compare keeping them, a local edit and sharing a mechanism. Show which decisions or ordering rules callers can stop coordinating, what must survive and what new concepts they must learn. Keep the simpler option if only file length improves.
- Check every entry point, including advertised actions, against one authority for the decision. Compare start, replacement, cancellation, failure and completion across similar workflows. Share transitions that must change together and keep independent policies local.
- Identify who owns each resource and what identifies a live request. Check whether registration displaces another consumer. Distinguish an accepted edit from a committed one. Exercise the boundary at risk, such as a late reply on reopening the same item or a failed write followed by quit.
- Keep page scheduling in the UI. Before adding another main-loop handoff, show which ordering the existing paths cannot express. Check what must progress while drawing stalls and what requires a completed frame.
- Review the diff against the same change. Explain what prevents recurrence and which coordination remains. Drop abstractions that leave callers enforcing the same rules.

## Rules

- VCS is jj (colocated with git); git commands are fine. A detached HEAD in git is the normal state under jj: expected, not something to report or fix.
- Commit each completed unit of work without waiting for a separate request. Leave a fresh jj working-copy change for the next task. Commits without bookmarks may be rewritten when organizing related changes.
- Everything committed, commit messages included, makes sense to a reader who has only this repository. Code names no Markdown file: state the reason there.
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
- Where a constraint goes, first match wins:
  1. Names, types or tests already say it: nowhere.
  2. A lint, visibility or a test can enforce it: do that.
  3. It binds one place in the code: a comment there, with the reason. A rejected alternative gets one line, and only if someone would plausibly try it again.
  4. It spans crates, or whoever breaks it would not pass by that code: `ARCHITECTURE.md`.
  5. It is undecided, unverified or not built: not in the repository.
  6. It is only evidence, such as a measurement: the commit message. A comment keeps a number only if losing it would invite a wrong change.
- When unsure whether to write something down, leave it out, except where forgetting it could lose user data or break compatibility. For each comment you add, ask who would go wrong without it, and where. Never write logs, task lists, plans or records of what was done into any file.
- New Markdown files and higher size limits are the user's decision. At a limit, remove what the code already says.
