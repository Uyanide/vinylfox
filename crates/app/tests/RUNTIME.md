# Platform runtime checks

What differs by operating system outside media controls and the terminal probe. Prepare the music directory and config as in the media control steps (`SMTC.md`). After each quit, read `DIR\log\latest.log` before starting again: the next run keeps only one previous log.

## Windows

Run from Windows Terminal in PowerShell. From the test pack, read `cargo run --locked --` as `.\vinylfox.exe`.

1. Start with `--config FILE --data-dir DIR` and play a track. Close the Windows Terminal tab. The log should end with `quit: console close` and show no shutdown budget warning. Repeat, quitting with Ctrl-Break instead (`quit: Ctrl-Break`).
2. Start again and play a track. Sign out of Windows. After signing in, the log should end with `quit: session end`.
3. Start once with neither `--config` nor `--data-dir`. The log and database should be in `%LOCALAPPDATA%\vinylfox`, and a changed setting in `%APPDATA%\vinylfox\config.toml`. Start a second instance from another tab. It should refuse with a message naming the data directory.
4. In a second PowerShell, hold the config open without delete sharing: `$f = [IO.File]::Open("$env:APPDATA\vinylfox\config.toml", 'Open', 'Read', 'Read')`. Change a setting. A notice should report the failed save. Run `$f.Close()` and change it again. It should save.
5. With the library synced, respell its root in the config with other letter case and a lowercase drive letter, such as `'c:\PACK\Audio\MUSIC'`, and restart. The library should keep its tracks, with no lost tracks to relink.
6. With the app running on the library, in Explorer move a track into a new folder, rename the folder, delete it and undo the delete. The library should follow each change within a few seconds. Then fill a folder with a hundred copies (`1..100 | % { Copy-Item one.flac "bulk\$_.flac" }` in the music directory, after `mkdir bulk`) and delete the folder. The library should end with the tracks it started with.
7. Create a file whose name is not valid Unicode: `[IO.File]::Copy("one.flac", "bad" + [char]0xD800 + ".flac")` in the music directory. The sync should skip it with a line in the log and keep the other tracks.

## macOS

Keep the app running on the library and make the changes in Finder. Each should show within a few seconds without a rescan.

1. Give a track and its folder decomposed names (NFD), and add a CUE sheet and an `.lrc` whose names for the audio are composed (NFC). Python's `unicodedata.normalize` writes either form. The sheet should split its file and the lyrics should show.
2. Add a track to the favorites and rename its folder. It should stay a favorite. Move the folder out of the library: the favorite is marked 文件缺失. Move it back: the mark goes.
3. Fill a folder with a hundred copies of a track, rename the folder, then delete it. The library should end with the tracks it started with.
4. Change only the letter case of a file name. The library should keep one track for it.
5. Play a track and close the terminal window. The log should end with `quit: terminal closed`, and no process of the app should be left.
6. Leave with `Q` while a track plays, and close the terminal window. The track, the media keys and Now Playing should go on. Put another build at the same path and start it: it should show the same track at the same position after a short gap, and Now Playing should still control it. End with the `kill` command.

## Linux

1. Install the user service (`assets/`) with the path of the build and start it. Attach and play a track. Replace the build and attach again: `systemctl --user status` should show the same main PID and the service active, with the track going on.
2. Quit with `q`: the service should be inactive, not failed. Start it again and use the `kill` command: the same.
