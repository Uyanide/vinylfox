//! Configuration schema and validation shared by startup and interactive edits.

mod edit;
mod providers;
use provider::settings::{Section, Values};
pub mod key;
pub mod keys;
pub use edit::{Setting, Value};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Deserializer, de};

use crate::keys::{KeybindingsConfig, Keymap};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(skip)]
    pub sections: &'static [Section],
    #[serde(skip)]
    pub providers: Values,
    pub log: LogConfig,
    pub library: LibraryConfig,
    pub playback: PlaybackConfig,

    pub cache: CacheConfig,
    pub background: BackgroundConfig,
    pub terminal: TerminalConfig,
    pub ui: UiConfig,
    pub lyrics: LyricsConfig,
    keybindings: KeybindingsConfig,
    /// Built from `keybindings` while parsing, where conflicts can name their line.
    #[serde(skip)]
    pub keymap: Keymap,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub max_mib: u32,
}

const DEFAULT_CACHE_MIB: u32 = 2048;

impl Default for CacheConfig {
    fn default() -> Self {
        Self { max_mib: DEFAULT_CACHE_MIB }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct BackgroundConfig {
    /// Play on once the last terminal is closed rather than left with the detach key. Off by
    /// default: a closed window that still sounds has nothing to stop it with.
    pub keep_on_close: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct LyricsConfig {
    pub enabled: bool,
    pub online: bool,
    /// Enabled IDs in priority order. Omission follows the registry, including new sources.
    pub sources: Option<Vec<String>>,
}

impl Default for LyricsConfig {
    fn default() -> Self {
        Self { enabled: true, online: true, sources: None }
    }
}

/// The `auto` accent on a dark background: bright blue, since terminals' default dark
/// palettes keep plain blue (4) too dark to read (Windows Terminal: #0037DA).
const DARK_ACCENT: u8 = 12;
/// The `auto` accent on a light background: plain blue.
const LIGHT_ACCENT: u8 = 4;

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Terminal palette index of the accent color; `None` (`auto`) picks by the background.
    #[serde(deserialize_with = "accent")]
    pub accent: Option<u8>,
    /// Spectrum on the Play page; off spares slow terminals and remote links its redraws.
    pub spectrum: bool,
    /// Factor on the spectrum's height and brightness, one of `SPECTRUM_GAINS`.
    #[serde(deserialize_with = "spectrum_gain")]
    pub spectrum_gain: f32,
    /// Frames a second while the page animates, one of `FRAME_RATES`.
    #[serde(deserialize_with = "frame_rate")]
    pub frame_rate: u16,
    /// Cover art on the Play page and the now-playing card, in the terminal's best graphics.
    pub cover: bool,
    /// The cover's dominant color replaces `accent` while a cover has one.
    pub cover_accent: bool,
    pub lyrics_translation: bool,
}

impl UiConfig {
    /// The accent's palette index on a background `dark` or light.
    pub fn accent(&self, dark: bool) -> u8 {
        self.accent.unwrap_or(if dark { DARK_ACCENT } else { LIGHT_ACCENT })
    }
}

/// Accepted `ui.frame_rate` values. Below 30 the motion visibly loses smoothness; the cost
/// in CPU and terminal output grows about linearly with the rate.
pub const FRAME_RATES: &[u16] = &[15, 20, 24, 30, 60];
const DEFAULT_FRAME_RATE: u16 = 30;

fn frame_rate<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let rate = u16::deserialize(deserializer)?;
    if !FRAME_RATES.contains(&rate) {
        return Err(de::Error::custom(format!("{rate} fps is not one of {FRAME_RATES:?}")));
    }
    Ok(rate)
}

/// Accepted `ui.spectrum_gain` values. Levels are calibrated to tracks at the ReplayGain target:
/// lower values suit louder playback (ReplayGain off, a positive preamp), higher ones quieter.
pub const SPECTRUM_GAINS: &[f32] = &[0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 1.0, 1.2];
const DEFAULT_SPECTRUM_GAIN: f32 = 0.7;

fn spectrum_gain<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let gain = f32::deserialize(deserializer)?;
    if !SPECTRUM_GAINS.contains(&gain) {
        return Err(de::Error::custom(format!("{gain} is not one of {SPECTRUM_GAINS:?}")));
    }
    Ok(gain)
}

/// The spelling of `ui.accent` that picks by the background.
pub const AUTO_ACCENT: &str = "auto";

