# Terminal probe checks

1. Build with `cargo build -p vinylfox`. Use a fresh data directory and an empty config file. Run `target/debug/vinylfox --config FILE --data-dir DIR` with `VINYLFOX_LOG` unset.
2. Quit with `q`. Read the `terminal probe` line in `DIR/log/latest.log` before the next run. Record the terminal version, `graphics`, `cell` (width x height in pixels), `background` (RGB), `colors` and `fallback`.
3. Repeat in a fresh tmux session started from the same terminal. Check `tmux=true`. The picker enables passthrough for the pane. Compare with the direct run at the same font size. An explicit pane background takes precedence inside tmux.
4. Switch between a dark and a light profile and restart. Compare `osc11` with the profile or pane color. With no usable color the default is black. With `fallback=true` the picker lacks a usable reply including cell size, so the logged dimensions may be estimates.
5. In Settings, change the three terminal options. Check that they show as pending until restart. Force a protocol different from `detected`, choose `light` and `16`, then restart. Check the override warning, the forced protocol, white background and 16 colors. Restore all three to `auto`.

Record each run as protocol / cell / RGB. Use a fresh session per emulator to avoid stale environment variables. For Windows Terminal, run the tmux check in WSL.

| Terminal | Direct | In tmux | Check |
| --- | --- | --- | --- |
| Kitty | | | Kitty with a cell reply |
| Ghostty | | | Kitty takes precedence over sixel |
| iTerm2 | | | No automatic Kitty selection with the iTerm2 session hints |
| WezTerm | | | Kitty and sixel excluded with WEZTERM_EXECUTABLE |
| Konsole | | | Kitty and sixel excluded with KONSOLE_VERSION |
| foot | | | Sixel when advertised with a cell size |
| Alacritty | | | Halfblocks without a graphics protocol |
| Windows Terminal | | | Truecolor with WT_SESSION |

## Reproducible reference readings

These use a simulated outer terminal on a Linux PTY. It answers the kitty query, reports sixel in DA1, sends `CSI 6;22;11 t` for the cell and ends with `CSI 0 n`. For the direct run it also answers OSC 11 with `rgb:1212/3434/5656`. In tmux set `window-style` to `bg=#123456`.

| Terminal | Direct | In tmux 3.8a |
| --- | --- | --- |
| PTY with kitty and sixel replies | Kitty / 11x22 / 18,52,86 | Kitty / 11x22 / 18,52,86 |

Withhold all replies for a second. Expect Halfblocks and black, then check that the first normal quit key works. Repeat with replies delayed by 1.03 seconds. Characters inside the kitty and background replies must not trigger actions.
