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
     resumes from there.
   - `s 5`: the next beep is the sixth (pitch jumps accordingly); `i` shows about 5 s.
   - `s 0`: back to the lowest beep.
   - `v 0.2`: quieter within a beep, without a click; `v 1` restores.
   - `x`: silence at once, no `Ended` printed, `i` prints `None`.
3. `play "$dir/beeps-48000.flac"`, then `s 100`: `Ended` at once, `queue finished`.
4. `play "$dir/speakers.flac"`: left, right, both (center), a low hum on both (LFE), left
   (quieter), right (quieter), in that order. Surround and LFE play quieter than the fronts by
   design: the downmix never clips.
5. `play "$dir/beeps-48000.flac" /missing.flac "$dir/beeps-44100.flac"`: after the first file,
   `Failed` names the missing file and the third file plays.

## Devices

Once per host, with `beeps-44100.flac` as the file.

1. `play` with no file lists the host's output devices: each sink once, no other program's
   playback stream and no synthetic default entry.
2. `play --device nosuch:id <file>`: `DeviceFallback` names `nosuch:id` and the beeps play on
   the default device.
3. `play --device <id> <file>` with an id from step 1 that is not the default: the beeps play
   on that device.

Passes when every step behaves as described on both hosts.
