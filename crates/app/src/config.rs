//! Config file schema and loading; read once at startup.

use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub log: LogConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    pub level: Option<LogLevel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    /// Unknown keys; reported, never fatal.
    pub warnings: Vec<String>,
}

/// Missing default file means built-in defaults; a missing explicit file is an error.
pub fn load(path: &Path, explicit: bool) -> Result<Loaded> {
    match fs::read_to_string(path) {
        Ok(src) => parse(&src, path),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !explicit => {
            Ok(Loaded { config: Config::default(), warnings: Vec::new() })
        }
        Err(err) => Err(err).with_context(|| format!("cannot read config {}", path.display())),
    }
}

/// Errors read `{file}:{line}: key `{path}`: {message}`; the key part is omitted
/// for syntax errors.
pub fn parse(src: &str, file: &Path) -> Result<Loaded> {
    let shown = file.display();
    let line_of = |err: &toml::de::Error| {
        let offset = err.span().map_or(0, |span| span.start);
        src[..offset].matches('\n').count() + 1
    };
    let document = toml::Deserializer::parse(src)
        .map_err(|err| anyhow!("{shown}:{}: {}", line_of(&err), err.message()))?;
    let mut warnings = Vec::new();
    let mut on_ignored = |path: serde_ignored::Path| {
        warnings.push(format!("{shown}: unknown key `{path}`"));
    };
    let ignoring = serde_ignored::Deserializer::new(document, &mut on_ignored);
    let config = serde_path_to_error::deserialize(ignoring).map_err(|err| {
        let (path, inner) = (err.path().to_string(), err.inner());
        let line = line_of(inner);
        match path.as_str() {
            "." | "" => anyhow!("{shown}:{line}: {}", inner.message()),
            _ => anyhow!("{shown}:{line}: key `{path}`: {}", inner.message()),
        }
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
        let loaded = load(&path, false).unwrap();
        assert_eq!(loaded.config.log.level, None);
        assert!(!path.exists());
    }

    #[test]
    fn missing_explicit_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let err = load(&path, true).unwrap_err();
        assert!(format!("{err:#}").contains(&path.display().to_string()));
    }

    #[test]
    fn config_unreadable_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = load(dir.path(), false).unwrap_err();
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
    fn unknown_key_warns() {
        let loaded = parse("[log]\nlevel = \"debug\"\ncolour = 1\n", &file()).unwrap();
        assert_eq!(loaded.config.log.level, Some(LogLevel::Debug));
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[0].contains("log.colour"), "{:?}", loaded.warnings);
    }
}
