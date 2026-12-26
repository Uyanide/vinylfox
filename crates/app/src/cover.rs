//! Current artwork. A worker reads, decodes and encodes it; the main thread draws the encoded
//! cells into the slot the UI lays out.
//!
//! The next track's artwork is made ready the same way ahead of time, so a track
//! change shows it in the same frame.

mod accent;
mod color;
mod worker;

pub use color::dark;

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::Sender,
    },
};

use image::DynamicImage;
use provider::Providers;
use provider::{ArtworkSource, TrackRef};
use ratatui::{
    buffer::Buffer,
    layout::{Rect, Size},
    widgets::Widget,
};
use ratatui_image::{FontSize, Image, Resize, picker::ProtocolType, picker::cap_parser::Parser};
use tokio::{runtime::Handle, sync::watch, task::JoinSet};
use ui::{Accent, CoverArt, CoverPlace};

use crate::{
    consts::COVER_DIR_NAME,
    event::AppEvent,
    model::{Target, Targets},
    terminal::probe::{Capabilities, CellTracker, ColorDepth},
    worker::Worker,
};

/// Encodings kept per artwork, one per slot size: Play's slot and the card's, so switching
/// pages shows the cover at once instead of waiting for an encode.
const KEPT_SLOTS: usize = 2;

#[derive(Clone, Default)]
struct Request {
    seq: u64,
    targets: Targets,
    size: Option<Size>,
    /// The cell to encode for, once the terminal resized.
    cell: Option<FontSize>,
}

/// The artwork of the track expected next, encoded for the slots in use.
#[derive(Debug)]
pub struct Ready {
    target: Target,
    source: u64,
    images: Vec<Arc<Encoded>>,
    accent: Option<Accent>,
}

#[derive(Debug)]
pub struct Reply {
    location: Option<Location>,
    seq: u64,
    /// The artwork generation the image and accent belong to.
    source: u64,
    image: Option<Arc<Encoded>>,
    accent: Option<Accent>,
}

#[derive(Debug)]
struct Encoded {
    slot: Size,
    /// The cell it was encoded for.
    cell: FontSize,
    cells: Buffer,
    kitty: Option<Kitty>,
    over_grid: bool,
}

/// What a kitty image needs besides its placeholder cells.
#[derive(Debug)]
struct Kitty {
    /// The one-shot transfer ratatui-image prefixes to the first cell, kept to send again.
    transfer: String,
    /// Frees the image in the terminal once no slot shows it.
    delete: String,
}

struct Shown {
    image: Arc<Encoded>,
    transmitted: bool,
}

#[derive(Default)]
pub struct Cover {
    location: Option<Location>,
    /// Holds the latest request only. Dropping it also wakes a worker awaiting a remote
    /// response.
    jobs: Option<watch::Sender<Request>>,
    wanted: Request,
    next: Option<Ready>,
    /// The artwork generation `images` and `accent` belong to.
    source: u64,
    /// Encodings of the current artwork, most recent first.
    images: Vec<Shown>,
    accent: Option<Accent>,
    tracker: Option<CellTracker>,
    /// Kitty deletions of dropped images, sent with the next cell drawn.
    deletions: String,
}

/// The widest slot's side in pixels; slots are square. The same cached image serves every
/// slot, including after a page switch.
fn cover_side(caps: &Capabilities) -> u32 {
    u32::from(ui::MAX_COVER_WIDTH) * u32::from(caps.picker.font_size().width)
}

impl Cover {
    /// With `export`, the data dir, the current artwork is also kept where media controls
    /// can point the OS to it.
    pub fn spawn(
        export: Option<&Path>,
        disk: Option<playback::cache::Cache>,
        caps: Capabilities,
        providers: Providers,
        runtime: Handle,
        tx: Sender<AppEvent>,
    ) -> std::io::Result<(Self, Worker)> {
        let tracker = CellTracker::new(caps.picker.font_size());
        let (jobs, worker) = worker::start(export, disk, caps, providers, runtime, tx)?;
        Ok((Self { jobs: Some(jobs), tracker, ..Self::default() }, worker))
    }

