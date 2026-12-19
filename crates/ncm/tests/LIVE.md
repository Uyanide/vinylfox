# NetEase service checks

Run from the workspace root with HTTPS access to `music.163.com` and
`interfacepc.music.163.com`. The anonymous checks use an in-memory identity.
They ignore `VINYLFOX_NCM_CREDENTIALS` and leave the player's data alone.

```sh
cargo test -p vinylfox-ncm live::anonymous -- --ignored --nocapture
```

- `song_detail` looks up two public songs. Both need catalogue entries. A
  listing can have metadata even when the listener has no playback rights.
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

Search checks all four groups at the player page size, continues track
results when available and opens an album, artist and playlist. Browse
opens a recommendation, a chart and a new album, checks new songs and
follows the album continuation. Artwork must decode at the requested size.
Lyrics fetches a candidate by title and artist. For each translated sample
the check reports how many nonempty translation groups the player displays
with its 500 ms window. Identical original and translated lines can reduce
this count. No lyric text is printed.

## Account content and stations

Reuse the dedicated session from QR login. Run these commands separately
and keep the same file throughout. The account needs a liked song, another
playlist, a saved album, personalization enabled and a playable first
cloud upload with embedded line-synced lyrics.

```sh
cargo test -p vinylfox-ncm live::authenticated -- --ignored --nocapture --test-threads=1
cargo test -p vinylfox-ncm live::stations -- --exact --ignored --nocapture --test-threads=1
cargo test -p vinylfox-ncm live::stations_heart_continuation -- --exact --ignored --nocapture --test-threads=1
```

The account checks open the liked list and other collections, resolve
the upload, read its CDN audio header and compare the embedded text with
the player's parsed lyric document. They open personal recommendations
and repeat the translation measurement with desktop lyrics. At least one
sample must use flattened YRC with an aligned YTLRC translation.
The station checks require a fresh song in the next batch of each radio
mode. The separate heart mode probe keeps the liked song as the starting
seed and advances the cursor to the last recommendation. It tests a
candidate service behavior outside the player's station directory.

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
