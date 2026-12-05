# Playback check pack

Everything needed to run the manual playback check on a machine without a toolchain or ffmpeg.

- `play` (`play.exe` on Windows): the player; run it from a terminal in this folder.
- `audio/`: the test files.
- `MANUAL.md`: the steps; skip its Prepare section.

## Run

1. On Linux and macOS, `chmod +x play` first (downloads lose the flag); on macOS also allow the
   unsigned binary (`xattr -d com.apple.quarantine play`).
   `./play`, with no files, lists the audio hosts and the output devices of the default host;
   the default host is used without `--host`.
2. Do the steps of `MANUAL.md`, reading `$dir` as `audio` and `play` as `./play`
   (`.\play.exe` in PowerShell), e.g. step 3 is `./play audio/beeps-48000.flac`.
3. Do them once per host the platform offers (pass `--host <name>`), or once with the default.

Report the platform, the host and any step that did not behave as described.