    /// The cell's size after the terminal resized, which a font change does too; the next
    /// draw asks for encodings that fit it.
    ///
    /// Until they come, images made of cells stay on screen; the others, of a fixed size in
    /// pixels, are left out.
    pub fn resized(&mut self) -> Option<FontSize> {
        let cell = self.tracker.as_ref()?.read()?;
        if self.wanted.cell != Some(cell) {
            self.wanted.cell = Some(cell);
            self.wanted.size = None;
        }
        Some(cell)
    }

    #[cfg(test)]
    fn refresh(&mut self, current: Option<&TrackRef>, next: Option<&TrackRef>) {
        let mut targets = self.wanted.targets.clone();
        targets.follow(current, next);
        self.follow(&targets);
    }

    pub fn follow(&mut self, targets: &Targets) {
        let wanted = &self.wanted.targets;
        if wanted.current == targets.current && wanted.next == targets.next {
            return;
        }
        // A new generation of the same track refreshes the published artwork in place.
        if wanted.track() != targets.track() {
            self.location = None;
            let ready = self.next.take_if(|ready| Some(&ready.target) == targets.current.as_ref());
            self.accent = ready.as_ref().and_then(|ready| ready.accent);
            match ready {
                // The same artwork stays on screen as it is.
                Some(ready) if ready.source == self.source && !self.images.is_empty() => {}
                Some(ready) => {
                    self.drop_images(0);
                    self.source = ready.source;
                    let shown = |image| Shown { image, transmitted: false };
                    self.images = ready.images.into_iter().map(shown).collect();
                }
                None => self.drop_images(0),
            }
        }
        if self.wanted.targets.next != targets.next {
            self.next = None;
        }
        self.wanted.targets = targets.clone();
        self.request();
    }

    /// Takes the next track's artwork, unless another track follows by now.
    pub fn receive_next(&mut self, ready: Ready) {
        if self.wanted.targets.next.as_ref() == Some(&ready.target) {
            self.next = Some(ready);
        }
    }

    fn request(&mut self) {
        self.wanted.seq += 1;
        if let Some(jobs) = &self.jobs {
            jobs.send_replace(self.wanted.clone());
        }
    }

    /// Keeps the first `kept` images; kitty ones already sent are freed with the next draw.
    fn drop_images(&mut self, kept: usize) {
        for shown in self.images.drain(kept.min(self.images.len())..) {
            if let Some(kitty) = shown.image.kitty.as_ref().filter(|_| shown.transmitted) {
                self.deletions.push_str(&kitty.delete);
            }
        }
    }

    /// Takes the reply to the latest request; whether the frame changes.
    pub fn receive(&mut self, reply: Reply) -> bool {
        if reply.seq != self.wanted.seq {
            return false;
        }
        self.location = reply.location;
        let mut changed = reply.accent != self.accent;
        self.accent = reply.accent;
        if reply.source != self.source {
            self.source = reply.source;
            changed |= !self.images.is_empty();
            self.drop_images(0);
        }
        if let Some(image) = reply.image {
            if let Some(at) = self.images.iter().position(|shown| Arc::ptr_eq(&shown.image, &image))
            {
                let shown = self.images.remove(at);
                self.images.insert(0, shown);
            } else {
                if let Some(at) = self.images.iter().position(|s| s.image.slot == image.slot) {
                    let stale = self.images.remove(at);
                    self.images.push(stale);
                    self.drop_images(self.images.len() - 1);
                }
                self.images.insert(0, Shown { image, transmitted: false });
                self.drop_images(KEPT_SLOTS);
                changed = true;
            }
        }
        changed
    }

