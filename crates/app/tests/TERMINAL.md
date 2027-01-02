# Terminal probe checks

`check terminal` (`MANUAL.md`) guides through the checks and prints the reading: protocol / cell / background RGB. Under niri `scripts/terminal-matrix` runs the Linux rows and the cover checks alone, saving screenshots and `results.md` to `target/terminal-matrix/`. It opens windows in the four corners of the running desktop; keep that workspace in view, as a hidden window may miss the probe timeout.

Use a fresh session per emulator to avoid stale environment variables, and the same font size directly and in tmux. In truecolor the background printed differs from the reply to OSC 11 by one blue step when the canvas matches it. Without a reply it is 28,28,28; with `fallback: true` the cell size is estimated. An explicit pane background takes precedence inside tmux. For Windows Terminal, run the tmux check in WSL.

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

## Reproducible reference readings

These use a simulated outer terminal on a Linux PTY. It answers the kitty query, reports sixel in DA1, sends `CSI 6;22;11 t` for the cell and ends with `CSI 0 n`. For the direct run it also answers OSC 11 with `rgb:1212/3434/5656`. In tmux set `window-style` to `bg=#123456`.

| Terminal | Direct | In tmux 3.8a |
| --- | --- | --- |
| PTY with kitty and sixel replies | Kitty / 11x22 / 18,52,86 | Kitty / 11x22 / 18,52,86 |

Start the player as the first command of a detached tmux session. Attach from the simulated terminal after 150 ms. Expect `retried=true` and the same result as in an attached session. Delay each outer probe reply by 600 ms in an attached session. The duplicate reply must leave Play in view and the next `q` must quit.

With the pane colors inherited, answer tmux's own color queries after 60 ms and the player's passthrough queries after 80 ms. Expect both colors and `retried=false`. Withhold the passthrough replies entirely and expect Halfblocks with the pane colors after about one second.

Send only OSC 11 and DSR with a PTY of 150x42 cells and 1350x840 pixels. Expect Halfblocks / 9x20 / 18,52,86 and `fallback=true`.

Withhold all replies for a second. Expect Halfblocks and the same background fallback as above, then check that the first normal quit key works. Repeat with replies delayed by 1.03 seconds. Characters inside the kitty and background replies must not trigger actions.

## Covers under a window

| graphics | Expected while a window overlaps |
| --- | --- |
| `kitty` | Only covered cells disappear. Closing the window restores the placeholders. |
| `sixel` | The entire image disappears and returns when clear. |
| `iterm2` | The entire image disappears and returns when clear. |
| `halfblocks` | Only covered cells disappear. In 16 colors the slot stays blank. |
