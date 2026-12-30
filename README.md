<div align="center">

<img src="assets/icon/icon.svg" width="96" alt="">

# VinylFox

现代化的 TUI 本地曲库和第三方流媒体播放器, 支持网易云音乐.

Linux · macOS · Windows

</div>

<table>
<tr>
<td><img src="assets/screenshots/play-mocha.webp" alt="播放页, 深色"></td>
<td><img src="assets/screenshots/play-latte.webp" alt="播放页, 浅色"></td>
</tr>
<tr>
<td><img src="assets/screenshots/queue-mocha.webp" alt="队列页, 深色"></td>
<td><img src="assets/screenshots/queue-latte.webp" alt="队列页, 浅色"></td>
</tr>
</table>

<details>
<summary>更多截图</summary>

<table>
<tr>
<td><img src="assets/screenshots/search-mocha.webp" alt="搜索页, 深色"></td>
<td><img src="assets/screenshots/search-latte.webp" alt="搜索页, 浅色"></td>
</tr>
<tr>
<td><img src="assets/screenshots/local-mocha.webp" alt="本地页, 深色"></td>
<td><img src="assets/screenshots/local-latte.webp" alt="本地页, 浅色"></td>
</tr>
</table>

</details>

## 特性

- **本地与在线**: 本地文件和流媒体音乐共用一套队列, 歌单和搜索界面; 同一歌单里可以混放.
- **播放**: 无缝衔接, ReplayGain 响度均衡, 插播, 重启后从上次的位置继续.
- **本地曲库**: 自动跟踪文件变化, 支持常见无损和有损格式以及 CUE 分轨.
- **搜索与筛选**: 支持拼音, 首字母, 简繁互通和日文罗马音; 筛选条件可存为智能歌单.
- **歌词**: 支持翻译和逐行或逐字高亮, 可读取本地歌词或在线匹配. 用滚轮浏览, 点击跳到句首, 按 `[` / `]` 跳到上一句或下一句.
- **网易云音乐**: 搜索, 排行榜, 每日推荐, 电台, 收藏, 云盘; 已缓存的曲目可离线播放.
- **界面**: 专辑封面, 随封面变化的配色, 实时频谱; 支持鼠标, 也可全键盘操作, 按键可自定义.
- **系统集成**: 支持媒体键和系统媒体面板 (MPRIS, SMTC, Now Playing); 可在 Discord 个人资料上显示正在播放的曲目 (默认关闭).

## 安装

### 预编译二进制

可从 [Github Releases](https://github.com/Uyanide/vinylfox/releases) 界面下载发行包.
目前提供 Linux x86_64, Windows x86_64, macOS arm64 三平台的预编译二进制.

> [!NOTE]
>
> macOS arm64 的发行文件仅有 ad-hoc 签名, 且下载的文件可能会被标记
> `com.apple.quarantine` 属性, 无法直接启动. 可在校验文件完整性后通过以下命令去除该属性:
>
> ```bash
> xattr -d com.apple.quarantine /path/to/vinylfox
> ```
>
> 或在系统设置中选择"仍然打开".

### 包管理器

#### AUR

可通过 [vinylfox-bin](https://aur.archlinux.org/packages/vinylfox-bin) 包安装:

```bash
git clone https://aur.archlinux.org/vinylfox-bin.git
cd vinylfox-bin
makepkg -si
```

### 从源码构建

需要 [Rust](https://rustup.rs) 1.91 或更高版本, C 编译器和 CMake. Linux 还需要 PipeWire, ALSA 和 libclang 的开发文件:

```bash
# Debian / Ubuntu
sudo apt install build-essential cmake pkg-config libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libclang-dev

# Arch Linux
sudo pacman -S --needed base-devel cmake libpipewire alsa-lib clang
```

```bash
git clone https://github.com/Uyanide/vinylfox.git
cd vinylfox
cargo install --locked --path crates/app
```

不需要流媒体集成时, 可加上 `--no-default-features`.

## 使用

运行 `vinylfox`, 按 `,` 打开设置, 在「曲库」中添加音乐目录, 或在「网易云」中登录.

| 按键            | 作用                                    |
| --------------- | --------------------------------------- |
| `1` - `6`       | 切换页面                                |
| `p` `<` `>`     | 播放/暂停, 上一曲, 下一曲               |
| `←` `→`         | 快退, 快进                              |
| `-` `=`         | 音量                                    |
| `s` `r` `l`     | 随机, 循环, 收藏                        |
| `enter` `a` `A` | 播放, 插播, 加入歌单                    |
| `/`             | 在搜索页输入关键词                      |
| `?`             | 全部按键                                |
| `q`             | 退出并停止播放                          |
| `Q`             | 离开界面, 在后台继续播放 (Linux, macOS) |

封面在支持 Kitty, Sixel 或 iTerm2 图像协议的终端中显示为图片, 其他终端用色块代替. 频谱需要 truecolor 支持.

### 后台播放

在 Linux 和 macOS 上, 播放器可以脱离终端运行. 再次运行 `vinylfox` 就会回到它的界面, 也可以同时在多个终端中打开.

| 命令                  | 作用                                           |
| --------------------- | ---------------------------------------------- |
| `vinylfox background` | 在后台启动播放器, 或让正在运行的播放器留在后台 |
| `vinylfox headless`   | 不使用终端, 在前台运行, 适合由服务管理器启动   |
| `vinylfox kill`       | 停止播放器                                     |

- `vinylfox` 和前两个命令可加 `--play`, 启动后从上次的位置开始播放; 播放器已在运行时, 继续播放.
- 没有打开界面时, 可用媒体键或系统媒体面板控制播放.
- 直接关闭最后一个终端窗口时, 除非播放器已留在后台, 否则会停止播放. 若要总是继续播放, 在设置中打开「关闭终端后继续」.
- 更新程序后再次运行 `vinylfox`, 后台的播放器会换成新版本并接着播放.

使用 systemd 时, 可将 [vinylfox.service](assets/vinylfox.service) 放入 `~/.config/systemd/user` 或等效位置, 按安装位置修改其中的路径, 然后启用:

```bash
systemctl --user enable --now vinylfox
```

## 配置

设置页的改动写入 `config.toml`. 也可以直接编辑, 保存后立即生效, 设置页中标为「重启后生效」的除外. 按键只能在文件中修改:

```toml
[keybindings.global]
play_pause = ["p", "f5"]  # 替换默认按键
redraw = []               # 取消绑定
```

每个操作的配置名见帮助 (`?`).

|         | 配置                                     | 数据                      |
| ------- | ---------------------------------------- | ------------------------- |
| Linux   | `~/.config/vinylfox`                     | `~/.local/share/vinylfox` |
| macOS   | `~/Library/Application Support/vinylfox` | 同左                      |
| Windows | `%APPDATA%\vinylfox`                     | `%LOCALAPPDATA%\vinylfox` |

数据目录包含曲库索引, 歌单, 播放记录, 缓存, 日志和登录凭据. 用 `--config` 和 `--data-dir` 指定其他位置. 同一数据目录只能运行一个播放器.

## 许可

[Apache-2.0](LICENSE). 本项目与任何流媒体平台无关.