/// `auto` or a palette index.
fn accent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u8>, D::Error> {
    struct Accent;
    impl de::Visitor<'_> for Accent {
        type Value = Option<u8>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "{AUTO_ACCENT:?} or a palette index 0-255")
        }

        fn visit_i64<E: de::Error>(self, index: i64) -> Result<Self::Value, E> {
            u8::try_from(index)
                .map(Some)
                .map_err(|_| E::invalid_value(de::Unexpected::Signed(index), &self))
        }

        fn visit_str<E: de::Error>(self, name: &str) -> Result<Self::Value, E> {
            (name == AUTO_ACCENT)
                .then_some(None)
                .ok_or_else(|| E::invalid_value(de::Unexpected::Str(name), &self))
        }
    }
    deserializer.deserialize_any(Accent)
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            accent: None,
            spectrum: true,
            spectrum_gain: DEFAULT_SPECTRUM_GAIN,
            frame_rate: DEFAULT_FRAME_RATE,
            cover: true,
            cover_accent: true,
            lyrics_translation: true,
        }
    }
}

/// Split points inside artist tags; never a comma ("Earth, Wind & Fire").
/// Reference: mygo-music `internal/local/catalog.go:98-100`.
pub const DEFAULT_ARTIST_SEPARATORS: &[&str] = &[" / ", ";", "、", " feat. ", " ft. "];

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    /// No implicit default: an unconfigured library stays empty.
    #[serde(deserialize_with = "root_paths")]
    pub roots: Vec<PathBuf>,
    /// Replaces the defaults; matched ASCII-case-insensitively.
    #[serde(deserialize_with = "separators")]
    pub artist_separators: Vec<String>,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            artist_separators: DEFAULT_ARTIST_SEPARATORS.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

/// Expands a leading `~` and requires the result to be absolute.
fn root_paths<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PathBuf>, D::Error> {
    let raw = Vec::<String>::deserialize(deserializer)?;
    raw.into_iter().map(|path| expand_root(&path).map_err(de::Error::custom)).collect()
}

pub fn expand_root(path: &str) -> Result<PathBuf> {
    let expanded = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = dirs::home_dir().context("cannot determine the home directory")?;
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(path),
    };
    anyhow::ensure!(expanded.is_absolute(), "`{path}` is not an absolute path");
    Ok(expanded.components().collect())
}

fn separators<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let raw = Vec::<String>::deserialize(deserializer)?;
    if raw.iter().any(String::is_empty) {
        return Err(de::Error::custom("an empty separator would split every name"));
    }
    Ok(raw)
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    pub media_controls: bool,
    /// Off by default: it makes what plays public.
    pub discord_status: bool,
    pub output_device: Option<String>,
    pub replaygain: ReplayGainConfig,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            media_controls: true,
            discord_status: false,
            output_device: None,
            replaygain: ReplayGainConfig::default(),
        }
    }
}

/// Accepted ReplayGain preamp and untagged gain; beyond it a typo could blast the speakers.
pub const REPLAYGAIN_DB_RANGE: std::ops::RangeInclusive<f32> = -20.0..=20.0;
/// Default attenuation for untagged tracks, keeping modern masters near the -18 LUFS target.
const DEFAULT_UNTAGGED_DB: f32 = -6.0;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct ReplayGainConfig {
    pub mode: ReplayGainMode,
    #[serde(deserialize_with = "gain_db")]
    pub preamp_db: f32,
    #[serde(deserialize_with = "gain_db")]
    pub untagged_db: f32,
}

impl Default for ReplayGainConfig {
    fn default() -> Self {
        Self { mode: ReplayGainMode::default(), preamp_db: 0.0, untagged_db: DEFAULT_UNTAGGED_DB }
    }
}

