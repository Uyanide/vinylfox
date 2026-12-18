pub const HELP: &str = "spectrum-lab [--silent] [FILE]\n1-4 frame rate   tab preview   space pause   left/right seek 5s   l set A/B/clear\nup/down parameter   +/- tune   r reset   q quit";
pub const EFFECT: &str = " Tidal Flow ";
pub const PARAMS: [&str; 5] = ["Gain", "Inertia", "Depth", "Speed", "Glow"];
pub fn rate(key: usize, fps: u32) -> String {
    format!(" {key} {fps} ")
}
pub fn measured(fps: Option<f64>) -> String {
    fps.map_or_else(|| "  --.- FPS".into(), |n| format!("  {n:4.1} FPS"))
}
pub const HINTS: &str = "1-4 FPS   tab preview   space pause   left/right seek   l A/B   up/down select   +/- tune   r reset   q quit";
pub const SHORT: &str = "1-4 FPS  tab view  space  l A/B  up/down +/-  r  q";
pub const TITLE: &str = "Afterglow";
pub const ARTIST: &str = "North Pier  ·  Low Tide";
pub const WORDS: [&str; 5] =
    ["风从海的另一边来", "把夜色吹得很慢", "我听见潮水在回响", "一盏灯亮过了海岸", "又落回你眼里"];
pub const PLAY: &str = "上一首    播放    下一首";
pub const SMALL: &str = "60 x 18";
pub const SILENT: &str = "  MUTE";
pub const PAUSE: &str = "  PAUSED";
pub fn clock(t: std::time::Duration) -> String {
    format!("{:02}:{:02}", t.as_secs() / 60, t.as_secs() % 60)
}
pub fn status(v: &super::View) -> String {
    let mut s = clock(v.at);
    if let Some(d) = v.total {
        s += &format!(" / {}", clock(d));
    }
    if let Some(a) = v.repeat.a {
        s += &format!("  A {:.1}", a.as_secs_f32());
    }
    if let Some(b) = v.repeat.b {
        s += &format!(" B {:.1}", b.as_secs_f32());
    }
    if v.paused {
        s += PAUSE
    }
    if v.silent {
        s += SILENT
    }
    s
}
