# Windows media controls

Run in a Windows 11 desktop session from Windows Terminal. From the test pack, read `cargo run --locked --` as `.\vinylfox.exe` and use the pack's `audio\music` as the music directory. From source, run every step in a debug build, then with `--release` added to `cargo run`.

Put two tracks longer than 30 seconds with distinct titles and covers in a temporary music directory. Include a multi-artist track. Set `library.roots` in a temporary config to the absolute path of that directory, in single quotes so TOML takes the backslashes as written (`roots = ['C:\pack\audio\music']`). Have headphones with media buttons at hand, such as Bluetooth headphones.

1. Run `cargo run --locked -- --config FILE --data-dir "test #雪"` in a fresh directory. Open the local library with `5` and start the first track with Enter.
2. Open the media flyout with a volume key or in the quick settings (Win+A). Check the title, artists and cover, and record the app name and icon it shows.
3. Press the flyout's pause and play buttons. The player should follow, and the flyout's button should match the player. Press the keyboard's play/pause key twice.
4. The flyout shows no timeline, for any app. In a second Windows PowerShell 5.1 tab, run `powershell -ExecutionPolicy Bypass -File smtc-session.ps1` (from the pack's `app` folder or `crates/app/tests`). It should list the app's ID, title, artists, album, and a position and end matching the player, then accept a seek, and the player should jump to 0:07. Seek with the arrow keys in the player and run it again: the position should follow the jump.
5. Press the flyout's next, then previous. The title and cover should follow the selection. Previous after three seconds should restart the track.
6. Make the headphones the output. Use their play/pause and next controls. Switch the default output in Settings > System > Sound while playing. Playback should follow the new device without pausing. Then disconnect the device that plays. Playback should pause on the remaining output and resume only by hand.
7. Quit with `q`. The app should leave the flyout. `test #雪\log\latest.log` should show no shutdown budget warning.
8. Disable 系统媒体控制 in the settings and restart. The app should not appear in the flyout, and the play/pause key should leave it alone.
