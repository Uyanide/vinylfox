use std::fs;
use std::path::Path;

use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;
use provider::{Artwork, ArtworkSource, BoxFuture, Error};

use super::LocalProvider;
use store::path::blob_path;

const NAMES: &[&str] = &["cover", "folder", "front"];
const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

impl Artwork for LocalProvider {
    fn get<'a>(
        &'a self,
        track_id: &'a str,
        _: u32,
    ) -> BoxFuture<'a, Result<Option<ArtworkSource>, Error>> {
        self.with_audio(track_id, |row| {
            read(&blob_path(row.path)).map(|bytes| bytes.map(ArtworkSource::Bytes))
        })
    }
}

/// The embedded picture, else a folder image; an unreadable embedded picture is reported
/// only when no folder image stands in for it.
fn read(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    let embedded = match embedded(path) {
        Ok(Some(bytes)) => return Ok(Some(bytes)),
        other => other,
    };
    match (embedded, folder(path)) {
        (Err(err), Ok(None)) => Err(Error::Other(err.into())),
        (Err(err), found) => {
            tracing::warn!(%err, "cannot read embedded artwork");
            found.map_err(|err| Error::Other(err.into()))
        }
        (Ok(_), found) => found.map_err(|err| Error::Other(err.into())),
    }
}

fn embedded(path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    if crate::scan::probed(path) {
        return Ok(engine::attached_image(path)?);
    }
    let options = ParseOptions::new().read_properties(false);
    let file = Probe::open(path)?.guess_file_type()?.options(options).read()?;
    let best = file
        .tags()
        .iter()
        .flat_map(|tag| tag.pictures())
        .min_by_key(|picture| picture.pic_type() != PictureType::CoverFront);
    Ok(best.map(|picture| picture.data().to_vec()))
}

fn priority(path: &Path) -> Option<(usize, usize)> {
    let name = path.file_stem()?.to_str()?;
    let ext = path.extension()?.to_str()?;
    Some((
        NAMES.iter().position(|n| name.eq_ignore_ascii_case(n))?,
        EXTENSIONS.iter().position(|e| ext.eq_ignore_ascii_case(e))?,
    ))
}

fn folder(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(path.parent().unwrap_or(Path::new(".")))? {
        let path = entry?.path();
        if let Some(rank) = priority(&path) {
            candidates.push((rank, path));
        }
    }
    candidates.sort_unstable();
    let mut error = None;
    for (_, path) in candidates {
        if path.is_file() {
            match fs::read(path) {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(err) => error = Some(err),
            }
        }
    }
    error.map_or(Ok(None), Err)
}
