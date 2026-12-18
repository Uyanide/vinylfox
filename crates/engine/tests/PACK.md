# Manual check pack

Everything needed to run the manual checks on a machine without a toolchain or ffmpeg.

- `play` (`play.exe` on Windows): the player; run it from a terminal in this folder.
- `vinylfox` (`vinylfox.exe` on Windows): the app, for the steps in `app/`.
- `audio/`: the test files; `audio/music/` is the library of the media control steps.
- `MANUAL.md`: the playback steps; skip its Prepare section.
- `app/`: the app's manual steps. Read `cargo run --locked --` as the app binary and use
  `audio/music` as the music directory they ask for.

## Run

1. On Linux and macOS, `chmod +x play vinylfox` first (downloads lose the flag); on macOS also
   allow the unsigned binaries (`xattr -d com.apple.quarantine play vinylfox`).
   `./play`, with no files, lists the audio hosts and the output devices of the default host;
   the default host is used without `--host`.
2. Do the steps of `MANUAL.md`, reading `$dir` as `audio` and `play` as `./play`
   (`.\play.exe` in PowerShell), e.g. step 3 is `./play audio/beeps-48000.flac`.
3. Do them once per host the platform offers (pass `--host <name>`), or once with the default.

Report the platform, the host and any step that did not behave as described.