    /// Where the current artwork can be read from outside, once the worker exported it.
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }

    pub fn art(&self) -> CoverArt {
        CoverArt { shown: !self.images.is_empty(), accent: self.accent }
    }

    /// The terminal was cleared: kitty images are sent again with their next draw.
    pub fn repaint(&mut self) {
        for shown in &mut self.images {
            shown.transmitted = false;
        }
    }

    pub fn draw(&mut self, buf: &mut Buffer, place: CoverPlace, windows: &[Rect]) {
        if let Some(size) = place.at.map(Rect::as_size)
            && self.wanted.size != Some(size)
        {
            self.wanted.size = Some(size);
            if self.wanted.targets.current.is_some() {
                self.request();
            }
        }
        let Some(at) = place.at else { return };
        let Some(shown) = self.images.iter_mut().find(|shown| shown.image.slot == at.as_size())
        else {
            return;
        };
        let image = &shown.image;
        // Its pixels cover other cells than its area says, maybe past the slot.
        if image.over_grid && self.wanted.cell.is_some_and(|cell| cell != image.cell) {
            return;
        }
        let mut area = image.cells.area;
        area.x = at.x + (at.width - area.width) / 2;
        area.y = at.y + (at.height - area.height) / 2;
        if image.over_grid && windows.iter().any(|w| w.intersects(area)) {
            return;
        }
        let mut prefix = std::mem::take(&mut self.deletions);
        let deletions = prefix.len();
        if let Some(kitty) = image.kitty.as_ref().filter(|_| !shown.transmitted) {
            prefix.push_str(&kitty.transfer);
            shown.transmitted = true;
        }
        let mut cut_row = None;
        for (pos, cell) in area.positions().zip(&image.cells.content) {
            if windows.iter().any(|w| w.contains(pos)) {
                cut_row = Some(pos.y);
                continue;
            }
            // Kitty infers a placeholder's position from the one to its left (graphics
            // protocol, "Unicode placeholders"); ratatui-image spells it in column 0 only.
            //
            // Past a covered cell the row would show the wrong part, so it is left out.
            if image.kitty.is_some() && cut_row == Some(pos.y) {
                continue;
            }
            buf[pos].clone_from(cell);
            if !prefix.is_empty() {
                buf[pos].set_symbol(&format!("{}{}", std::mem::take(&mut prefix), cell.symbol()));
            }
        }
        // Nothing was drawn: what was not sent waits for the next draw.
        if !prefix.is_empty() {
            shown.transmitted &= prefix.len() == deletions;
            prefix.truncate(deletions);
            self.deletions = prefix;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Location {
    File(PathBuf),
}

/// The current artwork as a file of its own directory, a new name per track: OS media
/// panels cache images by URL.
struct Export {
    dir: PathBuf,
    file: Option<(TrackRef, u64, tempfile::NamedTempFile)>,
}

impl Export {
    fn new(data: &Path) -> Self {
        let data = std::path::absolute(data).unwrap_or_else(|_| data.to_owned());
        let dir = data.join(COVER_DIR_NAME);
        // The data lock keeps other instances out, so whatever is here a crash left behind.
        if let Err(err) = std::fs::remove_dir_all(&dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, "cannot clear exported covers");
        }
        Self { dir, file: None }
    }

    fn location(&mut self, track: Option<&TrackRef>, cache: &Cache) -> Option<Location> {
        if let Some((old, generation, file)) = &self.file
            && Some(old) == track
            && *generation == cache.generation
        {
            return Some(Location::File(file.path().to_owned()));
        }
        self.file = track
            .zip(cache.bytes.as_deref())
            .and_then(|(track, bytes)| Some((track.clone(), cache.generation, self.write(bytes)?)));
        self.file.as_ref().map(|(_, _, file)| Location::File(file.path().to_owned()))
    }

    /// The suffix names the format: readers such as SMTC go by it rather than the content.
    /// An image of no known format is not exported, as nothing could show it.
    fn write(&self, bytes: &[u8]) -> Option<tempfile::NamedTempFile> {
        let format = image::guess_format(bytes).ok()?;
        let suffix = format!(".{}", format.extensions_str().first()?);
        let written = std::fs::create_dir_all(&self.dir).and_then(|()| {
            let mut file = tempfile::Builder::new().suffix(&suffix).tempfile_in(&self.dir)?;
            file.write_all(bytes)?;
            Ok(file)
        });
        written.inspect_err(|err| tracing::warn!(%err, "cannot export cover")).ok()
    }
}

fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    image::load_from_memory(bytes)
        .inspect_err(|err| tracing::warn!(%err, "cannot decode artwork"))
        .ok()
}

/// The image no larger than the widest slot shows it.
fn bounded(image: DynamicImage, caps: &Capabilities) -> Arc<DynamicImage> {
    let side = cover_side(caps);
    Arc::new(if image.width() > side || image.height() > side {
        image.thumbnail(side, side)
    } else {
        image
    })
}

