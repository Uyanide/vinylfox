# Manual playback check

Automated tests cover the engine without a sound card. This check covers what they cannot:
real output through each audio host. Run it on Linux under both `PipeWire` and `PulseAudio`.

## Prepare

Needs ffmpeg. From `crates/engine`:

```sh
cargo build --release --example play
dir=$(mktemp -d)
tests/manual-audio.sh "$dir"
play() { ../../target/release/examples/play --host "$host" "$@"; }
```

Set `host=PipeWire` for the first pass and `host=PulseAudio` for the second. Each step names
what to type; `i` prints the position.

## Steps

1. `play "$dir"/beeps-*.flac`: each file prints `Started` with its sample rate, then beeps
   rising in pitch with no crackle or dropout; `i` advances in step with the beeps and
   shows a bitrate close to the file's average (size * 8 / 10 s; a few hundred kbps at
   44.1 kHz, over 1000 at 192 kHz). Type `n` to
   move on after a few beeps; after the last file, `queue finished`.
2. `play "$dir/beeps-44100.flac"`, then:
   - `p`: sound stops at once; `i` twice a second apart shows the same position. `p` again
     resumes from there. Check the stream in the system mixer: a brief pause keeps it,
     a pause longer than 5 s releases it, and resuming opens it at the held position.
   - `s 5`: the next beep is the sixth (pitch jumps accordingly); `i` shows about 5 s.
   - `s 0`: back to the lowest beep.
   - `v 0.2`: quieter within a beep, without a click; `v 1` restores.
   - `x`: silence at once, no `Ended` printed, `i` prints `None`. The stream disappears.
3. `play "$dir/beeps-48000.flac"`, then `s 100`: `Ended` at once, `queue finished`. The stream disappears.
4. `play "$dir/speakers.flac"`: left, right, both (center), a low hum on both (LFE), left
   (quieter), right (quieter), in that order. Surround and LFE play quieter than the fronts by
   design: the downmix never clips.
5. `play "$dir/beeps-48000.flac" /missing.flac "$dir/beeps-44100.flac"`: the first file plays;
   when it ends, `Failed` names the missing file and the third file follows without a pause.
6. `play "$dir"/tone-*.flac`: one steady tone for 9 s; no gap or click where `Started` of the
   next file prints. Again with `s 2.9` while the first file plays: the tone runs on into the
   second file the same way.
7. `play "$dir"/tone-*.mp3`: as step 6, sounding continuous. Each file was encoded on its own,
   so a cut may carry a tiny discontinuity (ffmpeg decodes the same), usually inaudible.
8. `play "$dir/tone.flac@0-3" "$dir/tone.flac@3-6" "$dir/tone.flac@6-"`: as step 6, the parts
   of one file joining the same way; `i` counts from 0 in each part. Again with `s 2.9` while
   the first part plays, then `s 4` while the second plays: `Ended` at once and the third
   part follows.
9. As step 8 with `tone.mp3`; the parts come from one encoding, so the cuts match the uncut
   file sample for sample.
10. `play --gain -12 "$dir/tone.flac"`: quieter than in step 6. `g off`: louder within about
    half a second, without a click; `g track`: quiet again the same way. `g album` stays quiet
    (no album gain, so the track gain applies).

## Devices

Once per host, with `beeps-44100.flac` as the file.

1. `play` with no file lists the host's output devices, one entry per sink.
2. `play --device nosuch:id <file>`: `DeviceFallback` names `nosuch:id` and the beeps play on
   the default device.
3. `play --device <id> <file>` with an id from step 1 that is not the default: the beeps play
   on that device.

`check devices` guides through steps 3 to 6 and judges them. From source, at the workspace root:
`cargo build --locked --bins --example check`, then `target/debug/examples/check devices [<host>]`.

The next steps need a removable device (USB or Bluetooth) next to a built-in one. Under
PulseAudio, steps 4 and 6 instead move playback to another device silently, without
`DeviceLost`: that host reports no loss.

4. `play --device <removable id> <file>`, then unplug or disconnect it: `DeviceLost` at once
   and silence; `p` resumes on the default device from where it stopped.
5. `play <file>` with the built-in device as the system default, then make the removable one
   the default: the beeps move over, no `DeviceLost`.
6. Then unplug or disconnect it: `DeviceLost` at once and silence; `p` resumes on the built-in
   device from where it stopped.

Passes when every step behaves as described on both hosts.
