pub const PERSONALIZATION: &str = "请在官方 App 中开启「个性化服务」后重试";
pub const NAME: &str = "网易云音乐";
pub const CLOUD: &str = "音乐云盘";
pub const SECTIONS: &[(&str, &str)] = &[
    ("daily", "每日推荐"),
    ("radar", "私人雷达"),
    ("personal", "个性化歌单"),
    ("stations", "电台"),
    ("recommended", "推荐歌单"),
    ("charts", "排行榜"),
    ("songs", "新歌速递"),
    ("albums", "新碟上架"),
];
pub const MODES: &[(&str, &str)] =
    &[("DEFAULT", "私人漫游"), ("FAMILIAR", "熟悉的歌"), ("EXPLORE", "新发现")];

pub const NETEASE: &str = "网易云";
pub const QUALITY: (&str, &str) = ("音质", "优先请求的音质，受账号权限限制。播放时显示实际音质。");
pub const REGION_UNBLOCK: (&str, &str) = ("地区解锁", "向网易云发送地区 IP 并切换音频服务器。");
pub const REAL_IP: (&str, &str) =
    ("地区 IP", "仅在地区解锁开启时使用。留空随机选择中国大陆 IPv4 地址。");
