# NetEase service checks

Run from the workspace root with HTTPS access to `music.163.com` and
`interfacepc.music.163.com`. The anonymous checks use an in-memory identity.
They ignore `VINYLFOX_NCM_CREDENTIALS` and leave the player's data alone.

```sh
cargo test -p vinylfox-ncm live::anonymous -- --ignored --nocapture
```

- `song_detail` looks up two public songs. Both samples need a title, an
  artist, an album and a positive duration even without playback rights.
- `playlist` opens public chart 3778678. It compares each detail request with
  the chart's ordered IDs and checks the corresponding slots, including gaps.
  For a short chart it cycles the IDs to exercise a second batch. The chart
  can change between runs.

A failure prefixed with `UNVERIFIED:` identifies a missing prerequisite.
Check availability in the official client before replacing a
sample. Transport, service and schema failures need investigation.

## QR login

Use a private interactive terminal with enough room for the entire code.
Disable recording and output redirection. Choose a dedicated, unused file
in a private directory outside the workspace and the player data directory.

```sh
export VINYLFOX_NCM_CREDENTIALS="$(mktemp -d)/session"
cargo test -p vinylfox-ncm live::login -- --ignored --nocapture --test-threads=1
```

Scan the graphic with the NetEase mobile app and confirm within three minutes.
Poll code 802 prints a confirmation reminder. The terminal and capture
checks run before the file is reserved.
The check signs in, reopens the file in a fresh client and requests the profile
again to compare account IDs. Run checks sharing this session serially.
The file contains a login secret. Keep it private and delete it when done.

An unset or empty path, an existing entry (even an empty file), or a
noninteractive terminal gives `UNVERIFIED:`. The check reserves the file
before contacting the service. Pick a fresh path for each attempt, including
after an interrupted run. Never pass a cookie as an argument or save login
traffic as a sample.

## Playback

Allow HTTPS to the audio CDN. Run the public checks signed out. They ignore
the credentials path. The gain check passes three full tracks one at a time
through an anonymous temporary file to a local `ffmpeg` with the ebur128
filter. It checks integrated loudness plus the
reported gain against -18 LUFS within 0.5 dB.

```sh
cargo test -p vinylfox-ncm live::playback::public_tiers -- --ignored --nocapture
cargo test -p vinylfox-ncm live::playback::denied -- --ignored --nocapture
cargo test -p vinylfox-ncm live::playback::gain -- --ignored --nocapture
```

The public check reads audio at each eligible tier for song 1973665667.
Song 186016 must be listed but denied. For signed-in checks reuse the
dedicated session from QR login. The test selects eligible tracks from
chart 3778678. A full pass requires rights through hires.

```sh
cargo test -p vinylfox-ncm live::playback::account_tiers -- --ignored --nocapture --test-threads=1
```

Run the two regional checks separately. Both use an anonymous identity.
The API check needs a network where the public sample is region-restricted.
It compares desktop responses for the same song, tier and device with the
headers off and on. An already playable baseline gives `UNVERIFIED:`.
Set `VINYLFOX_NCM_REGIONAL_SONG` to a numeric ID known to be region-restricted
on this network to replace the API sample. Use a track otherwise available
anonymously at standard quality. The CDN check independently reads audio
from a rewritten numbered host using the default sample.

```sh
cargo test -p vinylfox-ncm live::playback::regional_api -- --ignored --nocapture
cargo test -p vinylfox-ncm live::playback::regional_cdn -- --ignored --nocapture
```

## Public content

Allow HTTPS to the picture CDN as well as both API hosts.

```sh
cargo test -p vinylfox-ncm live::content -- --ignored --nocapture
```

Search checks all four groups at the player page size. The first page must
include Adele as a track artist, album artist and artist result, and a playlist
with Adele in its name. Each continuation must introduce a new ID if more
results were advertised, or be empty if the first page claimed to be complete.
Search also opens an album, artist and playlist. Browse
opens a recommendation, a chart and a new album, checks new songs and
follows the album continuation. Artwork must decode at the requested size.
Lyrics fetches a candidate by title and artist. For each translated sample
the check reports how many nonempty translation groups the player displays
with its 500 ms window. Identical original and translated lines can reduce
this count. A sample with nonempty translation groups and none displayed
fails. Partial coverage below 50% gives `UNVERIFIED:` for manual review.
The runner records counts for each sample in `status.json` and percentages
in the report. An unavailable translation has no percentage. No lyric text
is printed.

## Account content and stations

Reuse the dedicated session from QR login. Run these commands separately
and keep the same file throughout. The account needs a liked song, another
playlist, a saved album, personalization enabled and a playable first
cloud upload. Embedded lyrics have a separate check.

```sh
cargo test -p vinylfox-ncm live::authenticated -- --ignored --nocapture --test-threads=1
cargo test -p vinylfox-ncm live::stations -- --exact --ignored --nocapture --test-threads=1
cargo test -p vinylfox-ncm live::stations_heart_continuation -- --exact --ignored --nocapture --test-threads=1
```

The account checks open the liked list and other collections, resolve
the first upload and read its CDN audio header. They open personal recommendations
and repeat the translation measurement with desktop lyrics. At least one
sample must show a partially highlighted YRC line at its start with an aligned YTLRC translation.
The station checks require a fresh song in the next batch of each radio
mode. The separate heart mode probe keeps the liked song as the starting
seed and advances the cursor to the last recommendation. It tests a
candidate service behavior outside the player's station directory.

## Embedded cloud lyrics

Use the same signed-in test session. The probe checks up to five uploads
in cloud list order and stops at the first synchronized embedded LRC.
It compares the player document with that text and verifies the timeline.
If none qualify, `UNVERIFIED:` reports counts without printing private text.
Request and decoding failures stop the probe.

