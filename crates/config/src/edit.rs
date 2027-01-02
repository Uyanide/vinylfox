use std::io::Write;

use toml_edit::{Array, DocumentMut, Item, Table};

use super::*;
use provider::settings::{DefaultValue, Field, Value as Stored};

/// `playback.output_device` value that follows the host's default device.
const SYSTEM: &str = "default";

impl PlaybackConfig {
    /// The pinned output device; `None` follows the host's default.
    pub fn device(&self) -> Option<&str> {
        self.output_device.as_deref().filter(|id| *id != SYSTEM)
    }
}

/// Declares each setting by the path of the field it lives in. Config fields carry no serde
/// rename, so the path is also its key in the file.
macro_rules! settings {
    ($($Setting:ident: $first:ident $(. $rest:ident)*,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Setting { Provider(&'static str, &'static Field), $($Setting,)* }

        impl Setting {
            pub const ALL: &[Self] = &[$(Self::$Setting,)*];

            /// Its key in the config file.
            pub fn name(self) -> String {
                match self {
                    Self::Provider(section, field) => format!(
                        "{}.{}", toml_edit::Key::new(section), toml_edit::Key::new(field.key)
                    ),
                    $(Self::$Setting => concat!(stringify!($first) $(, ".", stringify!($rest))*).into(),)*
                }
            }

            /// Moves this setting's value from `from` into `config`.
            fn take(self, config: &mut Config, from: Config) {
                match self {
                    Self::Provider(section, field) => {
                        config.providers.set(section, field, from.providers.get(section, field));
                    }
                    $(Self::$Setting => config.$first $(.$rest)* = from.$first $(.$rest)*,)*
                }
            }
        }
    };
}

settings! {
    Device: playback.output_device,
    MediaControls: playback.media_controls,
    DiscordStatus: playback.discord_status,
    CacheSize: cache.max_mib,
    KeepOnClose: background.keep_on_close,
    Mode: playback.replaygain.mode,
    Preamp: playback.replaygain.preamp_db,
    Untagged: playback.replaygain.untagged_db,
    Roots: library.roots,
    Separators: library.artist_separators,
    Accent: ui.accent,
    Spectrum: ui.spectrum,
    SpectrumGain: ui.spectrum_gain,
    FrameRate: ui.frame_rate,
    Cover: ui.cover,
    CoverAccent: ui.cover_accent,
    LyricsEnabled: lyrics.enabled,
    Online: lyrics.online,
    Sources: lyrics.sources,
    Translation: ui.lyrics_translation,
    Level: log.level,
    Graphics: terminal.graphics,
    Background: terminal.background,
    Colors: terminal.colors,
}

/// A setting's value as the session holds it; its spelling in the file is `save`'s concern.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// An `engine::OutputDevice` id; `None` follows the host's default.
    Device(Option<String>),
    Choice(&'static str),
    Ip(Option<std::net::Ipv4Addr>),
    Mode(ReplayGainMode),
    Gain(f32),
    Mib(u32),
    /// A terminal palette index; `None` picks by the background.
    Index(Option<u8>),
    Toggle(bool),
    /// Frames a second, one of `FRAME_RATES`.
    Rate(u16),
    /// A plain factor, one of `SPECTRUM_GAINS`.
    Factor(f32),
    Level(LogLevel),
    Graphics(Graphics),
    Background(Background),
    Colors(Colors),
    AllSources,
    /// Roots as expanded paths, separators or source IDs.
    List(Vec<String>),
}

impl Config {
    /// Every setting this build has.
    pub fn settings(&self) -> impl Iterator<Item = Setting> + use<> {
        let of_providers = self.sections.iter().filter_map(|section| match section {
            Section::Active(schema) => Some(*schema),
            _ => None,
        });
        Setting::ALL.iter().copied().chain(of_providers.flat_map(|schema| {
            schema.fields.iter().map(|field| Setting::Provider(schema.section, field))
        }))
    }

    /// Takes over all of `new`; returns the settings whose values it changed.
    pub fn adopt(&mut self, new: Self) -> Vec<Setting> {
        let changed = |setting: &Setting| setting.read(self) != setting.read(&new);
        let changed = self.settings().filter(changed).collect();
        *self = new;
        changed
    }
}

impl Setting {
    /// Whether the running session keeps the startup value until a restart.
    pub fn restart(self) -> bool {
        matches!(
            self,
            Self::Device
                | Self::MediaControls
                | Self::Provider(..)
                | Self::CacheSize
                | Self::Level
                | Self::Graphics
                | Self::Background
                | Self::Colors
        )
    }

    /// Every value of a setting with a fixed set of them; empty for the others.
    pub fn choices(self) -> Vec<Value> {
        match self {
            Self::Provider(_, field) => match field.default {
                DefaultValue::Choice { choices, .. } => {
                    choices.iter().copied().map(Value::Choice).collect()
                }
                _ => vec![],
            },
            Self::Mode => ReplayGainMode::ALL.iter().copied().map(Value::Mode).collect(),
            Self::Graphics => Graphics::ALL.iter().copied().map(Value::Graphics).collect(),
            Self::Background => Background::ALL.iter().copied().map(Value::Background).collect(),
            Self::Colors => Colors::ALL.iter().copied().map(Value::Colors).collect(),
            Self::Level => LogLevel::ALL.iter().copied().map(Value::Level).collect(),
            Self::FrameRate => crate::FRAME_RATES.iter().copied().map(Value::Rate).collect(),
            Self::SpectrumGain => {
                crate::SPECTRUM_GAINS.iter().copied().map(Value::Factor).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The value in effect in `config`, defaults filled in.
    pub fn read(self, config: &Config) -> Value {
        let gain = &config.playback.replaygain;
        match self {
            Self::Device => Value::Device(config.playback.device().map(str::to_owned)),
            Self::MediaControls => Value::Toggle(config.playback.media_controls),
            Self::DiscordStatus => Value::Toggle(config.playback.discord_status),
            Self::Provider(section, f) => match config.providers.get(section, f) {
                Stored::Choice(v) => Value::Choice(v),
                Stored::Toggle(v) => Value::Toggle(v),
                Stored::Ip(v) => Value::Ip(v),
            },
            Self::CacheSize => Value::Mib(config.cache.max_mib),
            Self::KeepOnClose => Value::Toggle(config.background.keep_on_close),
            Self::Mode => Value::Mode(gain.mode),
            Self::Preamp => Value::Gain(gain.preamp_db),
            Self::Untagged => Value::Gain(gain.untagged_db),
            Self::Roots => {
                Value::List(config.library.roots.iter().map(|p| p.display().to_string()).collect())
            }
            Self::Separators => Value::List(config.library.artist_separators.clone()),
            Self::Accent => Value::Index(config.ui.accent),
            Self::Translation => Value::Toggle(config.ui.lyrics_translation),
            Self::Sources => config.lyrics.sources.clone().map_or(Value::AllSources, Value::List),
            Self::LyricsEnabled => Value::Toggle(config.lyrics.enabled),
            Self::Online => Value::Toggle(config.lyrics.online),
            Self::Cover => Value::Toggle(config.ui.cover),
            Self::CoverAccent => Value::Toggle(config.ui.cover_accent),
            Self::Spectrum => Value::Toggle(config.ui.spectrum),
            Self::SpectrumGain => Value::Factor(config.ui.spectrum_gain),
            Self::FrameRate => Value::Rate(config.ui.frame_rate),
            Self::Graphics => Value::Graphics(config.terminal.graphics),
            Self::Background => Value::Background(config.terminal.background),
            Self::Colors => Value::Colors(config.terminal.colors),
            Self::Level => Value::Level(config.log.level.unwrap_or(DEFAULT_LOG_LEVEL)),
        }
    }

    /// A fresh disk read protects unrelated edits. Only this key enters the running session.
    pub fn save(self, config: &mut Config, path: &Path, value: Value) -> Result<()> {
        let src = match fs::read_to_string(path) {
            Ok(src) => src,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let disk = parse_with(&src, path, config.sections)?.config;
        let mut doc = src.parse::<DocumentMut>()?;
        let mut slot = doc.as_item_mut();
        let name = self.name();
        let path_parts = match self {
            Self::Provider(section, f) => {
                let active=config.sections.iter().any(|s| {
                    matches!(s, Section::Active(schema) if schema.section == section && schema.fields.contains(f))
                });
                anyhow::ensure!(active, "inactive setting {name}");
                vec![section, f.key]
            }
            _ => name.split('.').collect(),
        };
        let mut parts = path_parts.into_iter().peekable();
        while let Some(part) = parts.next() {
            let table = slot.as_table_like_mut().context("expected table")?;
            if parts.peek().is_none() && matches!(value, Value::Ip(None) | Value::AllSources) {
                table.remove(part);
                break;
            }
            if !table.contains_key(part) {
                let item = if parts.peek().is_some() {
                    let mut table = Table::new();
                    table.set_implicit(true);
                    Item::Table(table)
                } else {
                    toml_edit::value(false)
                };
                table.insert(part, item);
            }
            slot = table.get_mut(part).context("missing key")?;
            if parts.peek().is_none() {
                self.write_value(slot, value, &disk)?;
                break;
            }
        }
        let text = doc.to_string();
        let updated = parse_with(&text, path, config.sections)?.config;
        let target = if path.is_symlink() { path.canonicalize()? } else { path.to_owned() };
        let parent =
            target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        if let Ok(meta) = fs::metadata(&target) {
            tmp.as_file().set_permissions(meta.permissions())?;
        }
        tmp.write_all(text.as_bytes())?;
        tmp.persist(target)?;
        self.take(config, updated);
        Ok(())
    }

    fn write_value(self, slot: &mut Item, value: Value, disk: &Config) -> Result<()> {
        let old = slot.as_value_mut().context("expected value")?;
        let mut next = match value {
            Value::Choice(q) => q.into(),
            Value::Ip(Some(ip)) => ip.to_string().into(),
            Value::Ip(None) | Value::AllSources => unreachable!(),
            Value::Device(id) => id.as_deref().unwrap_or(SYSTEM).into(),
            Value::Mode(mode) => mode.as_str().into(),
            Value::Graphics(graphics) => graphics.as_str().into(),
            Value::Background(background) => background.as_str().into(),
            Value::Colors(colors) => colors.as_str().into(),
            Value::Level(level) => level.as_str().into(),
            Value::Gain(v) | Value::Factor(v) => v.to_string().parse::<f64>()?.into(),
            Value::Index(Some(v)) => i64::from(v).into(),
            Value::Rate(v) => i64::from(v).into(),
            Value::Mib(v) => i64::from(v).into(),
            Value::Index(None) => crate::AUTO_ACCENT.into(),
            Value::Toggle(v) => v.into(),
            Value::List(items) => {
                let mut array = old.as_array().cloned().unwrap_or_else(Array::new);
                // List edits delete in place and append. Compare expanded roots to
                // keep the user's spelling and the comments on surviving entries.
                let mut keep = 0;
                if let Value::List(previous) = self.read(disk) {
                    for entry in previous.into_iter().take(array.len()) {
                        if items.get(keep) == Some(&entry) {
                            keep += 1;
                        } else {
                            remove_entry(&mut array, keep);
                        }
                    }
                }
                for item in items.into_iter().skip(keep) {
                    let trailing = array.trailing().as_str().unwrap_or_default().to_owned();
                    array.push(item);
                    if trailing.contains('\n') {
                        let (comments, end) = trailing.rsplit_once('\n').unwrap();
                        array
                            .get_mut(array.len() - 1)
                            .unwrap()
                            .decor_mut()
                            .set_prefix(format!("{comments}\n  "));
                        array.set_trailing(format!("\n{end}"));
                    }
                }
                if array.is_empty() {
                    array.set_trailing_comma(false);
                }
                toml_edit::Value::Array(array)
            }
        };
        *next.decor_mut() = old.decor().clone();
        *old = next;
        Ok(())
    }
}

// A comment after a comma belongs to the next value's prefix, or the array tail.
// Keep comments on deleted entries as separate lines alongside surviving ones.
fn remove_entry(array: &mut Array, at: usize) {
    let removed = array.remove(at);
    let mut comments = String::new();
    for part in [removed.decor().prefix(), removed.decor().suffix()].into_iter().flatten() {
        let raw = part.as_str().unwrap_or_default();
        if raw.contains('#') {
            comments.push_str(raw.trim_end());
            comments.push('\n');
        }
    }
    if comments.is_empty() {
        return;
    }
    if let Some(next) = array.get_mut(at) {
        comments.push_str(next.decor().prefix().and_then(|s| s.as_str()).unwrap_or_default());
        next.decor_mut().set_prefix(comments);
    } else {
        comments.push_str(array.trailing().as_str().unwrap_or_default());
        array.set_trailing(comments);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_setting_saves_to_a_key_the_schema_reads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut config = Config::default();
        for &setting in Setting::ALL {
            setting.save(&mut config, &file, setting.read(&Config::default())).unwrap();
        }
        let loaded = parse(&fs::read_to_string(&file).unwrap(), &file).unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn editing_a_multiline_array_preserves_comments_after_commas() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(
            &file,
            "[library]\nartist_separators = [\n  'a', # alpha\n  'b', # beta\n  'c', # gamma\n]\n",
        )
        .unwrap();
        let mut config = Config::default();
        for items in [vec!["a", "c", "d"], vec![]] {
            Setting::Separators
                .save(
                    &mut config,
                    &file,
                    Value::List(items.into_iter().map(String::from).collect()),
                )
                .unwrap();
            let text = fs::read_to_string(&file).unwrap();
            for comment in ["# alpha", "# beta", "# gamma"] {
                assert!(text.contains(comment), "{text}");
            }
            if !config.library.artist_separators.is_empty() {
                assert!(text.contains("'a', # alpha") && text.contains("'c', # gamma"), "{text}");
            }
        }
    }

    #[test]
    fn adopting_tells_which_settings_changed() {
        let read = |src| parse(src, Path::new("config.toml")).unwrap().config;
        let mut config = read("[ui]\nspectrum = false\n");
        let new = "[ui]\naccent = 4\n[playback.replaygain]\nmode = 'album'\n";
        assert_eq!(config.adopt(read(new)), [Setting::Mode, Setting::Accent, Setting::Spectrum]);
        assert_eq!(config.adopt(read(new)), []);
    }

    #[test]
    fn edits_preserve_external_changes_and_only_apply_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/config.toml");
        let mut config = Config::default();
        Setting::Mode.save(&mut config, &file, Value::Mode(ReplayGainMode::Album)).unwrap();
        fs::write(&file,"[ui]\naccent = 12 # custom\nspectrum = false\n[library]\nroots = ['~/A', '~/B'] # keep\n").unwrap();
        Setting::Accent.save(&mut config, &file, Value::Index(Some(4))).unwrap();
        assert!(config.ui.spectrum);
        Setting::Roots
            .save(
                &mut config,
                &file,
                Value::List(vec![dirs::home_dir().unwrap().join("B").display().to_string()]),
            )
            .unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("4 # custom")
                && text.contains("spectrum = false")
                && text.contains("'~/B'")
                && text.contains("# keep"),
            "{text}"
        );
        fs::remove_file(&file).unwrap();
        Setting::Spectrum.save(&mut config, &file, Value::Toggle(true)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "[ui]\nspectrum = true\n");
        fs::write(&file, "log.level = 'bad'").unwrap();
        assert!(Setting::Spectrum.save(&mut config, &file, Value::Toggle(false)).is_err());
        assert!(config.ui.spectrum);
        assert_eq!(fs::read_to_string(file).unwrap(), "log.level = 'bad'");
    }

    /// As an editor or a virus scanner may hold it.
    #[cfg(windows)]
    #[test]
    fn a_file_held_open_fails_the_save_and_takes_the_next() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 1;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, "").unwrap();
        let mut config = Config::default();
        let held =
            fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&file).unwrap();
        let mut save = || Setting::Spectrum.save(&mut config, &file, Value::Toggle(false));
        assert!(save().is_err());
        drop(held);
        save().unwrap();
        assert!(!config.ui.spectrum);
        assert_eq!(fs::read_to_string(&file).unwrap(), "[ui]\nspectrum = false\n");
    }
}
