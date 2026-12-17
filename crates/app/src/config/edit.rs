use std::io::Write;

use toml_edit::{Array, DocumentMut, Item, Table};

use super::*;

pub const SYSTEM: &str = "default";

impl PlaybackConfig {
    pub fn device(&self) -> Option<&str> {
        self.output_device.as_deref().filter(|id| *id != SYSTEM)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Device,
    Mode,
    Preamp,
    Untagged,
    Roots,
    Separators,
    Accent,
    Spectrum,
    Level,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Choice(String),
    Gain(f32),
    Index(u8),
    Toggle(bool),
    List(Vec<String>),
}

impl Setting {
    pub fn name(self) -> &'static str {
        match self {
            Self::Device => "playback.output_device",
            Self::Mode => "playback.replaygain.mode",
            Self::Preamp => "playback.replaygain.preamp_db",
            Self::Untagged => "playback.replaygain.untagged_db",
            Self::Roots => "library.roots",
            Self::Separators => "library.artist_separators",
            Self::Accent => "ui.accent",
            Self::Spectrum => "ui.spectrum",
            Self::Level => "log.level",
        }
    }

    pub fn restart(self) -> bool {
        matches!(self, Self::Device | Self::Level)
    }

    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Self::Mode => &["track", "album", "off"],
            Self::Level => &["error", "warn", "info", "debug", "trace"],
            _ => &[],
        }
    }

    pub fn read(self, config: &Config) -> Value {
        let gain = &config.playback.replaygain;
        match self {
            Self::Device => Value::Choice(config.playback.device().unwrap_or(SYSTEM).into()),
            Self::Mode => Value::Choice(
                match gain.mode {
                    ReplayGainMode::Track => "track",
                    ReplayGainMode::Album => "album",
                    ReplayGainMode::Off => "off",
                }
                .into(),
            ),
            Self::Preamp => Value::Gain(gain.preamp_db),
            Self::Untagged => Value::Gain(gain.untagged_db),
            Self::Roots => {
                Value::List(config.library.roots.iter().map(|p| p.display().to_string()).collect())
            }
            Self::Separators => Value::List(config.library.artist_separators.clone()),
            Self::Accent => Value::Index(config.ui.accent),
            Self::Spectrum => Value::Toggle(config.ui.spectrum),
            Self::Level => {
                Value::Choice(config.log.level.map_or(DEFAULT_LOG_LEVEL, LogLevel::as_str).into())
            }
        }
    }

    /// A fresh disk read protects unrelated edits. Only this key enters the running session.
    pub fn save(self, config: &mut Config, path: &Path, value: Value) -> Result<()> {
        let src = match fs::read_to_string(path) {
            Ok(src) => src,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let disk = parse(&src, path)?.config;
        let mut doc = src.parse::<DocumentMut>()?;
        let mut slot = doc.as_item_mut();
        let mut parts = self.name().split('.').peekable();
        while let Some(part) = parts.next() {
            let table = slot.as_table_like_mut().context("expected table")?;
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
        }
        let old = slot.as_value_mut().context("expected value")?;
        let mut next = match value {
            Value::Choice(v) => v.into(),
            Value::Gain(v) => v.to_string().parse::<f64>()?.into(),
            Value::Index(v) => i64::from(v).into(),
            Value::Toggle(v) => v.into(),
            Value::List(items) => {
                let mut array = old.as_array().cloned().unwrap_or_else(Array::new);
                // List edits delete in place and append. Compare expanded roots to
                // keep the user's spelling and the comments on surviving entries.
                let mut keep = 0;
                if let Value::List(previous) = self.read(&disk) {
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
        let text = doc.to_string();
        let updated = parse(&text, path)?.config;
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
        let gain = &mut config.playback.replaygain;
        let new = updated.playback.replaygain;
        match self {
            Self::Device => config.playback.output_device = updated.playback.output_device,
            Self::Mode => gain.mode = new.mode,
            Self::Preamp => gain.preamp_db = new.preamp_db,
            Self::Untagged => gain.untagged_db = new.untagged_db,
            Self::Roots => config.library.roots = updated.library.roots,
            Self::Separators => {
                config.library.artist_separators = updated.library.artist_separators
            }
            Self::Accent => config.ui.accent = updated.ui.accent,
            Self::Spectrum => config.ui.spectrum = updated.ui.spectrum,
            Self::Level => config.log.level = updated.log.level,
        }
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
    fn edits_preserve_external_changes_and_only_apply_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/config.toml");
        let mut config = Config::default();
        Setting::Mode.save(&mut config, &file, Value::Choice("album".into())).unwrap();
        fs::write(&file,"[ui]\naccent = 12 # custom\nspectrum = false\n[library]\nroots = ['~/A', '~/B'] # keep\n").unwrap();
        Setting::Accent.save(&mut config, &file, Value::Index(DEFAULT_ACCENT)).unwrap();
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
}
