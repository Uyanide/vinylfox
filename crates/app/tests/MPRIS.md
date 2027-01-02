# Linux media controls

The automated test runs the main loop with the engine test output. Run it on an isolated bus with `dbus-run-session -- cargo test --locked --lib mpris_round_trip -- --ignored`.

`check media` guides through the steps on the controls themselves and judges them. From source: `cargo build --locked --bins --example check`, then `target/debug/examples/check media`.

For the desktop check, use a KDE Plasma or GNOME session with playerctl installed. Put two tracks longer than 30 seconds with distinct titles and covers in a temporary music directory. Include a multi-artist track. Set `library.roots` in a temporary config to the absolute path of that directory.

1. Run `cargo run --locked -- --config FILE --data-dir "test #雪"` in a fresh directory under the workspace root. Open the local library with `5` and start the first track with Enter.
2. Run `playerctl -l` in a second terminal and set `P` to the listed `vinylfox.instance<PID>`. Check `playerctl -p "$P" metadata` for the title, artists, album, length and an escaped file URL. Compare with the desktop media panel. Check that the cover appears and the clock advances.
3. Run `playerctl -p "$P" pause` twice. The clock should stay still. Run `playerctl -p "$P" position 7` and check for 0:07 in the panel and player. Resume with the play/pause media key. Seek with the arrow keys, the player's progress bar and the desktop slider. Both clocks should follow each jump.
4. Use the next and previous media keys. Check that the title and cover follow the selection. Previous after three seconds should restart the track. Use the stop key and check `playerctl -p "$P" status` for `Stopped`.
5. Start another instance with a second data directory. Both names should appear. Verify that controls addressed to one leave the other alone. Disable 系统媒体控制 in the first instance's settings. Only after restarting should its name disappear.
6. With controls enabled, start with `DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent`. Check for a warning in the log, normal playback and a clean quit with `q`.
