use playback::player::Providers;
use provider::Credentials;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

struct File(PathBuf);

fn create_directory(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)
}

pub fn file(db: &Path, provider: &str) -> io::Result<Box<dyn Credentials>> {
    let dir = db.with_file_name(crate::consts::CREDENTIALS_DIR_NAME);
    create_directory(&dir)?;
    // Provider ids are opaque and can differ only by case on a case-insensitive disk.
    use std::fmt::Write as _;
    let mut id = String::new();
    for byte in provider.bytes() {
        write!(id, "{byte:02x}").unwrap();
    }
    Ok(Box::new(File(dir.join(id))))
}

pub fn restore(db: &Path, providers: &Providers) -> io::Result<()> {
    for p in providers.values() {
        if let Some(auth) = p.auth() {
            auth.restore(file(db, p.id())?)?;
        }
    }
    Ok(())
}

impl Credentials for File {
    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match fs::read(&self.0) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut temp = tempfile::Builder::new().tempfile_in(self.0.parent().unwrap())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        temp.write_all(bytes)?;
        temp.persist(&self.0)?;
        Ok(())
    }
}

#[test]
fn replacing_credentials_keeps_them_private() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(crate::consts::CREDENTIALS_DIR_NAME);
    create_directory(&folder).unwrap();
    let file = File(folder.join("mock"));
    assert!(file.read().unwrap().is_none());
    file.write(b"first").unwrap();
    file.write(b"next").unwrap();
    assert_eq!(file.read().unwrap().unwrap(), b"next");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(folder).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(file.0).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