```sh
cargo test -p vinylfox-ncm live::cloud_lyrics -- --exact --ignored --nocapture
```

To check a specific upload, set `VINYLFOX_NCM_CLOUD_POSITION` for this
command to its one-based position in 音乐云盘. For example, to check only
the seventh upload, run

```sh
VINYLFOX_NCM_CLOUD_POSITION=7 cargo test -p vinylfox-ncm live::cloud_lyrics -- --exact --ignored --nocapture
```

For a known sample, run this in an empty temporary directory. The FLAC
contains a quiet pulsing tone that changes pitch at each lyric timestamp.

```sh
lyrics='[00:00.00]Cloud check one
[00:10.00]Cloud check two
[00:20.00]Cloud check three
[00:30.00]Cloud check four'
ffmpeg -v error -f lavfi -i "aevalsrc=0.07*sin(2*PI*(220+55*floor(t/10))*t)*sin(PI*t)^2:s=44100:d=40" \
  -c:a flac -sample_fmt s16 -metadata title="Cloud LRC Probe" \
  -metadata artist="Test Signal" -metadata LYRICS="$lyrics" cloud-lrc-probe.flac
metaflac --show-tag=LYRICS cloud-lrc-probe.flac
```

Upload the file to the test account's music cloud using the official client.
Use `probe` to search the full cloud list for the sample title or filename.
The check prints the one-based API position and tests only the matching upload.
For multiple matches, rerun with one of the reported positions.

```sh
VINYLFOX_NCM_CLOUD_POSITION=probe cargo test -p vinylfox-ncm live::cloud_lyrics -- --exact --ignored --nocapture
```

Expect the four Cloud check lines at 0, 10, 20 and 30 seconds. A catalogue
match can supply lyrics independently of the uploaded file. If the probe
still reports an empty response, record whether the upload was matched.
The file tag alone cannot establish what the service stored or returned.

## Periodic local runner

`scripts/ncm-live-check` builds the `vinylfox-ncm` test binary once and runs
the anonymous and authenticated live checks serially in one invocation. It
keeps the player's data directory untouched and uses a dedicated private
session file (`--credentials` or `VINYLFOX_NCM_CREDENTIALS`).
Relative paths start at the calling directory, even with `--workdir`.
Use dedicated directories for the session and logs. On POSIX, the runner
creates these directories with mode `0700` and rejects existing directories
with group or other access when writing to them.

```sh
# Sign in once from a private terminal to create or renew the dedicated session
scripts/ncm-live-check --login --credentials ~/.local/state/vinylfox-ncm-check/session

# Run the core anonymous + authenticated suite
scripts/ncm-live-check \
  --credentials ~/.local/state/vinylfox-ncm-check/session \
  --log-dir ~/.local/state/vinylfox-ncm-check/logs
```

Login can renew a cleared session. Replacing a signed-in session requires
`--force`. An unrecognized file or a symlink is refused even with `--force`.
The log directory holds `latest.txt`, `status.json` and the last 30 reports
named `ncm-live-YYYYMMDD-HHMMSSZ.log`.

The default `core` suite runs the anonymous catalog, content, public playback
and regional CDN checks followed by the signed-in library, cloud, browse,
lyrics, station and cloud-lyric checks. Add `--include-regional-api`,
`--include-gain`, `--include-experimental` or `--all` for the optional checks.

Exit codes:

- `0`: all executed checks passed.
- `1`: runner or build failure, invalid session file, missing test case or
  at least one failed check.
- `2`: no hard failures, but the dedicated session is missing or expired (the
  anonymous suite still runs; remaining authenticated checks are skipped once
  expiry is detected).
- `3`: no hard failures or re-auth needed, only non-auth `UNVERIFIED:` checks.

Pass `--mail-config <path>` (a `0600` TOML file with `host`, `port`,
`security = "starttls" | "ssl"`, `username`, `password`, `from` and `to`) to
send an SMTP alert for any non-zero check result, including failure to write
the local report. Verify SMTP settings without running live checks via
`--test-mail --mail-config <path>`.

A launcher can pass `--setup-error MESSAGE` to report a failure before a
checkout is ready. This skips Git, Cargo and live requests. Use a short
description safe to include in logs and mail.

## Review a sample

Select one check and give it a fresh absolute directory outside the workspace.

```sh
sample=$(mktemp -d)
VINYLFOX_NCM_CAPTURE="$sample" cargo test -p vinylfox-ncm live::anonymous::song_detail -- --ignored --nocapture
```

Use `live::anonymous::playlist` for the chart. For the other public samples
run the following in a fresh directory.

```sh
sample=$(mktemp -d)
VINYLFOX_NCM_CAPTURE="$sample" cargo test -p vinylfox-ncm live::content -- --ignored --test-threads=1
```

This captures the first track search page, album and artist song IDs, new
songs, new albums, recommended playlists, charts and the web lyric envelope.
Playlist creators are removed and lyric strings are replaced with a timed
placeholder before comparison. The check selects public fields
from the original JSON and compares decoding of the candidate and the original
before creating a file. An existing file is never overwritten. If replay
differs, check which field the parser needs and whether it is safe to retain.
Use synthetic cases for sensitive data.

Review the candidate for public catalogue IDs, names, durations, rights
and counts only. Keep representative rows, wire types, nesting, missing fields
and nulls. Exclude personal data, credentials, cookies, headers and signed
URLs. Copy the reviewed JSON
into `crates/ncm/tests/fixtures/`, update the corresponding offline expectations
and run `cargo test -p vinylfox-ncm` before committing.