/// One artwork and what was made of it; clones share the pixels.
#[derive(Clone, Default)]
struct Cache {
    /// Unique to the bytes; tells the main thread a new artwork from a new encoding.
    generation: u64,
    bytes: Option<Arc<[u8]>>,
    source: Option<Arc<DynamicImage>>,
    /// Most recent first, at most `KEPT_SLOTS`.
    encoded: Vec<Arc<Encoded>>,
    accent: Option<Accent>,
}

impl Cache {
    fn load(bytes: Option<Vec<u8>>, caps: &Capabilities) -> Self {
        static GENERATIONS: AtomicU64 = AtomicU64::new(1);
        let generation = GENERATIONS.fetch_add(1, Ordering::Relaxed);
        let mut accent = None;
        let source = bytes.as_ref().and_then(|bytes| {
            let image = decode(bytes)?;
            accent = accent::extract(&image, caps.canvas.rgb(), caps.canvas.depth());
            Some(bounded(image, caps))
        });
        Self { generation, bytes: bytes.map(Into::into), source, encoded: Vec::new(), accent }
    }

    /// Starts over from the bytes for another cell size; it stays the same artwork.
    fn refit(&mut self, caps: &Capabilities) {
        self.encoded.clear();
        self.source = self.bytes.as_deref().and_then(decode).map(|image| bounded(image, caps));
    }

    /// The artwork `bytes` hold: this one when they are the same.
    fn of(&self, bytes: Vec<u8>, caps: &Capabilities) -> Self {
        if self.bytes.as_deref() == Some(&bytes[..]) {
            self.clone()
        } else {
            Self::load(Some(bytes), caps)
        }
    }

    fn replace(&mut self, bytes: Option<Vec<u8>>, caps: &Capabilities) {
        if bytes.as_deref() != self.bytes.as_deref() {
            *self = Self::load(bytes, caps);
        }
    }

    fn encode(&mut self, slot: Size, caps: &Capabilities) -> Option<Arc<Encoded>> {
        let source = self.source.as_ref()?;
        if let Some(at) = self.encoded.iter().position(|image| image.slot == slot) {
            let image = self.encoded.remove(at);
            self.encoded.insert(0, image.clone());
            return Some(image);
        }
        let kind = caps.picker.protocol_type();
        if kind == ProtocolType::Halfblocks && caps.canvas.depth() == ColorDepth::Ansi {
            return None;
        }
        let proto = caps
            .picker
            .new_protocol(
                DynamicImage::clone(source),
                slot,
                Resize::Scale(Some(image::imageops::FilterType::Triangle)),
            )
            .inspect_err(|err| tracing::warn!(%err, "cannot encode artwork"))
            .ok()?;
        let size = proto.size();
        let area = Rect::new(0, 0, size.width, size.height);
        let mut cells = Buffer::empty(area);
        Image::new(&proto).render(area, &mut cells);
        let mut kitty = None;
        if kind == ProtocolType::Kitty {
            // The transfer goes out with the first render only; a second render leaves the
            // bare placeholder, which tells the transfer apart.
            let first = cells[(0, 0)].symbol().to_owned();
            Image::new(&proto).render(area, &mut cells);
            let Some(transfer) = first.strip_suffix(cells[(0, 0)].symbol()) else {
                tracing::warn!("kitty image without an in-band transfer");
                return None;
            };
            kitty = Some(Kitty {
                delete: kitty_delete(transfer, caps.picker.tmux_detected()),
                transfer: transfer.to_owned(),
            });
        } else if kind == ProtocolType::Halfblocks && caps.canvas.depth() == ColorDepth::Indexed {
            for cell in &mut cells.content {
                cell.fg = quantize(cell.fg);
                cell.bg = quantize(cell.bg);
            }
        }
        let over_grid = matches!(kind, ProtocolType::Sixel | ProtocolType::Iterm2);
        let image =
            Arc::new(Encoded { slot, cell: caps.picker.font_size(), cells, kitty, over_grid });
        self.encoded.insert(0, image.clone());
        self.encoded.truncate(KEPT_SLOTS);
        Some(image)
    }
}

