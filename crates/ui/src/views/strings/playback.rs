use ::queue::Repeat;
use playback::player::Notice;
use provider::{AudioQuality, Codec};
use std::time::Duration;

/// What a player notice tells the user; a lower layer's reason goes only to the log.
pub fn notice(notice: &Notice, providers: &provider::Profiles) -> String {
    match notice {
        Notice::PersonalizationDisabled { provider } => providers
            .get(provider.as_str())
            .and_then(|p| p.personalization_hint())
            .unwrap_or("个性化服务不可用")
            .into(),
        Notice::StationUnavailable => "电台暂无更多曲目".into(),
        Notice::SignInRequired { .. } => super::SIGN_IN_REQUIRED.into(),
        Notice::Unreachable => "暂时无法连接音乐平台".to_owned(),
        Notice::Unplayable { .. } => "有曲目无法播放".to_owned(),
        Notice::NothingPlayable => "没有可播放的曲目，已停止".to_owned(),
        Notice::DeviceMissing { requested } => format!("找不到输出设备 {requested}，改用默认设备"),
        Notice::DeviceLost { .. } => {
            "输出设备不可用，已暂停。继续播放将尝试使用默认设备".to_owned()
        }
    }
}

pub const NOT_PLAYING: &str = "未在播放";
/// A current track the store no longer knows.
pub const UNKNOWN_TRACK: &str = "未知曲目";
/// Stands where quality is shown, until the chosen track is heard.
pub const LOADING: &str = "加载中";
pub const BUFFERING: &str = "缓冲中";
pub const VOLUME: &str = "音量";

/// Labels of the playback controls; each names its control, whatever state it is in.
pub const PREVIOUS: &str = "上曲";
pub const NEXT: &str = "下曲";
pub const PLAY: &str = "播放";
pub const SHUFFLE: &str = "随机";
pub const FAVORITE: &str = "收藏";

/// The repeat control's label; all of one width, so the controls never shift.
pub fn repeat(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::Off | Repeat::All => "循环",
        Repeat::One => "单曲",
    }
}

/// Where a track comes from: its provider's name, `None` for a provider this build does not
/// have.
pub fn provider(name: Option<&'static str>) -> &'static str {
    name.unwrap_or("未知来源")
}

/// A volume (`0.0..=1.0`) as a percent, right-aligned in three cells so the bar keeps its
/// width.
pub fn volume_level(volume: f32) -> String {
    format!("{:>3}", (volume * 100.0).round() as u32)
}

/// `3:07`, or `1:02:03` from an hour on.
pub fn clock(time: Duration) -> String {
    let secs = time.as_secs();
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// `FLAC 16/44.1`, `MP3 ~152k`: what the stream is, whatever part of it plays; a lossy bitrate
/// is the whole stream's average, never a fixed rate.
pub fn quality(quality: &AudioQuality) -> String {
    match *quality {
        AudioQuality::Lossy { codec, bitrate_kbps } => match bitrate_kbps {
            Some(kbps) => format!("{} ~{kbps}k", codec_name(codec)),
            None => codec_name(codec).to_owned(),
        },
        AudioQuality::Lossless { codec, bits, sample_rate } => {
            let khz = f64::from(sample_rate) / 1000.0;
            match bits {
                Some(bits) => format!("{} {bits}/{khz}", codec_name(codec)),
                None => format!("{} {khz}kHz", codec_name(codec)),
            }
        }
    }
}

/// The bitrate of what was just heard.
pub fn live_bitrate(kbps: u32) -> String {
    format!("{kbps} kbps")
}

pub(super) fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Mp1 => "MP1",
        Codec::Mp2 => "MP2",
        Codec::Mp3 => "MP3",
        Codec::Aac => "AAC",
        Codec::Vorbis => "Vorbis",
        Codec::Opus => "Opus",
        Codec::Flac => "FLAC",
        Codec::Alac => "ALAC",
        Codec::Pcm => "PCM",
        Codec::Ape => "APE",
        Codec::WavPack => "WavPack",
        Codec::Tta => "TTA",
        Codec::Dsd => "DSD",
        Codec::Wma => "WMA",
        Codec::Musepack => "Musepack",
        _ => "?",
    }
}