/// A config enum whose variants the file spells as the given names.
macro_rules! named {
    ($(#[$meta:meta])* pub enum $Enum:ident { $($(#[$attr:meta])* $Variant:ident = $name:literal,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
        pub enum $Enum { $($(#[$attr])* #[serde(rename = $name)] $Variant,)* }

        impl $Enum {
            pub const ALL: &[Self] = &[$(Self::$Variant,)*];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$Variant => $name,)* }
            }
        }
    };
}

named! {
    #[derive(Default)]
    pub enum ReplayGainMode {
        #[default]
        Track = "track",
        Album = "album",
        Off = "off",
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub graphics: Graphics,
    pub background: Background,
    pub colors: Colors,
}

named! {
    #[derive(Default)]
    pub enum Graphics {
        #[default]
        Auto = "auto",
        Kitty = "kitty",
        Sixel = "sixel",
        Iterm2 = "iterm2",
        Halfblocks = "halfblocks",
    }
}

named! {
    #[derive(Default)]
    pub enum Background {
        #[default]
        Auto = "auto",
        Dark = "dark",
        Light = "light",
    }
}

named! {
    #[derive(Default)]
    pub enum Colors {
        #[default]
        Auto = "auto",
        Truecolor = "truecolor",
        Indexed = "256",
        Ansi = "16",
    }
}

fn gain_db<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let db = f32::deserialize(deserializer)?;
    if !REPLAYGAIN_DB_RANGE.contains(&db) {
        let (min, max) = (REPLAYGAIN_DB_RANGE.start(), REPLAYGAIN_DB_RANGE.end());
        return Err(de::Error::custom(format!("{db} dB lies outside {min}..={max} dB")));
    }
    Ok(db)
}

/// Level when neither `log.level` nor the log env var sets one.
pub const DEFAULT_LOG_LEVEL: LogLevel = LogLevel::Info;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    pub level: Option<LogLevel>,
}

named! {
    pub enum LogLevel {
        Error = "error",
        Warn = "warn",
        Info = "info",
        Debug = "debug",
        Trace = "trace",
    }
}

#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    /// Unknown keys; reported, never fatal.
    pub warnings: Vec<String>,
}

/// Missing default file means built-in defaults; a missing explicit file is an error.
pub fn load(path: &Path, explicit: bool, sections: &'static [Section]) -> Result<Loaded> {
    match fs::read_to_string(path) {
        Ok(src) => parse_with(&src, path, sections),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !explicit => {
            parse_with("", path, sections)
        }
        Err(err) => Err(err).with_context(|| format!("cannot read config {}", path.display())),
    }
}

