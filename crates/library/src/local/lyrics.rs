use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;

use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use lyrics::MAX_DOCUMENT;
use provider::{BoxFuture, Error, LyricAnswer, LyricDocument, Lyrics, Segment};

use super::LocalProvider;
use store::path::blob_path;

impl Lyrics for LocalProvider {
    fn get<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
        let conn = self.conn.clone();
        let id = track_id.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let row = Self::audio(&conn, &id)?;
                read(&blob_path(row.path), row.segment)
            })
            .await
            .map_err(|err| Error::Other(err.into()))?
        })
    }
}

fn sidecar(path: &Path) -> std::io::Result<Option<String>> {
    match fs::metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if !meta.is_file() || meta.len() > MAX_DOCUMENT as u64 => return Ok(None),
        result => {
            result?;
        }
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_DOCUMENT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_DOCUMENT {
        return Ok(None);
    }
    Ok(crate::cue::decode(&bytes))
}

fn read(path: &Path, segment: Option<Segment>) -> Result<LyricAnswer, Error> {
    let mut docs = Vec::new();
    let mut error = None;
    for ext in ["lrc", "LRC"] {
        match sidecar(&path.with_extension(ext)) {
            Ok(Some(original)) if original.len() <= MAX_DOCUMENT => {
                if docs.iter().any(|d: &LyricDocument| d.original == original) {
                    continue;
                }
                docs.push(LyricDocument {
                    id: ext.into(),
                    original,
                    segment,
                    ..Default::default()
                });
            }
            Err(err) => {
                tracing::warn!(%err, "cannot read lyric sidecar");
                error = Some(Error::Other(err.into()));
            }
            _ => {}
        }
    }
    let options = ParseOptions::new().read_properties(false).read_cover_art(false);
    let tags = Probe::open(path).and_then(|probe| probe.options(options).read());
    match tags {
        Ok(file) => {
            let other = file.tags().iter().filter(|t| t.tag_type() != file.primary_tag_type());
            for tag in file.primary_tag().into_iter().chain(other) {
                for key in [ItemKey::Lyrics, ItemKey::UnsyncLyrics] {
                    for (n, text) in tag.get_strings(key).enumerate() {
                        if text.len() <= MAX_DOCUMENT {
                            docs.push(LyricDocument {
                                id: format!("{:?}-{key:?}-{n}", tag.tag_type()),
                                original: text.to_owned(),
                                segment,
                                ..Default::default()
                            });
                        }
                    }
                }
            }
        }
        Err(err) => {
            tracing::warn!(%err, "cannot read embedded lyrics");
            error = Some(Error::Other(err.into()));
        }
    }
    if docs.is_empty()
        && let Some(err) = error
    {
        return Err(err);
    }
    Ok(LyricAnswer::Documents(docs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::tag::TagExt;
    use std::time::Duration;

    #[test]
    fn sidecars_then_tags_on_the_file_clock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("split.flac");
        fs::copy(crate::fixture("flac16.flac"), &path).unwrap();
        let mut file = Probe::open(&path).unwrap().read().unwrap();
        let tag = file.primary_tag_mut().unwrap();
        tag.insert_text(ItemKey::Lyrics, "[0:02]embedded".into());
        tag.save_to_path(&path, Default::default()).unwrap();
        fs::write(path.with_extension("lrc"), "plain").unwrap();
        fs::write(path.with_extension("LRC"), "[0:00]intro\n[0:01]first\n[offset:100]").unwrap();
        let cut = Duration::from_secs(2);
        let load = |start, end| {
            let LyricAnswer::Documents(docs) = read(&path, Some(Segment { start, end })).unwrap()
            else {
                panic!()
            };
            docs.iter().find_map(lyrics::timeline)
        };
        let first = load(Duration::ZERO, Some(cut)).unwrap();
        assert_eq!(first.groups()[0].at, -100);
        assert_eq!(first.groups()[1].at, 900);
        let second = load(cut, None).unwrap();
        assert_eq!(second.groups()[0].at, 0);
        assert_eq!(&*second.groups()[0].lines[0], "embedded");
        assert!(load(Duration::from_secs(3), None).is_none());
    }
}
