# Terminal probe checks

Linux under niri: `scripts/terminal-matrix` runs the Linux rows and the cover checks, saving screenshots and `results.md` to `target/terminal-matrix/`. It opens windows in the four corners of the running desktop; keep that workspace in view, as a hidden window may miss the probe timeout. The steps below cover the rest.

1. Build with `cargo build -p vinylfox`. Use a fresh data directory and an empty config file. Run `target/debug/vinylfox --config FILE --data-dir DIR` with `VINYLFOX_LOG` unset.
2. Quit with `q`. Read the `terminal probe` line in `DIR/log/latest.log` before the next run. Record the terminal version, `graphics`, `cell` (width x height in pixels), `background` (RGB), `colors` and `fallback`.
3. Repeat in a fresh tmux session started from the same terminal. Check `tmux=true`. The picker enables passthrough for the pane. Compare with the direct run at the same font size. An explicit pane background takes precedence inside tmux.
4. Switch between a dark and a light profile and restart. Compare `osc11` with the profile or pane color. Without a reply, expect `[28, 28, 28]` in the log. In 16 colors `auto` keeps the terminal background. With `fallback=true` the cell size is estimated. A valid OSC 11 reply still supplies the background.
5. In Settings, change the three terminal options. Check that they show as pending until restart. Force a protocol different from `detected`, choose `light` and `16`, then restart. Check the override warning, the forced protocol, ANSI 0 text on ANSI 15 and 16 colors. Restore all three to `auto`.

Record each run as protocol / cell / OSC 11 RGB. In truecolor the logged `background` differs by one blue step when the canvas matches the reply. Use a fresh session per emulator to avoid stale environment variables. For Windows Terminal, run the tmux check in WSL.

Linux rows: niri 26.04, 11 pt, output scale 1, tmux 3.8a. macOS rows: macOS 27.0.1, Retina display (scale 2), tmux 3.8a. "Also": other protocols that work when forced.

| Terminal | Direct | In tmux | Check |
| --- | --- | --- | --- |
| Kitty 0.51.1 (Linux) | Kitty / 9x20 / 29,31,33 | Kitty / 9x20 / 29,31,33 | Kitty with a cell reply |
| Kitty 0.51.1 (macOS) | Kitty / 14x25 / 0,0,0 | Kitty / 14x25 / 0,0,0 | Kitty with a cell reply |
| Ghostty 1.4.0 (Linux) | Kitty / 9x20 / 29,31,33 | Kitty / 9x20 / 29,31,33 | Kitty takes precedence over sixel |
| Ghostty 1.4.0 (macOS) | Kitty / 17x37 / 30,30,46 | Kitty / 17x37 / 30,30,46 | Kitty takes precedence over sixel |
| iTerm2 3.7.10 | Sixel / 14x34 / 21,25,30 | Sixel / 14x34 / 21,25,30 | No automatic Kitty selection with the iTerm2 session hints. The cell reply is in points (7x17); `ReportCellSize` scales it. Also: iTerm2 |
| Terminal.app 2.15 | Halfblocks / 7x15 / 33,39,51 | Halfblocks / 7x15 / 33,39,51 | No cell reply (`fallback=true`). Prints the kitty query as text, which the first frame must not leave behind |
| WezTerm 20260716 | Iterm2 / 9x20 / 29,31,33 | Iterm2 / 9x20 / 29,31,33 | Kitty and sixel excluded with WEZTERM_EXECUTABLE. Also: sixel |
| Konsole 26.12.0 | Halfblocks / 9x20 / 0,0,0 | Halfblocks / 9x20 / 0,0,0 | Kitty and sixel excluded with KONSOLE_VERSION. Also: sixel, iTerm2 |
| foot 1.28.0 | Sixel / 9x20 / 29,31,33 | Sixel / 9x20 / 29,31,33 | Sixel when advertised with a cell size |
| Rio 0.5.32 | Kitty / 8x16 / 29,31,33 | Kitty / 8x16 / 29,31,33 | Kitty with a cell reply. Also: sixel, iTerm2 |
| xterm 414 | Sixel / 9x20 / 29,31,33 | Sixel / 9x20 / 29,31,33 | Sixel with `-ti vt340 -fa monospace` (without `-fa` CJK shows as boxes). 16 colors under `TERM=xterm` |
| Alacritty 0.17.0 | Halfblocks / 9x22 / 29,31,33 | Halfblocks / 9x22 / 29,31,33 | Xvfb, default font. No `CSI 16 t` reply. Light profile reports 250,250,250 with `fallback=true` |
| Windows Terminal | | | Truecolor with WT_SESSION |
| Windows Console Host | | | Replies only where conhost injects them as key records |

