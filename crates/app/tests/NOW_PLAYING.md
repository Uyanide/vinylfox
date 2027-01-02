# macOS media controls

Run every step twice: in a debug build, then with `--release` added to `cargo run`. Debug builds check Objective-C message types and null receivers that release builds skip.

`check media` guides through the steps on the controls themselves and judges them. From source: `cargo build --locked --bins --example check`, then `target/debug/examples/check media`.

Put two tracks longer than 30 seconds with distinct titles and covers in a temporary music directory. Include a multi-artist track. Set `library.roots` in a temporary config to the absolute path of that directory. Have Bluetooth headphones with media buttons at hand, such as AirPods.

1. Run `cargo run --locked -- --config FILE --data-dir "test #雪"` in a fresh directory under the workspace root. Open the local library with `5` and start the first track with Enter.
2. Open the Now Playing module in Control Center and in the menu bar. Check the title, artists, album and cover. The elapsed time should keep advancing with the menu left open.
3. Press F8 twice. The clock should stop, then resume. Drag the Control Center slider to about 0:07 and check that the player jumps there. Seek with the arrow keys in the player. Control Center should follow each jump.
4. Press F9, then F7. The title and cover should follow the selection. F7 after three seconds should restart the track. While the first track is playing with shuffle and repeat off, drag the Control Center slider all the way to the right. The second track should start. Return to the first track for the headphone test.
5. Connect the headphones and make them the output. Use their play/pause and next controls. Then take them off or disconnect them. Playback should pause on the built-in output and resume only by hand. Switch the default output in System Settings > Sound while playing. Playback should follow the new device without pausing.
6. Quit with `q`. The app should leave Now Playing. The log should show no shutdown budget warning.
7. Disable 系统媒体控制 in the settings and restart. The app should not appear in Now Playing, and F8 should leave it alone.
