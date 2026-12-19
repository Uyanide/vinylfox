# NetEase catalogue checks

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

A failure prefixed with `UNVERIFIED:` identifies a missing catalogue
prerequisite. Check availability in the official client before replacing a
sample. Transport, service and schema failures need investigation.

## Review a sample

Select one check and give it a fresh absolute directory outside the workspace.

```sh
sample=$(mktemp -d)
VINYLFOX_NCM_CAPTURE="$sample" cargo test -p vinylfox-ncm live::anonymous::song_detail -- --ignored --nocapture
```

Use `live::anonymous::playlist` for the chart. The check selects public fields
from the original JSON and compares decoding of the candidate and the original
before creating a file. An existing file is never overwritten. If replay
differs, check which field the parser needs and whether it is safe to retain.
Use synthetic cases for sensitive data.

Review the candidate for public catalogue IDs, names, durations and rights
only. Keep wire types, nesting, missing fields and nulls. Exclude personal
data, credentials, cookies, headers and signed URLs. Copy the reviewed JSON
into `crates/ncm/tests/fixtures/`, update the corresponding offline expectations
and run `cargo test -p vinylfox-ncm` before committing.
