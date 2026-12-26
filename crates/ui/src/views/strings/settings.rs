use config::{REPLAYGAIN_DB_RANGE, ReplayGainMode, Setting, Value};

pub const CATEGORIES: &[&str] = &["播放", "曲库", "界面", "日志", "歌词", "终端"];
pub const PENDING: &str = "重启后生效";
pub const LIVE: &str = "即时生效";
pub const ENABLE: &str = "启用";
pub const DISABLE: &str = "停用";
pub const EARLIER: &str = "上移";
pub const LATER: &str = "下移";
pub fn source(id: &str, enabled: bool) -> String {
    if enabled { format!("[+]  {id}") } else { format!("[ ]  {id}") }
}
pub const EDIT: &str = "编辑";
pub const SWITCH: &str = "切换";
pub const ADJUST: &str = "调整";
pub const CANCEL: &str = "取消";
pub const EMPTY: &str = "列表为空";
pub const PROMPT: &str = "输入 › ";
pub const DEVICES_FAILED: &str = "无法读取输出设备列表";
pub const INVALID_ROOT: &str = "请输入绝对路径或以 ~/ 开头的目录";
pub const INVALID_SEPARATOR: &str = "分隔符不能为空";
pub fn info(key: Setting) -> (&'static str, &'static str) {
    use Setting::*;
    match key {
        MediaControls => ("系统媒体控制", "允许通过系统媒体面板和媒体键控制播放。"),
        DiscordStatus => (
            "Discord 状态",
            "在 Discord 个人资料上公开正在播放的曲目，需要运行 Discord 桌面客户端。",
        ),
        Setting::Provider(_, field) => (field.label, field.explanation),
        CacheSize => ("缓存上限", "在线音频和封面共用的磁盘空间。设为 0 仅保留播放中的临时文件。"),
        KeepOnClose => ("关闭终端后继续", "直接关闭最后一个终端窗口时，在后台继续播放。"),
        Device => ("输出设备", "选择播放设备。指定设备不可用时，使用系统默认设备。"),
        Mode => ("响度均衡", "按单曲或专辑标签调整音量。"),
        Preamp => ("预增益", "在响度均衡的基础上调整音量。"),
        Untagged => ("无标签增益", "用于没有响度标签的曲目。"),
        Roots => ("曲库目录", "递归扫描这些目录。移除目录会更新曲库，保留磁盘上的文件。"),
        Separators => {
            ("艺人分隔符", "按列表顺序匹配，保留首尾空格。保存后重新拆分艺人和专辑艺人。")
        }
        Accent => {
            ("强调色", "未使用封面配色时，使用终端调色板中的这个颜色；auto 按终端背景深浅选择。")
        }
        Translation => ("歌词翻译", "在原文下显示单独提供的译文。"),
        Sources => (
            "歌词来源",
            "按顺序尝试已启用的来源。停用后跳过该来源的缓存和搜索，保留手动固定的歌词。",
        ),
        LyricsEnabled => ("启用歌词", "关闭后停止查找和显示歌词，保留缓存、单曲选择和时间偏移。"),
        Online => ("在线歌词", "开启后会向歌词服务发送曲目标签和时长。关闭后仍可使用缓存。"),
        CoverAccent => ("封面配色", "强调色跟随专辑封面。隐藏封面时仍生效，16 色终端除外。"),
        Cover => ("封面", "在播放页和侧栏显示专辑封面。"),
        Spectrum => ("频谱", "在播放页显示实时频谱，仅限真彩色。关闭可减少终端重绘。"),
        SpectrumGain => ("频谱强度", "频谱的高度和亮度。"),
        FrameRate => {
            ("帧率", "播放页动画每秒的帧数。降低可减少 CPU 占用和终端重绘，动作会不够流畅。")
        }
        Graphics => ("图像协议", "选择终端显示封面的方式。auto 在启动时探测。"),
        Background => {
            ("背景色", "auto 跟随终端配色。dark 和 light 使用固定的深色或浅色背景及配套文字颜色。")
        }
        Colors => ("色深", "选择终端支持的颜色数量。auto 根据环境变量判断。"),
        Level => ("日志级别", "记录所选级别及更严重的事件。"),
    }
}
/// A list entry; separators are quoted, as their spaces count.
pub fn entry(key: Setting, entry: &str) -> String {
    match key {
        Setting::Separators => format!("「{entry}」"),
        _ => entry.into(),
    }
}
pub fn value(key: Setting, v: &Value) -> String {
    match v {
        Value::Device(None) => "跟随系统默认".into(),
        Value::Device(Some(id)) => id.clone(),
        Value::Mode(ReplayGainMode::Track) => "单曲".into(),
        Value::Mode(ReplayGainMode::Album) => "专辑".into(),
        Value::Mode(ReplayGainMode::Off) => "关闭".into(),
        // Shown as the config writes them.
        Value::Graphics(graphics) => graphics.as_str().into(),
        Value::Background(background) => background.as_str().into(),
        Value::Colors(colors) => colors.as_str().into(),
        Value::Level(level) => level.as_str().into(),
        Value::Gain(db) => format!("{db} dB"),
        Value::Choice(q) => (*q).into(),
        Value::Ip(ip) => ip.map_or_else(|| "未设置".into(), |ip| ip.to_string()),
        Value::Mib(n) => format!("{n} MiB"),
        Value::Index(None) => config::AUTO_ACCENT.into(),
        Value::Index(Some(n)) => n.to_string(),
        Value::Factor(factor) => factor.to_string(),
        Value::Rate(fps) => format!("{fps} fps"),
        Value::Toggle(true) => "开启".into(),
        Value::Toggle(false) => "关闭".into(),
        Value::AllSources => unreachable!("settings expands registered sources before display"),
        Value::List(items) if items.is_empty() => "无".into(),
        Value::List(items) => items.iter().map(|s| entry(key, s)).collect::<Vec<_>>().join("  "),
    }
}
pub fn range(key: Setting, log_override: Option<&str>) -> String {
    match key {
        Setting::Preamp | Setting::Untagged => {
            format!("{} 至 {} dB", REPLAYGAIN_DB_RANGE.start(), REPLAYGAIN_DB_RANGE.end())
        }
        Setting::Provider(_, f) if matches!(f.default, provider::settings::DefaultValue::Ip(_)) => {
            "IPv4 或留空".into()
        }
        Setting::CacheSize => format!("{} 至 {} MiB", u32::MIN, u32::MAX),
        Setting::Accent => format!("{} / {} 至 {}", config::AUTO_ACCENT, u8::MIN, u8::MAX),
        Setting::Level if log_override.is_some() => {
            format!("受 {} 覆盖", log_override.unwrap_or_default())
        }
        Setting::Provider(_, f)
            if matches!(f.default, provider::settings::DefaultValue::Toggle(_)) =>
        {
            "开启 / 关闭".into()
        }
        Setting::Cover
        | Setting::KeepOnClose
        | Setting::CoverAccent
        | Setting::Spectrum
        | Setting::Translation
        | Setting::LyricsEnabled
        | Setting::Online => "开启 / 关闭".into(),
        _ => key.choices().iter().map(|v| value(key, v)).collect::<Vec<_>>().join(" / "),
    }
}
pub fn default_value(key: Setting, v: &Value) -> String {
    let when = if key.restart() { PENDING } else { LIVE };
    format!("{when}    默认 {}", value(key, v))
}
pub fn missing(id: &str) -> String {
    format!("不可用  {id}")
}
pub fn device(name: &str, id: &str) -> String {
    format!("{name}  {id}")
}

pub const ACCOUNT: &str = "账号";
pub const SIGN_IN: &str = "登录";
pub const SIGN_OUT: &str = "退出登录";
pub const SIGNED_OUT: &str = "未登录";
pub const SIGNING_IN: &str = "正在登录";
pub const PASTE: &str = "请粘贴登录凭据";
pub const SCAN: &str = "请扫码登录";
pub const SCAN_OR_PASTE: &str = "请扫码或粘贴登录凭据";
pub const SCANNED: &str = "已扫码, 请确认登录";
pub const QR_SMALL: &str = "请放大终端以显示二维码";