/// Deletes the image `transfer` sends, by its id, freeing its data (`d=I`).
fn kitty_delete(transfer: &str, tmux: bool) -> String {
    let Some(id) = transfer.split([',', ';']).find_map(|field| field.strip_prefix("i=")) else {
        tracing::warn!("kitty transfer without an image id; the image stays in the terminal");
        return String::new();
    };
    let (start, escape, end) = Parser::tmux_start_escape_end(tmux);
    format!("{start}{escape}_Ga=d,d=I,i={id},q=2{escape}\\{end}")
}

#[expect(clippy::disallowed_types, reason = "quantizes image pixels, not a UI style")]
fn quantize(color: ratatui::style::Color) -> ratatui::style::Color {
    use ratatui::style::Color;
    let Color::Rgb(r, g, b) = color else { return color };
    Color::Indexed(color::nearest_srgb([r, g, b]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_image::picker::Picker;
    use std::sync::mpsc;

    const RED: &[u8] = include_bytes!("../tests/fixtures/artwork/red.png");
    const BLUE: &[u8] = include_bytes!("../tests/fixtures/artwork/blue.png");
    const SLOT: Rect = Rect::new(0, 0, 12, 6);
    const CARD: Rect = Rect::new(0, 0, 8, 4);

    fn capabilities(kind: ProtocolType, colors: ColorDepth) -> Capabilities {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(kind);
        Capabilities {
            picker,
            canvas: ui::Canvas::resolve(config::Background::Auto, Default::default(), colors),
        }
    }

    fn place(at: Rect) -> CoverPlace {
        CoverPlace { at: Some(at) }
    }

    fn reply(seq: u64, cache: &mut Cache, slot: Rect, caps: &Capabilities) -> Reply {
        let image = cache.encode(slot.as_size(), caps);
        Reply { location: None, seq, source: cache.generation, image, accent: cache.accent }
    }

    #[test]
    fn dropping_cover_cancels_a_redirected_download() -> anyhow::Result<()> {
        use std::time::{Duration, Instant};
        let wait = Duration::from_secs(3);
        let (server, provider) = crate::http::fixture::Server::start()?;
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let (tx, rx) = mpsc::channel();
        let dir = tempfile::tempdir()?;
        let client = crate::http::fixture::client()?;
        let disk = playback::cache::Cache::new(dir.path().into(), 0, client);
        let caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor);
        let (mut cover, worker) = Cover::spawn(
            None,
            Some(disk),
            caps,
            Providers::from([(provider.id(), provider)]),
            runtime.handle().clone(),
            tx,
        )?;
        cover.refresh(Some(&TrackRef { provider: "remote".into(), id: "1".into() }), None);
        write!(
            server.accept()?,
            "HTTP/1.1 302 Found\r\nLocation: /image\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )?;
        let _stalled = server.accept()?;
        drop(cover);
        assert!(matches!(rx.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Disconnected)));
        worker.finish(Instant::now() + wait);
        Ok(())
    }

    #[test]
    fn the_next_artwork_is_fetched_once_beside_the_current_and_shown_at_once() -> anyhow::Result<()>
    {
        use std::time::{Duration, Instant};
        let wait = Duration::from_secs(3);
        let (server, provider) = crate::http::fixture::Server::start()?;
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let (tx, rx) = mpsc::channel();
        let dir = tempfile::tempdir()?;
        let disk = playback::cache::Cache::new(
            dir.path().into(),
            1024 * 1024,
            crate::http::fixture::client()?,
        );
        let (mut cover, worker) = Cover::spawn(
            None,
            Some(disk.clone()),
            capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor),
            Providers::from([(provider.id(), provider)]),
            runtime.handle().clone(),
            tx,
        )?;
        let track = |id: &str| TrackRef { provider: "remote".into(), id: id.into() };
        let answer = |mut socket: std::net::TcpStream, bytes: &[u8]| {
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length:";
            write!(socket, "{head} {}\r\n\r\n", bytes.len())?;
            socket.write_all(bytes)
        };
        // Handles one event; whether it was the next track's artwork.
        let turn = |cover: &mut Cover| match rx.recv_timeout(wait)? {
            AppEvent::Cover(reply) => {
                cover.receive(reply);
                anyhow::Ok(false)
            }
            AppEvent::NextCover(ready) => {
                cover.receive_next(ready);
                Ok(true)
            }
            _ => unreachable!(),
        };
        let mut buf = Buffer::empty(SLOT);

        runtime.block_on(disk.cache_artwork(&track("a"), BLUE.to_vec()));
        cover.draw(&mut buf, place(SLOT), &[]);
        cover.refresh(Some(&track("a")), Some(&track("b")));
        answer(server.accept()?, RED)?;
        assert!(!turn(&mut cover)?);
        // The next one's server stalls; the current one still follows its slot.
        let stalled = server.accept()?;
        cover.draw(&mut buf, place(CARD), &[]);
        assert!(!turn(&mut cover)?);
        assert_eq!(cover.images.len(), 2);

        // Current before it arrived: the same request answers.
        cover.refresh(Some(&track("b")), Some(&track("c")));
        assert!(!cover.art().shown);
        answer(stalled, BLUE)?;
        assert!(!turn(&mut cover)?);
        assert!(cover.art().shown);

        answer(server.accept()?, RED)?;
        assert!(turn(&mut cover)?);
        let blue = cover.art().accent;
        cover.refresh(Some(&track("c")), None);
        assert!(cover.art().shown && cover.art().accent != blue, "without waiting for a reply");
        assert_eq!(cover.images.len(), 2, "both slots");
        assert!(!turn(&mut cover)?);
        assert_eq!(cover.images.len(), 2);

        assert_eq!(disk.artwork(&track("a")).as_deref(), Some(BLUE));
        assert!(disk.artwork(&track("b")).is_none());
        drop(cover);
        worker.finish(Instant::now() + wait);
        Ok(())
    }

    #[test]
    fn local_refresh_keeps_the_published_cover_until_replaced() -> anyhow::Result<()> {
        use std::{
            fs,
            time::{Duration, Instant},
        };
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("music");
        fs::create_dir(&root)?;
        fs::write(root.join("track.flac"), include_bytes!("../tests/fixtures/audio/flac16.flac"))?;
        let image = root.join("cover.png");
        fs::write(&image, RED)?;
        let db = dir.path().join("store.db");
        let store = store::Store::spawn(store::open(&db)?)?;
        library::sync(&store.handle(), &[root], &[], &Default::default())?;
        let reader = store::open_reader(&db)?;
        let track =
            store::refs::local(reader.query_row("SELECT id FROM tracks", [], |r| r.get(0))?);
        let local: Arc<dyn provider::Provider> =
            Arc::new(library::local::LocalProvider::new(reader));
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).build()?;
        let (tx, rx) = mpsc::channel();
        let (mut cover, worker) = Cover::spawn(
            Some(dir.path()),
            None,
            capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor),
            Providers::from([(local.id(), local)]),
            runtime.handle().clone(),
            tx,
        )?;
        let wait = Duration::from_secs(3);
        let receive = |cover: &mut Cover| -> anyhow::Result<()> {
            let AppEvent::Cover(reply) = rx.recv_timeout(wait)? else { unreachable!() };
            cover.receive(reply);
            Ok(())
        };
        let mut targets = Targets::default();
        targets.follow(Some(&track), None);
        cover.draw(&mut Buffer::empty(SLOT), place(SLOT), &[]);
        cover.follow(&targets);
        receive(&mut cover)?;
        let mut refresh = |cover: &mut Cover| -> anyhow::Result<()> {
            let accent = cover.art().accent.unwrap();
            let published = cover.location().unwrap().clone();
            targets.invalidate(true);
            targets.follow(Some(&track), None);
            cover.follow(&targets);
            assert!(cover.art().shown);
            assert_eq!(cover.art().accent, Some(accent));
            assert_eq!(cover.location(), Some(&published));
            receive(cover)
        };
        let original = cover.location().unwrap().clone();
        let red = cover.art().accent;
        refresh(&mut cover)?;
        assert_eq!(cover.location(), Some(&original));
        fs::write(&image, BLUE)?;
        refresh(&mut cover)?;
        let Location::File(path) = cover.location().unwrap();
        assert_eq!(fs::read(path)?, BLUE);
        assert_ne!(cover.art().accent, red);
        fs::remove_file(&image)?;
        refresh(&mut cover)?;
        assert!(!cover.art().shown);
        assert!(cover.art().accent.is_none());
        assert!(cover.location().is_none());
        drop(cover);
        worker.finish(Instant::now() + wait);
        store.close();
        Ok(())
    }

    #[test]
    fn only_the_current_reply_can_replace_or_clear_the_cover() {
        let mut cover = Cover::default();
        let track = |id: &str| TrackRef { provider: "test".into(), id: id.into() };
        let mut cache = Cache::default();
        let caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor);
        cache.replace(Some(RED.to_vec()), &caps);
        cover.refresh(Some(&track("a")), None);
        assert!(cover.receive(reply(1, &mut cache, SLOT, &caps)));
        cover.refresh(Some(&track("b")), None);
        assert!(!cover.art().shown);
        assert!(cover.art().accent.is_none());
        cover.refresh(Some(&track("a")), None);
        assert!(!cover.receive(Reply {
            location: None,
            seq: 2,
            source: 9,
            image: None,
            accent: None
        }));
        assert!(!cover.art().shown);
        cache.replace(Some(RED.to_vec()), &caps);
        assert!(cover.receive(reply(3, &mut cache, SLOT, &caps)));
        assert!(cover.art().shown);
        assert!(cover.art().accent.is_some());
        cover.refresh(None, None);
        assert!(cover.art().accent.is_none());
        cache.replace(None, &caps);
        assert!(!cover.receive(reply(4, &mut cache, SLOT, &caps)));
        assert!(!cover.receive(Reply {
            location: None,
            seq: 3,
            source: 1,
            image: None,
            accent: None
        }));
        assert!(!cover.art().shown);
    }

    #[test]
    fn halfblocks_follow_the_color_depth() {
        // This gradient sample maps to brown (94) in sRGB and red (88) in Oklab.
        let source = image::RgbImage::from_pixel(1, 1, image::Rgb([128, 62, 43]));
        let mut cache = Cache { source: Some(Arc::new(source.into())), ..Default::default() };
        let caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Indexed);
        let image = cache.encode(SLOT.as_size(), &caps).unwrap();
        assert_eq!(image.cells[(0, 0)].bg, ratatui::style::Color::Indexed(94));
        let caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Ansi);
        let mut cache = Cache::default();
        cache.replace(Some(RED.to_vec()), &caps);
        assert!(cache.encode(SLOT.as_size(), &caps).is_none());
    }

    #[test]
    fn both_slots_stay_ready_until_the_artwork_changes() {
        let caps = capabilities(ProtocolType::Kitty, ColorDepth::Truecolor);
        let mut cache = Cache::default();
        cache.replace(Some(RED.to_vec()), &caps);
        let mut cover = Cover::default();
        cover.refresh(Some(&TrackRef { provider: "test".into(), id: "a".into() }), None);
        assert!(cover.receive(reply(cover.wanted.seq, &mut cache, SLOT, &caps)));
        let mut buf = Buffer::empty(SLOT);
        cover.draw(&mut buf, place(CARD), &[]);
        assert!(cover.receive(reply(cover.wanted.seq, &mut cache, CARD, &caps)));
        for at in [SLOT, CARD] {
            let mut buf = Buffer::empty(SLOT);
            cover.draw(&mut buf, place(at), &[]);
            assert!(buf[(0, 0)].symbol().contains("_G"), "{at:?} drawn at once");
        }
        cache.replace(Some(BLUE.to_vec()), &caps);
        assert!(cover.receive(reply(cover.wanted.seq, &mut cache, CARD, &caps)));
        assert_eq!(cover.images.len(), 1);
        let mut buf = Buffer::empty(SLOT);
        cover.draw(&mut buf, place(CARD), &[]);
        assert_eq!(buf[(0, 0)].symbol().matches("a=d,d=I").count(), 2, "both freed");
    }

    #[test]
    fn kitty_rows_end_at_a_window_and_the_transfer_takes_the_first_drawn_cell() {
        let caps = capabilities(ProtocolType::Kitty, ColorDepth::Truecolor);
        let mut cache = Cache::default();
        cache.replace(Some(RED.to_vec()), &caps);
        let mut cover = Cover::default();
        assert!(cover.receive(reply(0, &mut cache, SLOT, &caps)));
        let mut buf = Buffer::empty(SLOT);
        cover.draw(&mut buf, place(SLOT), &[SLOT]);
        assert!(!cover.images[0].transmitted);
        cover.draw(&mut buf, place(SLOT), &[Rect::new(0, 0, 1, 1)]);
        assert!((0..SLOT.width).all(|x| buf[(x, 0)].symbol() == " "), "row 0 left out");
        assert!(buf[(0, 1)].symbol().contains("_G"));
        let mut buf = Buffer::empty(SLOT);
        cover.draw(&mut buf, place(SLOT), &[]);
        assert!(buf.content.iter().all(|cell| !cell.symbol().contains("_G")));
        cover.repaint();
        cover.draw(&mut buf, place(SLOT), &[]);
        assert!(buf[(0, 0)].symbol().contains("_G"));
    }

    #[test]
    fn another_cell_size_replaces_the_encoding_in_the_same_slot() {
        let mut caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor);
        let mut cache = Cache::default();
        cache.replace(Some(RED.to_vec()), &caps);
        let mut cover = Cover::default();
        assert!(cover.receive(reply(0, &mut cache, SLOT, &caps)));
        assert_eq!(cover.images[0].image.cells.area.as_size(), SLOT.as_size());
        caps.picker.set_font_size(FontSize::new(10, 30));
        cache.refit(&caps);
        assert!(cover.receive(reply(0, &mut cache, SLOT, &caps)));
        assert_eq!(cover.images.len(), 1);
        assert_eq!(cover.images[0].image.cells.area.as_size(), Size::new(12, 4));
    }

    #[test]
    fn pixel_protocols_wait_for_an_encoding_that_fits_the_cell() {
        for kind in [ProtocolType::Sixel, ProtocolType::Iterm2] {
            let mut caps = capabilities(kind, ColorDepth::Truecolor);
            let mut cache = Cache::default();
            cache.replace(Some(RED.to_vec()), &caps);
            let mut cover = Cover::default();
            let next = TrackRef { provider: "local".into(), id: "next".into() };
            cover.refresh(None, Some(&next));
            cache.encode(SLOT.as_size(), &caps);
            cover.receive_next(Ready {
                target: cover.wanted.targets.next.clone().unwrap(),
                source: cache.generation,
                images: cache.encoded.clone(),
                accent: None,
            });
            caps.picker.set_font_size(FontSize::new(5, 10));
            cover.wanted.cell = Some(caps.picker.font_size());
            // The next track brings an encoding made before the font changed.
            cover.refresh(Some(&next), None);
            assert_eq!(cover.images.len(), 1);
            let mut buf = Buffer::empty(SLOT);
            cover.draw(&mut buf, place(SLOT), &[]);
            assert_eq!(buf, Buffer::empty(SLOT));
            cache.refit(&caps);
            assert!(cover.receive(reply(cover.wanted.seq, &mut cache, SLOT, &caps)));
            cover.draw(&mut buf, place(SLOT), &[]);
            assert_ne!(buf[(0, 0)].symbol(), " ");
        }
    }

    #[test]
    fn pixel_protocols_leave_overlapping_windows_clear() {
        for kind in [ProtocolType::Sixel, ProtocolType::Iterm2] {
            let caps = capabilities(kind, ColorDepth::Truecolor);
            let mut cache = Cache::default();
            cache.replace(Some(RED.to_vec()), &caps);
            let mut cover = Cover::default();
            assert!(cover.receive(reply(0, &mut cache, SLOT, &caps)));
            let mut buf = Buffer::empty(SLOT);
            cover.draw(&mut buf, place(SLOT), &[Rect::new(11, 5, 1, 1)]);
            assert_eq!(buf, Buffer::empty(SLOT));
            cover.draw(&mut buf, place(SLOT), &[Rect::new(12, 5, 1, 1)]);
            assert_ne!(buf[(0, 0)].symbol(), " ");
        }
    }
}
