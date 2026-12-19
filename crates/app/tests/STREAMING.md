# Streaming on a real device

Run the shipping player with a private test `--data-dir`, a test `--config`
and a real audio output. Use the same paths on restart. Set a nonzero cache
budget large enough for several songs. Include a local song in the library.
Use the default keys below or check `?` for overrides. Run each section with
a provider that offers the corresponding feature. A saved queue containing
remote tracks also works for playback checks before browsing is available.

## Account

1. Open 设置 with `,` and select 账号. Start sign-in, cancel and check that
   the prompt disappears. Repeat and complete sign-in. Check the progress
   feedback and account name. Keep the screen private throughout login.
2. Quit with `q` and restart. Check the same name before making any request.
   Sign out, restart and check 未登录. Sign back in for personal content.
3. Expire the test session from the official client. Refresh a personal
   collection. Check the sign-in notice and account state. Sign in again
   and retry. A single restricted song should leave the account signed in.

## Finding and queuing music

1. In 搜索 (`3`) select the provider with `tab` and search with `/`. Expand
   a group with `v` and move beyond the first page. Check continuity. Open
   an album, artist or playlist and play a track. Check its position in 队列
   (`2`) against the list.
2. Open 发现 (`6`), enter a collection and use `a` on a different song.
   Check 待播 and listen through the insertion and return to the source.
   Check that moving between sections keeps results in the right section.

## Playback

1. Play two uncached tracks from different albums. On 播放 (`1`) check the
   source and actual codec. Check bit depth and sample rate for lossless
   audio when available. For lossy audio watch the live bitrate after the
   first second. The whole-track average can appear on cached replay.
2. Seek both ways with `left` and `right`. Check the heard position and
   synchronized lyrics. Listen across a natural transition for a cut or
   extra pause. Verify title, cover, lyrics and sound change together.
3. Let a track finish. Disconnect the network and replay it, then restart
   offline and resume. Seek near the end. Pick a fresh uncached track and
   check the failure notice. Reconnect and retry.
4. Disconnect during another uncached track and seek beyond buffered audio.
   Check that controls respond during the stall and playback either recovers
   on reconnect or reports failure. Quit during a pending load as well.
5. Pick a denied or preview-only track directly. Check for an unavailable
   notice and silence. Let the queue reach it between playable tracks and
   check that playback continues past it without playing a preview.

## Stations

1. Enable shuffle and repeat-all. On 发现 start a station. Watch the tail grow
   in 队列. Listen across a batch boundary for a cut or extra pause and check
   that playback follows the displayed order.
2. Put a local track on 待播. It should play next and return to the station.
   Enable repeat-one for one boundary and check that the track repeats.
   Switch back to repeat-all.
3. Quit with tracks remaining. Restart and check the station name, paused
   position and remaining order. Resume and listen past the saved tail.
4. Press `x` on 队列. The current track should continue, the fetched list
   should remain and shuffle should apply again. Start another source and
   verify that the station never appends to it.