On a dark profile force `light`, then on a light profile force `dark`. Check the text, table headers, hover and input cursor in both truecolor and 256 colors. With `auto` and an OSC 11 reply, check that a custom foreground survives and the 256-color background stays on the profile color, even for a color outside the cube such as #123456.

## Reproducible reference readings

These use a simulated outer terminal on a Linux PTY. It answers the kitty query, reports sixel in DA1, sends `CSI 6;22;11 t` for the cell and ends with `CSI 0 n`. For the direct run it also answers OSC 11 with `rgb:1212/3434/5656`. In tmux set `window-style` to `bg=#123456`.

| Terminal | Direct | In tmux 3.8a |
| --- | --- | --- |
| PTY with kitty and sixel replies | Kitty / 11x22 / 18,52,86 | Kitty / 11x22 / 18,52,86 |

Start the player as the first command of a detached tmux session. Attach from the simulated terminal after 150 ms. Expect `retried=true` and the same result as in an attached session. Delay each outer probe reply by 600 ms in an attached session. The duplicate reply must leave Play in view and the next `q` must quit.

With the pane colors inherited, answer tmux's own color queries after 60 ms and the player's passthrough queries after 80 ms. Expect both colors and `retried=false`. Withhold the passthrough replies entirely and expect Halfblocks with the pane colors after about one second.

Send only OSC 11 and DSR with a PTY of 150x42 cells and 1350x840 pixels. Expect Halfblocks / 9x20 / 18,52,86 and `fallback=true`.

Withhold all replies for a second. Expect Halfblocks and the same background fallback as above, then check that the first normal quit key works. Repeat with replies delayed by 1.03 seconds. Characters inside the kitty and background replies must not trigger actions.

## Cover rendering

Use a fresh library with four playable tracks long enough to pause. Give the first two identical cover bytes, the third a landscape image and the fourth no art. For example, copy untagged audio into three directories and place a cover.jpg in each of the first two directories. Disable online lyrics. Start at 150 columns by 42 rows.

Run these checks once per supported protocol below. Set `terminal.graphics` and restart for each run. Confirm the selected protocol in the log.

1. Play the first track, pause, then visit Local and Play. Both show a centered cover. Advance to the second track. The cover stays in place without flashing. Skip rapidly among tracks and stop on the third. The landscape image fits with its aspect intact. On the fourth, Play leaves the square blank.
2. With the third track paused, make the window narrower and shorter, then restore it. Check the image fits at each size and returns after the slot disappears. Press `ctrl+l` and check that the screen clears and the cover returns. In tmux repeat after reattaching from a new terminal.
3. On Play, open and close Help. Trigger a notice over the image, e.g. adjust the lyric offset with `)` on a track with timed lyrics in a narrow window. Check the overlap against the table during and after the notice. Help on Local leaves the separate card visible.
4. With the first track paused, make the terminal's font smaller, then larger, then restore it, on Play and on Local. Each time the square cover fills its slot without blank rows or columns, no part of it stays outside, and it returns to its first size. Sixel and iTerm2 covers may blank for a moment. The script does this except in foot and xterm, which it gives no way to change the font; its `font changes` column gives the cells and pixels after each change, or `no change` when the emulator ignored it. In tmux repeat on one emulator.
5. Toggle 封面 in Settings. On a narrow Play page with stacked lyrics, disabling it makes more room for lyrics. Re-enable it while paused and check the same image returns without a track change.

| graphics | Expected while a window overlaps |
| --- | --- |
| `kitty` | Only covered cells disappear. Closing the window restores the placeholders. |
| `sixel` | The entire image disappears and returns when clear. |
| `iterm2` | The entire image disappears and returns when clear. |
| `halfblocks` | Only covered cells disappear. Repeat with `terminal.colors` set to `truecolor`, `256` and `16`. Expect RGB, indexed colors and a blank slot respectively. |

## Cover accent

Use five tracks with red, blue, green, gray and absent covers. Set `terminal.colors` to `truecolor`. Repeat on a dark and a light background with the matching `terminal.background` setting.

1. With no track and `ui.accent` unset, check the tabs use bright blue (12) on a dark background and blue (4) on a light one. Play each track in turn. On Play and Local check that the tabs, title, keys, meters and selection change together with the cover. The selection text should remain readable. Gray and absent covers give the configured accent.
2. Pause on a colored cover. Toggle 封面配色 in Settings and check the dialog changes color immediately. Leave it on, turn off 封面 and restart. Change tracks and check the accent still follows the hidden cover.
3. Repeat with `terminal.colors` set to `256` and then `16`, restarting each time. Expect an approximate cover color in 256 colors and the configured accent throughout in 16 colors.
