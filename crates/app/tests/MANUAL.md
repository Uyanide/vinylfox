# Checks on a real machine

What needs a sound card, a desktop, a terminal emulator or an account. `check` guides through most of it: it says what to do, judges what it can and asks the rest. It makes its own music and data, and leaves the player's own alone. Its groups are the same on Linux, macOS and Windows.

From the test pack, open a terminal in its folder and run `./check <group>` (`.\check.exe <group>` on Windows). On Linux and macOS run `chmod +x check vinylfox` first, as downloads lose the flag; on macOS also `xattr -d com.apple.quarantine check vinylfox`.

From source, build with `cargo build --locked --bins --example check` and run `target/debug/examples/check <group>`. On macOS repeat `media` with a release build: debug builds check Objective-C message types that release builds skip.

| Group | Covers | Needs |
| --- | --- | --- |
| `sound` | Sample rates, channels, pausing, volume, seeking and gapless joins at the output device | Nobody; no other sound for a minute |
| `devices` | Switching, unplugging and choosing output devices | A removable output device |
| `media` | Media keys, the system's panel, headphone buttons | No other player running |
| `terminal` | Probe, covers and colors; once per terminal, and again in tmux | A look at the screen |
| `close` | Closing the player's terminal; signing out of Windows | A second terminal window |
| `discord` | The activity on the profile | The Discord client, signed in |
| `account` | Signing in to NetEase, expiry, what is stored | A test account |

`sound` and `devices` take an audio host as an argument; on Linux run them for `PipeWire` and `PulseAudio`. They record what the output devices play: allow the recording of system audio on macOS when asked.

Report what `check` prints at the end, the system, and the terminal for `terminal`. `TERMINAL.md` holds the readings to compare with.

# By hand

Start the player with `--config FILE --data-dir DIR` of its own. Its log is `DIR/log/latest.log`.

## A player in the background

1. macOS: leave with `Q` while a track plays, and close the terminal window. The track, the media keys and Now Playing should go on. Put another build at the same path and start it: it should show the same track at the same position after a short gap, and Now Playing should still control it. End with the `kill` command.
2. Linux: install the user service (`assets/`) with the path of the build and start it. Attach and play a track. Replace the build and attach again: `systemctl --user status` should show the same main PID and the service active, with the track going on. Quit with `q`: the service should be inactive, not failed. Start it again and use the `kill` command: the same.

## Streaming from NetEase

Signed in, with a cache budget for several songs.

1. Play an uncached track. On 播放 check the source and the codec, bit depth and sample rate for lossless audio, and the live bitrate for lossy. With the Discord status on, the profile should show the cover.
2. Disconnect during an uncached track and seek beyond the buffered audio. Controls should respond during the stall, and playback recover on reconnect or report a failure. Quit during a pending load as well.
3. Let a track finish at 音质 `standard`, change to `lossless` and restart. Replaying should use the cached copy; `ctrl+r` should fetch the better one.
4. With a song known to be blocked in the region, restart with 地区解锁 off and on, using `ctrl+r` for fresh audio.
5. Play a translated track and compare the line changes with the audio.
6. On a station with repeat-one, a track should repeat; with a local track on 待播, that should play next and the station go on after it.
