//! CUE sheets: decoding, parsing, and splitting the audio files they reference.
//!
//! The parser is our own as `cue-rw` 0.2 refuses unknown commands, other indents and sheets
//! without a title or performer, all common in rips.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, bail, ensure};
use encoding_rs::{Encoding, GB18030};
use provider::{Gain, ReplayGain};
use unicode_normalization::UnicodeNormalization;

use super::meta::{TrackMeta, parse_number};
use super::scan::{FoundFile, SheetFile};

/// CD frames per second, the unit of CUE timestamps.
const FRAMES_PER_SECOND: u64 = 75;

/// Fields of the whole sheet, shared by its tracks.
#[derive(Debug, Default, PartialEq)]
pub struct Album {
    pub title: Option<String>,
    pub performer: Option<String>,
    pub disc: Option<u32>,
    pub gain: Option<Gain>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub number: u32,
    /// The `FILE` name as written in the sheet.
    pub file: String,
    /// Position of `INDEX 01`; a pregap before it belongs to the previous track.
    pub start_ms: u64,
    pub title: Option<String>,
    pub performer: Option<String>,
    pub gain: Option<Gain>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Sheet {
    pub album: Album,
    pub tracks: Vec<Track>,
}

/// An audio file split by a sheet.
#[derive(Debug)]
pub struct Claim {
    pub sheet: SheetFile,
    pub album: Rc<Album>,
    /// Ordered by start.
    pub tracks: Vec<Track>,
}

/// One virtual track of a claimed file.
#[derive(Debug)]
pub struct Virtual {
    pub number: u32,
    pub start_ms: u64,
    /// `None` runs to the end of the file; the length its tags give can be an estimate, and
    /// ending there could drop the tail.
    pub end_ms: Option<u64>,
    pub meta: Result<TrackMeta, String>,
}

pub fn read(path: &Path) -> Result<Sheet> {
    let read = || {
        let bytes = std::fs::read(path)?;
        let text = decode(&bytes).context("neither UTF-8 nor GB18030")?;
        parse(&text)
    };
    read().with_context(|| format!("cannot read CUE sheet {}", path.display()))
}

/// A BOM decides; otherwise UTF-8, then GB18030.
pub(crate) fn decode(bytes: &[u8]) -> Option<String> {
    let (encoding, text) = match Encoding::for_bom(bytes) {
        Some((encoding, bom)) => (encoding, &bytes[bom..]),
        None => match std::str::from_utf8(bytes) {
            Ok(text) => return Some(text.to_owned()),
            Err(_) => (GB18030, bytes),
        },
    };
    let (text, had_errors) = encoding.decode_without_bom_handling(text);
    (!had_errors).then(|| text.into_owned())
}

#[derive(Default)]
struct Pending {
    number: u32,
    audio: bool,
    file: Option<String>,
    start_ms: Option<u64>,
    title: Option<String>,
    performer: Option<String>,
    gain: GainParts,
}

#[derive(Default)]
struct GainParts {
    db: Option<f32>,
    peak: Option<f32>,
}

impl GainParts {
    fn gain(&self) -> Option<Gain> {
        // A peak must be positive to serve as a limiting divisor.
        Some(Gain { db: self.db?, peak: self.peak.filter(|peak| *peak > 0.0) })
    }
}

/// Tolerant of indentation, case and unknown commands; data tracks are dropped.
fn parse(text: &str) -> Result<Sheet> {
    let mut sheet = Sheet::default();
    let mut album_gain = GainParts::default();
    let mut file = None;
    let mut track: Option<Pending> = None;
    for (index, line) in text.lines().enumerate() {
        let mut parse_line = || -> Result<()> {
            let (command, rest) = split_word(line);
            match command.to_ascii_uppercase().as_str() {
                "FILE" => file = Some(file_name(rest)),
                "TRACK" => {
                    finish(&mut sheet, track.take());
                    let (number, kind) = split_word(rest);
                    let number = number.parse().context("invalid track number")?;
                    // 0 is the index key of a whole file.
                    ensure!(number > 0, "invalid track number 0");
                    let audio = kind.eq_ignore_ascii_case("AUDIO");
                    track = Some(Pending { number, audio, ..Pending::default() });
                }
                "INDEX" => {
                    let (number, time) = split_word(rest);
                    if let Some(track) = &mut track
                        && number.parse::<u32>() == Ok(1)
                    {
                        track.start_ms = Some(parse_time(time)?);
                        track.file = Some(file.clone().context("INDEX before any FILE")?);
                    }
                }
                "TITLE" => match &mut track {
                    Some(track) => track.title = text_value(rest),
                    None => sheet.album.title = text_value(rest),
                },
                "PERFORMER" => match &mut track {
                    Some(track) => track.performer = text_value(rest),
                    None => sheet.album.performer = text_value(rest),
                },
                "REM" => {
                    let (key, value) = split_word(rest);
                    let value = text_value(value).unwrap_or_default();
                    let in_track = track.is_some();
                    let gain = match &mut track {
                        Some(track) => &mut track.gain,
                        None => &mut album_gain,
                    };
                    match (key.to_ascii_uppercase().as_str(), in_track) {
                        ("DISCNUMBER", false) => sheet.album.disc = value.parse().ok(),
                        ("REPLAYGAIN_ALBUM_GAIN", false) | ("REPLAYGAIN_TRACK_GAIN", true) => {
                            gain.db = parse_number(&value);
                        }
                        ("REPLAYGAIN_ALBUM_PEAK", false) | ("REPLAYGAIN_TRACK_PEAK", true) => {
                            gain.peak = parse_number(&value);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            Ok(())
        };
        parse_line().with_context(|| format!("line {}", index + 1))?;
    }
    finish(&mut sheet, track);
    sheet.album.gain = album_gain.gain();
    let mut numbers: Vec<u32> = sheet.tracks.iter().map(|track| track.number).collect();
    numbers.sort_unstable();
    if let Some(pair) = numbers.windows(2).find(|pair| pair[0] == pair[1]) {
        bail!("track {} appears twice", pair[0]);
    }
    Ok(sheet)
}

fn finish(sheet: &mut Sheet, track: Option<Pending>) {
    let Some(track) = track.filter(|track| track.audio) else { return };
    let (Some(file), Some(start_ms)) = (track.file, track.start_ms) else {
        tracing::debug!("CUE track {} has no INDEX 01; skipped", track.number);
        return;
    };
    sheet.tracks.push(Track {
        number: track.number,
        file,
        start_ms,
        title: track.title,
        performer: track.performer,
        gain: track.gain.gain(),
    });
}

/// First whitespace-separated word and the trimmed rest.
fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (text, ""),
    }
}

/// A quoted string up to its closing quote, or the whole rest; `None` when empty.
fn text_value(rest: &str) -> Option<String> {
    let value = match rest.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map_or(quoted, |(value, _)| value),
        None => rest,
    };
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// `FILE "name" TYPE`; an unquoted name runs up to the last word, the type.
fn file_name(rest: &str) -> String {
    if rest.starts_with('"') {
        return text_value(rest).unwrap_or_default();
    }
    rest.rsplit_once(char::is_whitespace).map_or(rest, |(name, _)| name).trim().to_owned()
}

/// `mm:ss:ff` with 75 frames per second, rounded to milliseconds.
fn parse_time(time: &str) -> Result<u64> {
    let parts: Vec<u64> = time.split(':').map(str::parse).collect::<Result<_, _>>()?;
    let &[minutes, seconds, frames] = parts.as_slice() else { bail!("invalid time {time}") };
    ensure!(seconds < 60 && frames < FRAMES_PER_SECOND, "invalid time {time}");
    // Wide enough that no `u64` minute count overflows.
    let fps = u128::from(FRAMES_PER_SECOND);
    let frames = (u128::from(minutes) * 60 + u128::from(seconds)) * fps + u128::from(frames);
    u64::try_from((frames * 1000 + fps / 2) / fps).with_context(|| format!("time {time} too large"))
}

/// Reads every sheet and claims the walked audio files it references, keyed by index in
/// `files`; a file already claimed by an earlier sheet stays with that one, as rips often ship
/// the same sheet in two encodings.
pub fn claim(sheets: &[SheetFile], files: &[(Vec<u8>, FoundFile)]) -> HashMap<usize, Claim> {
    let names = Names::new(files);
    let mut claims = HashMap::new();
    for sheet_file in sheets {
        let sheet = match read(&sheet_file.path) {
            Ok(sheet) => sheet,
            Err(err) => {
                tracing::warn!("{err:#}");
                continue;
            }
        };
        let album = Rc::new(sheet.album);
        let mut by_file: Vec<(String, Vec<Track>)> = Vec::new();
        for track in sheet.tracks {
            match by_file.iter_mut().find(|(name, _)| *name == track.file) {
                Some((_, tracks)) => tracks.push(track),
                None => by_file.push((track.file.clone(), vec![track])),
            }
        }
        let cue = sheet_file.path.display();
        for (name, mut tracks) in by_file {
            let Some(index) = names.resolve(&sheet_file.path, &name) else {
                tracing::warn!("{cue}: referenced file {name} not found; its tracks are skipped");
                continue;
            };
            if let Some(other) = claims.get(&index).map(|claim: &Claim| claim.sheet.path.display())
            {
                tracing::warn!("{cue}: {name} is already split by {other}; skipped");
                continue;
            }
            tracks.sort_by_key(|track| track.start_ms);
            let claim = Claim { sheet: sheet_file.clone(), album: Rc::clone(&album), tracks };
            claims.insert(index, claim);
        }
    }
    claims
}

/// The walked audio files by the names a sheet may give them.
#[derive(Default)]
struct Names<'a> {
    exact: HashMap<&'a Path, usize>,
    /// By path in NFC.
    composed: HashMap<PathBuf, Vec<usize>>,
    by_stem: HashMap<(PathBuf, String), Vec<usize>>,
}

impl<'a> Names<'a> {
    fn new(files: &'a [(Vec<u8>, FoundFile)]) -> Self {
        let mut names = Self::default();
        for (index, (_, file)) in files.iter().enumerate() {
            names.exact.insert(&file.path, index);
            let path = composed(&file.path);
            if let Some(key) = stem_key(&path) {
                names.by_stem.entry(key).or_default().push(index);
            }
            names.composed.entry(path).or_default().push(index);
        }
        names
    }

    /// The walked file a `FILE` name refers to: that exact path, else the only one equal in NFC,
    /// else the only one with the same stem there (sheets often still name the ripped `.wav`).
    ///
    /// Files copied from macOS often have decomposed names (NFD), while sheets are written in
    /// NFC. The exact path goes first, as most file systems allow both spellings side by side.
    ///
    /// A name with `..` matches nothing: folding it here could name another file than the system
    /// reaches through a linked directory.
    fn resolve(&self, sheet: &Path, name: &str) -> Option<usize> {
        // Sheets written on Windows separate directories with backslashes.
        let name = if cfg!(unix) { name.replace('\\', "/") } else { name.to_owned() };
        // Names such as "" or "." point at a directory, whose stem would match a sibling file.
        Path::new(&name).file_name()?;
        let path: PathBuf = sheet.parent()?.join(name).components().collect();
        if let Some(&index) = self.exact.get(path.as_path()) {
            return Some(index);
        }
        let path = composed(&path);
        let only = |indices: Option<&Vec<usize>>| match indices.map(Vec::as_slice) {
            Some(&[index]) => Some(index),
            _ => None,
        };
        only(self.composed.get(&path)).or_else(|| only(self.by_stem.get(&stem_key(&path)?)))
    }
}

/// `path` in NFC; one that is not Unicode stays as it is.
fn composed(path: &Path) -> PathBuf {
    path.to_str().map_or_else(|| path.to_owned(), |text| text.nfc().collect::<String>().into())
}

/// Directory and case-folded stem.
fn stem_key(path: &Path) -> Option<(PathBuf, String)> {
    let stem = path.file_stem()?.to_string_lossy().to_lowercase();
    Some((path.parent()?.to_owned(), stem))
}

/// Virtual tracks of a claimed file; each ends where the next one in the file starts.
///
/// Sheet fields win; tags of the file fill album-level gaps.
pub fn split(claim: &Claim, file: &Result<TrackMeta, String>) -> Vec<Virtual> {
    let album = &claim.album;
    claim
        .tracks
        .iter()
        .enumerate()
        .map(|(index, track)| {
            let end_ms = claim.tracks.get(index + 1).map(|next| next.start_ms);
            let meta = file.as_ref().map_err(Clone::clone).and_then(|file| {
                let file_end = u64::try_from(file.duration.as_millis()).unwrap_or(u64::MAX);
                let end = end_ms.unwrap_or(file_end);
                if end <= track.start_ms {
                    return Err(format!("CUE track {} is empty", track.number));
                }
                let or_file = |value: &Option<String>, fallback: &[String]| match value {
                    Some(value) => vec![value.clone()],
                    None => fallback.to_vec(),
                };
                let performer = track.performer.as_ref().or(album.performer.as_ref());
                Ok(TrackMeta {
                    title: track.title.clone(),
                    artists: or_file(&performer.cloned(), &file.artists),
                    album: album.title.clone().or_else(|| file.album.clone()),
                    album_artists: or_file(&album.performer, &file.album_artists),
                    disc: album.disc.or(file.disc),
                    track: Some(track.number),
                    duration: std::time::Duration::from_millis(end - track.start_ms),
                    quality: file.quality,
                    // The whole file is one album, so its own track gain is album gain.
                    gain: ReplayGain {
                        track: track.gain,
                        album: album.gain.or(file.gain.album).or(file.gain.track),
                    },
                })
            });
            Virtual { number: track.number, start_ms: track.start_ms, end_ms, meta }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_real_world_sheet() {
        let text = "REM GENRE Pop\r\nREM DISCNUMBER 2\r\nREM REPLAYGAIN_ALBUM_GAIN -7.00 dB\r\n\
            PERFORMER \"Album Artist\"\r\nTITLE \"Album\"\r\nFILE \"CD 1.wav\" WAVE\r\n\
            \tTRACK 01 AUDIO\r\n\t\tTITLE \"One\"\r\n\t\tREM REPLAYGAIN_TRACK_GAIN -6.5 dB\r\n\
            \t\tREM REPLAYGAIN_TRACK_PEAK 0.9\r\n\t\tINDEX 01 00:00:00\r\n\
            track 02 mode1/2352\r\n  INDEX 01 01:00:00\r\n\
            FILE two.flac WAVE\r\n  TRACK 03 AUDIO\r\n    PERFORMER Guest\r\n\
            INDEX 00 00:00:00\r\n    INDEX 01 00:01:74\r\n  TRACK 04 AUDIO\r\n";
        let sheet = parse(text).unwrap();
        let album = Album {
            title: Some("Album".into()),
            performer: Some("Album Artist".into()),
            disc: Some(2),
            gain: Some(Gain { db: -7.0, peak: None }),
        };
        assert_eq!(sheet.album, album);
        let track = |number, file: &str, start_ms| Track {
            number,
            file: file.into(),
            start_ms,
            title: None,
            performer: None,
            gain: None,
        };
        let one = Track {
            title: Some("One".into()),
            gain: Some(Gain { db: -6.5, peak: Some(0.9) }),
            ..track(1, "CD 1.wav", 0)
        };
        let three = Track { performer: Some("Guest".into()), ..track(3, "two.flac", 1987) };
        assert_eq!(sheet.tracks, [one, three]);
        let twice =
            "FILE a WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 01 AUDIO\nINDEX 01 00:01:00";
        assert!(parse(twice).is_err());
        let sheet =
            |track: &str, time: &str| format!("FILE a WAVE\nTRACK {track} AUDIO\nINDEX 01 {time}");
        assert!(parse(&sheet("01", "999999999999999999:00:00")).is_err(), "overflows");
        assert!(parse(&sheet("00", "00:00:00")).is_err(), "0 marks a whole file");
    }

    fn found(paths: &[&str]) -> Vec<(Vec<u8>, FoundFile)> {
        let file = |path: &&str| {
            let path = PathBuf::from(path);
            let key = store::path::path_blob(&path).unwrap();
            let (mtime, class) = (std::time::UNIX_EPOCH, crate::scan::FileClass::Decodable);
            (key, FoundFile { root: 0, path, size: 0, mtime, class })
        };
        paths.iter().map(file).collect()
    }

    #[test]
    fn a_file_name_without_a_file_matches_nothing() {
        let files = found(&["/music/album.flac"]);
        for name in ["", ".", "sub/.."] {
            let sheet = Path::new("/music/album/a.cue");
            assert_eq!(Names::new(&files).resolve(sheet, name), None, "{name:?}");
        }
    }

    #[test]
    fn file_names_match_across_unicode_forms() {
        let (nfc, nfd) = ("\u{e9}", "e\u{301}");
        let resolve = |paths: &[&str], name: &str| {
            Names::new(&found(paths)).resolve(Path::new("/music/a.cue"), name)
        };
        let decomposed = format!("/music/{nfd}/{nfd}.flac");
        let sibling = format!("/music/{nfd}/{nfd}.mp3");
        let composed = format!("/music/{nfc}/{nfc}.flac");
        let name = |form: &str, ext: &str| format!("{form}/{form}.{ext}");
        assert_eq!(resolve(&[&sibling, &decomposed], &name(nfc, "flac")), Some(1));
        assert_eq!(resolve(&[&composed], &name(nfd, "flac")), Some(0));
        assert_eq!(resolve(&[&decomposed], &name(nfc, "wav")), Some(0), "by stem");
        let both = [decomposed.as_str(), composed.as_str()];
        assert_eq!(resolve(&both, &name(nfc, "flac")), Some(1), "the exact spelling wins");
        assert_eq!(resolve(&both, &name(nfd, "flac")), Some(0), "the exact spelling wins");
        assert_eq!(resolve(&both, &name(nfc, "flac").replace('/', "\\")), Some(1));
        let alternate = format!("/music/{nfc}//{nfc}.flac");
        assert_eq!(
            resolve(&[&decomposed, &alternate], &name(nfc, "flac")),
            Some(1),
            "equivalent separators preserve the exact match"
        );
    }

    #[test]
    fn decodes_by_bom_then_utf8_then_gb18030() {
        assert_eq!(decode("\u{feff}标题".as_bytes()).unwrap(), "标题");
        assert_eq!(decode("标题".as_bytes()).unwrap(), "标题");
        assert_eq!(decode(&[0xB1, 0xEA, 0xCC, 0xE2]).unwrap(), "标题");
        assert_eq!(decode(&[0xFF, 0xFE, 0x07, 0x68]).unwrap(), "标");
    }
}
