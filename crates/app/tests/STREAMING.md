# Streaming on a real device

Run the shipping player with a private test `--data-dir`, a test `--config`
and a real audio output. Use the same paths on restart. Set a nonzero cache
budget large enough for several songs. Include a local song in the library.
Use the default keys below or check `?` for overrides. Run each section with
a provider that offers the corresponding feature. Enable online lyrics and
cover display for the content checks.

From the workspace root, keep this shell open across restarts.

```sh
trial=$(mktemp -d)
touch "$trial/config.toml"
cargo run -p vinylfox -- --config "$trial/config.toml" --data-dir "$trial/data"
```

## NetEase settings

1. Open 设置 with `,` and select 网易云. Set 音质 (`ncm.quality`) to
   `standard`, toggle 地区解锁 (`ncm.region_unblock`) and enter a test IPv4
   address in 地区 IP (`ncm.real_ip`). Verify 重启后生效 beside changed
   settings. Reverting a change should clear its marker.
2. Restart and confirm saved values with no pending markers. Clear 地区 IP,
   check 未设置, restart and verify it persists. Test a known region-sensitive
   song with the switch off and on across restarts. Use `ctrl+r` to request
   fresh audio. An unrestricted song cannot establish a regional effect.
3. Finish a standard track, then change 音质 to `lossless` and restart.
   With sufficient rights, press `ctrl+r` on that track to restart from the
   network. Confirm the actual codec, then test offline replay after it
   finishes. Ordinary replay uses the best available cached copy.

## Account

1. Open 设置 with `,` and select 网易云 then 账号. Start sign-in, cancel
   and check that the prompt disappears. Repeat and complete sign-in. Check
   the progress feedback and account name. Keep the screen private throughout login.
2. Quit with `q` and restart. Check the same name before making any request.
   Sign out, restart and check 未登录. Sign back in for personal content.
3. Expire the test session from the official client. Refresh a personal
   collection. Check the sign-in notice and account state. Sign in again
   and retry. Repeat by opening or refreshing 私人雷达 from 个性化歌单 as the
   first fresh request after expiry.
   Verify that anonymous recommendations never appear as personal results.
   A single restricted song should leave the account signed in.
4. Sign out. In a private terminal supporting bracketed paste, open the QR
   prompt and paste `MUSIC_U=invalid`, then try an invalid bare value in a
   fresh prompt. Check that neither attempt displays the value or installs
   an account, including after restart. Paste only the valid MUSIC_U value
   for a test account in a fresh prompt. Confirm the name and restart.
   Keep the value out of commands, recordings and logs. Clear the clipboard.
5. On Unix check permissions after login, restart and sign-out. Expect
   `drwx------` for the new directory and `-rw-------` for each file.

```sh
ls -ld "$trial/data/credentials" "$trial/data/credentials/"*
```

## Finding and queuing music

1. In 搜索 (`3`) select the provider with `ctrl+t` and search with `/`. Expand
   a group with `v` and move beyond the first page. Check continuity. Open
   an album, artist or playlist and play a track. Check its position in 队列
   (`2`) against the list.
2. In 发现 (`6`) select a category. Check that only its preview appears.
   Enter a collection and use `a` on a different song. Check 待播 and
   listen through the insertion and return to the source. Use `tab` to
   move between panes and `esc` to return one level at a time. At 60
   columns only the focused pane should be visible.
3. Press `u` on a category and then inside a playlist. Check that the
   preview shows 加载中 in place of its rows, the hint stays u 刷新,
   and the cursor follows the same item
   after a reorder. Disconnect and retry. The old list and playing queue
   should survive the error.

## NetEase content

1. Signed out, search for Adele. Open a track, an album, an artist's hot
   tracks and a playlist separately. Return with `esc` and check that the
   selection stays on the result. Expand tracks and use `G` to fetch more.
2. On 发现 enter 排行榜. Move between charts in the left pane and check
   that the tracks follow the selected chart. Enter one, move down, go
   back and revisit it. Check the cursor position. Repeat with 推荐歌单.
   Play a track from 新歌速递. Enter 新碟上架 and reach the last row to
   fetch more albums. Open a later album.
   The personal sections should prompt for sign-in.
3. On 播放 check the cover on both the card and full page. Switch tracks with a
   slow cover download and check that the empty slot appears until the new
   image arrives. Compare line changes on a translated track to the audio.
   On a tagged local track open lyrics with `y`, search with `/`, select 网易云音乐 with `ctrl+t` if
   needed, submit with `enter` and apply a result. Verify that the selected lyrics survive replay.
4. Sign in. On 歌单 (`4`) check that the account's liked list leads its group.
   Move into the liked list, switch pages and return. Check that the cursor
   and tracks remain visible without loading again.
   Open a created playlist, a subscription, a saved album and 音乐云盘.
   Refresh with `u`. Play a private upload with embedded lyrics. Check that
   the local like key changes only local Favorites.
5. On 发现 play from 每日推荐, then open a 个性化歌单.
   Repeat the translated track check after clearing its lyric cache with
   `y` then `u`. Run the station checks below for 私人漫游, 熟悉的歌 and
   新发现. If personalization is disabled and the batch is empty, check
   that the notice explains where to enable it.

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

## Build without NetEase

With the default build, add a NetEase track to 待播 using `a` and quit.
Reopen the same test data with the provider disabled.

```sh
cargo run -p vinylfox --no-default-features -- --config "$trial/config.toml" --data-dir "$trial/data"
```

On 队列 (`2`) allow enough width for 来源. Check the stored title and
未知来源. Verify that navigation and quit work. Restart the default build
and check that the same row shows 网易云音乐.
