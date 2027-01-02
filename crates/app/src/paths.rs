use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::cli::Cli;
use crate::consts::{APP_NAME, CONFIG_FILE_NAME, LOCK_FILE_NAME};

#[derive(Debug)]
pub struct Paths {
    pub config_file: PathBuf,
    /// Whether the config file was named on the command line.
    pub config_explicit: bool,
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn resolve(cli: &Cli) -> Result<Self> {
        let config_file = match &cli.config {
            Some(path) => absolute(path)?,
            None => platform_dir(dirs::config_dir(), "config")?.join(CONFIG_FILE_NAME),
        };
        let data_dir = match &cli.data_dir {
            Some(path) => absolute(path)?,
            // The local one: on Windows `data_dir` roams with the profile, which the database,
            // log and covers must not; elsewhere the two are the same.
            None => platform_dir(dirs::data_local_dir(), "data")?,
        };
        Ok(Self { config_file, config_explicit: cli.config.is_some(), data_dir })
    }
}

/// Other processes, in other directories, are told these paths.
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("invalid path {}", path.display()))
}

fn platform_dir(base: Option<PathBuf>, kind: &str) -> Result<PathBuf> {
    base.map(|dir| dir.join(APP_NAME))
        .ok_or_else(|| anyhow!("cannot determine the platform {kind} directory"))
}

/// Holds the data dir lock until dropped or the process exits.
#[derive(Debug)]
pub struct DataLock {
    #[cfg_attr(not(unix), expect(dead_code, reason = "held for its lock alone"))]
    file: File,
}

#[cfg(unix)]
impl DataLock {
    /// For the standard input of the program this process goes on as, which finds it there.
    pub fn into_file(self) -> File {
        self.file
    }
}

/// Creates the data dir if needed and locks it for this process.
pub fn lock_data_dir(data_dir: &Path) -> Result<DataLock> {
    match try_lock_data_dir(data_dir)? {
        Some(lock) => Ok(lock),
        None => bail!(taken(data_dir)),
    }
}

pub fn taken(data_dir: &Path) -> String {
    format!("another instance is using data dir {}", data_dir.display())
}

/// `None` if another process has the lock.
pub fn try_lock_data_dir(data_dir: &Path) -> Result<Option<DataLock>> {
    let shown = data_dir.display();
    fs::create_dir_all(data_dir).with_context(|| format!("cannot create data dir {shown}"))?;
    let lock_path = data_dir.join(LOCK_FILE_NAME);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("cannot open lock file {}", lock_path.display()))?;
    #[cfg(unix)]
    let file = handed_over(&file).context("cannot take over the lock")?.unwrap_or(file);
    match file.try_lock() {
        Ok(()) => Ok(Some(DataLock { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("cannot lock data dir {shown}"))
        }
    }
}

/// The lock file as the standard input, still locked by what this process ran before.
#[cfg(unix)]
fn handed_over(lock: &File) -> std::io::Result<Option<File>> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::MetadataExt;

    let id = |file: &File| file.metadata().map(|file| (file.dev(), file.ino()));
    // A closed one is none.
    let Ok(stdin) = std::io::stdin().as_fd().try_clone_to_owned().map(File::from) else {
        return Ok(None);
    };
    if id(&stdin)? != id(lock)? {
        return Ok(None);
    }
    // Or a program started from here would keep the lock.
    rustix::stdio::dup2_stdin(File::open("/dev/null")?)?;
    Ok(Some(stdin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_same_dir_twice_fails() {
        let dir = tempfile::tempdir().unwrap();
        let _first = lock_data_dir(dir.path()).unwrap();
        let err = lock_data_dir(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains(&dir.path().display().to_string()));
    }

    #[test]
    fn lock_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        drop(lock_data_dir(dir.path()).unwrap());
        lock_data_dir(dir.path()).unwrap();
    }

    #[test]
    fn lock_different_dirs_coexist() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let _a = lock_data_dir(a.path()).unwrap();
        let _b = lock_data_dir(b.path()).unwrap();
    }

    #[test]
    fn data_dir_is_file_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data");
        File::create(&file).unwrap();
        let err = lock_data_dir(&file).unwrap_err();
        assert!(format!("{err:#}").contains(&file.display().to_string()));
    }

    #[cfg(windows)]
    #[test]
    fn only_the_config_roams_by_default() {
        let paths = Paths::resolve(&Cli::default()).unwrap();
        let below = |var: &str| PathBuf::from(std::env::var_os(var).unwrap()).join(APP_NAME);
        assert_eq!(paths.data_dir, below("LOCALAPPDATA"));
        assert_eq!(paths.config_file, below("APPDATA").join(CONFIG_FILE_NAME));
    }
}
