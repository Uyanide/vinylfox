# Playback checks for lyrics

Use a temporary data directory and a config with a test library, `ui.spectrum = false` and `lyrics.online = false`. Start with `cargo run -- --data-dir DIR --config FILE`. Use a track at least ten seconds long.

1. Put this UTF-8 text beside the audio file, with the same stem and the extension `.lrc`.

   ```text
   [00:00.00]Start
   [00:02.10]First
   [00:02.55]Second
   [00:03.00]
   [00:05.00]一行在窄窗口里需要换行的歌词
   [00:05.00]A line that wraps in a narrow window
   [00:08.00]End
   ```

   Put this translation beside it as `.trans.lrc`, with the same stem.

   ```text
   [00:02.10]第一句
   [00:08.00]结束
   ```

2. Play the track. The translations should sit under First and End, and disappear when 歌词翻译 is turned off in Settings. Both changes during second 2 should appear with the spectrum off. A music note should occupy the current row between seconds 3 and 5. Pause at second 5, quit, reopen and check the same highlight before resuming.
3. Resize Play across 85 and 86 terminal columns. Check the switch between stacked and side-by-side lyrics, then shorten the window to 16 rows. Side by side keeps the current line; stacked leaves the lyrics out. Check the card on Local: the English line wraps between words. Seeking backward, repeating and moving to a track without lyrics must follow the heard position. A progress preview must leave the highlight alone.
4. Edit the sidecar while playing. Open the lyrics window with `y`, press `u` to clear matching cache entries and check the edited text. Reopen the window and choose the sidecar with Enter. Press `(` repeatedly, quit at once and verify the offset after restart. Press `)` to delay it. Choose automatic and verify that the pin and its offset clear.
5. For a network check, enable online lyrics in Settings with public test tags. This sends track metadata to lyric services. Skip tracks while responses are pending. Late results must never appear on the next track. Search with `/`, close and reopen during a request, then choose a result. Disable online lyrics and restart. The chosen text should remain available. Clear it and check that local lyrics take priority.