/// Errors read `{file}:{line}: key `{path}`: {message}`; the key part is omitted
/// for syntax errors.
pub fn parse(src: &str, file: &Path) -> Result<Loaded> {
    parse_with(src, file, &[])
}
fn parse_with(src: &str, file: &Path, sections: &'static [Section]) -> Result<Loaded> {
    providers::validate(sections)?;
    let shown = file.display();
    let line_of = |err: &toml::de::Error| {
        let offset = err.span().map_or(0, |span| span.start);
        src[..offset].matches('\n').count() + 1
    };
    let document = toml::Deserializer::parse(src)
        .map_err(|err| anyhow!("{shown}:{}: {}", line_of(&err), err.message()))?;
    let mut warnings = Vec::new();
    let mut on_ignored = |path: serde_ignored::Path| {
        if let serde_ignored::Path::Map { parent: serde_ignored::Path::Root, key } = &path
            && sections.iter().any(|s| s.key() == key)
        {
            return;
        }
        warnings.push(format!("{shown}: unknown key `{path}`"));
    };
    let ignoring = serde_ignored::Deserializer::new(document, &mut on_ignored);
    let mut config: Config = serde_path_to_error::deserialize(ignoring).map_err(|err| {
        let (path, inner) = (err.path().to_string(), err.inner());
        let line = line_of(inner);
        match path.as_str() {
            "." | "" => anyhow!("{shown}:{line}: {}", inner.message()),
            _ => anyhow!("{shown}:{line}: key `{path}`: {}", inner.message()),
        }
    })?;
    config.sections = sections;
    providers::decode(src, file, &mut config, &mut warnings)?;
    if let Some(ids) = &config.lyrics.sources {
        for (i, id) in ids.iter().enumerate() {
            anyhow::ensure!(
                !id.is_empty()
                    && !id.chars().any(|c| c.is_whitespace() || c.is_control())
                    && !ids[..i].contains(id),
                "{shown}: invalid or duplicate lyrics.sources entry {id:?}"
            );
        }
    }
    config.keymap = Keymap::build(&config.keybindings).map_err(|conflict| {
        let line = src[..conflict.span.start].matches('\n').count() + 1;
        let [first, second] = conflict.actions.map(|action| action.config_key());
        anyhow!("{shown}:{line}: key `{}` is bound to both `{first}` and `{second}`", conflict.key)
    })?;
    Ok(Loaded { config, warnings })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn file() -> PathBuf {
        PathBuf::from("/cfg/config.toml")
    }

    #[test]
    fn missing_default_uses_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let loaded = load(&path, false, &[]).unwrap();
        assert_eq!(loaded.config.log.level, None);
        assert!(!path.exists());
    }

    #[test]
    fn missing_explicit_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let err = load(&path, true, &[]).unwrap_err();
        assert!(format!("{err:#}").contains(&path.display().to_string()));
    }

    #[test]
    fn config_unreadable_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = load(dir.path(), false, &[]).unwrap_err();
        assert!(format!("{err:#}").contains(&dir.path().display().to_string()));
    }

    #[test]
    fn syntax_error_reports_line() {
        let err = parse("[log]\nlevel = \n", &file()).unwrap_err();
        assert!(format!("{err:#}").starts_with("/cfg/config.toml:2:"), "{err:#}");
    }

    #[test]
    fn invalid_value_reports_line_and_key() {
        let err = parse("\n[log]\nlevel = \"loud\"\n", &file()).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.starts_with("/cfg/config.toml:3:"), "{msg}");
        assert!(msg.contains("key `log.level`"), "{msg}");
    }

    #[test]
    fn accent_takes_auto_or_a_palette_index() {
        let accent = |value: &str| parse(&format!("[ui]\naccent = {value}\n"), &file());
        assert_eq!(accent("'auto'").unwrap().config.ui.accent, None);
        assert_eq!(accent("12").unwrap().config.ui.accent, Some(12));
        for bad in ["256", "-1", "'blue'"] {
            let msg = format!("{:#}", accent(bad).unwrap_err());
            assert!(msg.contains("ui.accent") && msg.contains("palette index"), "{msg}");
        }
    }

    #[test]
    fn library_roots_expand_home_and_must_be_absolute() {
        let loaded = parse("[library]\nroots = [\"~/music\"]\n", &file()).unwrap();
        assert_eq!(loaded.config.library.roots, [dirs::home_dir().unwrap().join("music")]);
        let abs = if cfg!(windows) { "C:/m" } else { "/m" };
        let src = format!("[library]\nroots = [\"{abs}/\", \"{abs}/./\"]\n");
        let loaded = parse(&src, &file()).unwrap();
        assert_eq!(loaded.config.library.roots, [PathBuf::from(abs), PathBuf::from(abs)]);
        let err = parse("[library]\nroots = [\"music\"]\n", &file()).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.starts_with("/cfg/config.toml:2:"), "{msg}");
        assert!(msg.contains("library.roots"), "{msg}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_roots_require_a_drive_or_share() {
        for path in [r"C:\", "C:/Music/./", r"\\server\share\Music", r"\\?\C:\Music"] {
            assert!(expand_root(path).unwrap().is_absolute(), "{path}");
        }
        assert_eq!(expand_root("C:/Music/./").unwrap(), expand_root(r"C:\Music").unwrap());
        for path in [r"C:Music", r"\Music", "/Music"] {
            assert!(expand_root(path).is_err(), "{path}");
        }
    }

    #[test]
    fn replaygain_settings_parse_and_stay_in_range() {
        assert_eq!(ReplayGainConfig::default().untagged_db, DEFAULT_UNTAGGED_DB);
        let src = "[playback.replaygain]\nmode = \"album\"\npreamp_db = 3.5\nuntagged_db = -3\n";
        let config = parse(src, &file()).unwrap().config;
        let settings = config.playback.replaygain;
        let expected =
            ReplayGainConfig { mode: ReplayGainMode::Album, preamp_db: 3.5, untagged_db: -3.0 };
        assert_eq!(settings, expected);
        let err = parse("[playback.replaygain]\npreamp_db = 40\n", &file()).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("playback.replaygain.preamp_db"), "{msg}");
    }

    #[test]
    fn keybinding_errors_name_their_line() {
        let err =
            parse("[keybindings.global]\n\nnext = [\"n\", \"ctrl+i\"]\n", &file()).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.starts_with("/cfg/config.toml:3:"), "{msg}");
        assert!(msg.contains("ctrl+i"), "{msg}");
        let err = parse("[keybindings.local]\nrescan = \"q\"\n", &file()).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.starts_with("/cfg/config.toml:2:"), "{msg}");
        assert!(
            msg.contains("keybindings.global.quit") && msg.contains("keybindings.local.rescan")
        );
        let loaded = parse("[keybindings.global]\nnxet = \"x\"\n", &file()).unwrap();
        assert!(loaded.warnings[0].contains("keybindings.global.nxet"), "{:?}", loaded.warnings);
    }

    #[test]
    fn unknown_key_warns() {
        let loaded = parse("[log]\nlevel = \"debug\"\ncolour = 1\n", &file()).unwrap();
        assert_eq!(loaded.config.log.level, Some(LogLevel::Debug));
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].contains("log.colour"), "{:?}", loaded.warnings);
    }
}
