use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;

use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use provider::{
    BoxFuture, Error, LyricAnswer, LyricDocument, LyricOrigin, Lyrics, MAX_LYRIC_DOCUMENT, Segment,
};

use super::LocalProvider;
use store::path::blob_path;

impl Lyrics for LocalProvider {
    fn access(&self) -> provider::LyricAccess {
        provider::LyricAccess { network: false, cache: false }
    }

    fn get<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
        Box::pin(async move {
            let permit = self.lyric_reads.clone().acquire_owned().await.unwrap();
            // The blocking pool can outlive a cancelled lookup.
            self.with_audio(track_id, move |row| {
                let _permit = permit;
                read(&blob_path(row.path), row.segment)
            })
            .await
        })
    }
}

/// Sidecar extensions in preference order, each with its translation beside it.
const SIDECARS: [(&str, &str); 2] = [("lrc", "trans.lrc"), ("LRC", "trans.LRC")];

fn sidecar(path: &Path) -> std::io::Result<Option<String>> {
    match fs::metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if !meta.is_file() || meta.len() > MAX_LYRIC_DOCUMENT as u64 => return Ok(None),
        result => {
            result?;
        }
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_LYRIC_DOCUMENT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_LYRIC_DOCUMENT {
        return Ok(None);
    }
    Ok(crate::cue::decode(&bytes))
}

fn read(path: &Path, segment: Option<Segment>) -> Result<LyricAnswer, Error> {
    let mut docs: Vec<LyricDocument> = Vec::new();
    let mut error = None;
    for (ext, translated) in SIDECARS {
        match sidecar(&path.with_extension(ext)) {
            Ok(Some(original)) if original.len() <= MAX_LYRIC_DOCUMENT => {
                // An unreadable translation leaves the original usable.
                let translation = sidecar(&path.with_extension(translated))
                    .inspect_err(|err| tracing::warn!(%err, "cannot read lyric translation"))
                    .ok()
                    .flatten();
                // Case-insensitive file systems open one file under both spellings.
                if docs.iter().any(|d| d.original == original && d.translation == translation) {
                    continue;
                }
                docs.push(LyricDocument {
                    id: ext.into(),
                    origin: Some(LyricOrigin::Sidecar),
                    original,
                    translation,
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
    // `lofty` has no reader for these formats, so only sidecars carry their lyrics.
    if !crate::scan::probed(path) {
        read_tags(path, segment, &mut docs, &mut error);
    }
    if docs.is_empty()
        && let Some(err) = error
    {
        return Err(err);
    }
    Ok(LyricAnswer::Documents(docs))
}

fn read_tags(
    path: &Path,
    segment: Option<Segment>,
    docs: &mut Vec<LyricDocument>,
    error: &mut Option<Error>,
) {
    let options = ParseOptions::new().read_properties(false).read_cover_art(false);
    let file = match Probe::open(path).and_then(|probe| probe.options(options).read()) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(%err, "cannot read embedded lyrics");
            *error = Some(Error::Other(err.into()));
            return;
        }
    };
    let other = file.tags().iter().filter(|t| t.tag_type() != file.primary_tag_type());
    // `lofty` 0.26 maps FLAC's LYRICS and UNSYNCEDLYRICS to these keys but not UNSYNCLYRICS, and
    // leaves ID3 SYLT to a reader of its own.
    for tag in file.primary_tag().into_iter().chain(other) {
        for key in [ItemKey::Lyrics, ItemKey::UnsyncLyrics] {
            for (n, text) in tag.get_strings(key).enumerate() {
                if text.len() <= MAX_LYRIC_DOCUMENT {
                    docs.push(LyricDocument {
                        id: format!("{:?}-{key:?}-{n}", tag.tag_type()),
                        origin: Some(LyricOrigin::Embedded),
                        original: text.to_owned(),
                        segment,
                        ..Default::default()
                    });
                }
            }
        }
    }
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
        tag.insert_text(ItemKey::Lyrics, "[0:02]em<0:02.5>bedded".into());
        tag.save_to_path(&path, Default::default()).unwrap();
        fs::write(path.with_extension("lrc"), "plain").unwrap();
        fs::write(path.with_extension("LRC"), "[0:00]intro\n[0:01]fi<0:01.5>rst\n[offset:100]")
            .unwrap();
        fs::write(path.with_extension("trans.LRC"), "[0:01]第一\n[offset:100]").unwrap();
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
        assert_eq!(&*first.groups()[1].translation[0], "第一");
        let second = load(cut, None).unwrap();
        assert_eq!(second.groups()[0].at, 0);
        assert_eq!(&*second.groups()[0].lines[0], "embedded");
        for (t, ms) in [(&first, 900), (&second, 0)] {
            let c = t.cursor(Some(Duration::from_millis(ms)), 0).unwrap();
            assert_eq!(t.groups()[c.group].highlighted(0, c), 2);
        }
        assert!(load(Duration::from_secs(3), None).is_none());
    }

    #[test]
    fn probe_only_formats_have_sidecars_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mka");
        fs::write(&path, "not read").unwrap();
        let docs = |path| match read(path, None).unwrap() {
            LyricAnswer::Documents(docs) => docs.len(),
            LyricAnswer::Instrumental => panic!(),
        };
        assert_eq!(docs(&path), 0);
        fs::write(path.with_extension("lrc"), "[0:00]a").unwrap();
        assert_eq!(docs(&path), 1);
    }
}
