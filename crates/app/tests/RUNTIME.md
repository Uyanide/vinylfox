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
