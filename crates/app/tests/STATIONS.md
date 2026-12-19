# Station playback on a real device

Use a build with a station provider and a fresh data directory. With only the local provider, check that `6` shows the empty 发现 page and skip the remaining steps.

1. In 设置 open 账号 and sign in if the station requires it. On Unix check that each file in the data directory's `credentials` folder has mode `0600`. Keep file contents private.
2. Enable shuffle and repeat-all. On 发现 select a station and start it. On 队列 watch the tail grow as playback approaches it. Listen through a batch boundary. Check for an extra pause or a cut, and check that playback follows the displayed order.
3. Put a local track on 待播. It should play next and return to the station. Enable repeat-one for one boundary and check that the track repeats. Switch back to repeat-all.
4. Quit with more tracks remaining. Restart with the same data directory. Check the station name, paused position and remaining order, then resume and listen past the saved tail.
5. Press `x` on 队列. The current track should continue, the fetched list should remain and shuffle should apply again. Start another source and verify the station never appends to it.
