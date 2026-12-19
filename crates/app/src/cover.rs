//! Current artwork. A worker reads, decodes and encodes it; the main thread draws the encoded
//! cells into the slot the UI lays out.

mod accent;
mod color;

pub use color::dark;

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Sender},
    },
};

use image::DynamicImage;
use playback::player::Providers;
use provider::{ArtworkSource, TrackRef};
use ratatui::{
    buffer::Buffer,
    layout::{Rect, Size},
    widgets::Widget,
};
use ratatui_image::{Image, Resize, picker::ProtocolType, picker::cap_parser::Parser};
use tokio::runtime::Handle;
use ui::{Accent, CoverArt, CoverPlace};

use crate::{
    consts::COVER_DIR_NAME,
    event::AppEvent,
    terminal::probe::{Capabilities, ColorDepth},
    worker::Worker,
};

/// Encodings kept per artwork, one per slot size: Play's slot and the card's, so switching
/// pages shows the cover at once instead of waiting for an encode.
const KEPT_SLOTS: usize = 2;

#[derive(Clone, Default)]
struct Request {
    seq: u64,
    track_seq: u64,
    track: Option<TrackRef>,
    size: Option<Size>,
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
    jobs: Option<Sender<Request>>,
    /// Dropping the sender also wakes a worker awaiting a remote response.
    _stop: Option<tokio::sync::oneshot::Sender<()>>,
    wanted: Request,
    /// The artwork generation `images` and `accent` belong to.
    source: u64,
    /// Encodings of the current artwork, most recent first.
    images: Vec<Shown>,
    accent: Option<Accent>,
    /// Kitty deletions of dropped images, sent with the next cell drawn.
    deletions: String,
}

// The same cached image serves every slot, including after a page switch.
fn cover_bounds(caps: &Capabilities) -> (u32, u32) {
    let cell = caps.picker.font_size();
    let rows = u32::from(ui::MAX_COVER_ROWS);
    (rows * 2 * u32::from(cell.width), rows * u32::from(cell.height))
}

async fn artwork(
    caps: &Capabilities,
    providers: &Providers,
    disk: Option<&playback::cache::Cache>,
    track: Option<&TrackRef>,
) -> Option<Vec<u8>> {
    let track = track?;
    if let Some(cache) = disk.filter(|_| track.provider != store::LOCAL_PROVIDER) {
        let cache = cache.clone();
        let id = track.clone();
        if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || cache.artwork(&id)).await {
            return Some(bytes);
        }
    }
    let p = providers.get(track.provider.as_str())?;
    let (width, height) = cover_bounds(caps);
    match provider::for_account(p.as_ref(), p.artwork()?.get(&track.id, width.max(height))).await {
        Ok(Some(ArtworkSource::Bytes(bytes))) => Some(bytes),
        Ok(Some(ArtworkSource::Url(url))) => disk?.fetch_artwork(track, &url).await,
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(?track, %err, "cannot read artwork");
            None
        }
    }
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
        let (jobs, rx) = mpsc::channel::<Request>();
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let export = export.map(Path::to_owned);
        let worker = Worker::spawn("cover", move || {
            let mut export = export.as_deref().map(Export::new);
            let mut location = None;
            let mut cache = Cache::default();
            let mut track_seq = 0;
            while let Ok(first) = rx.recv() {
                let request = rx.try_iter().last().unwrap_or(first);
                if track_seq != request.track_seq {
                    track_seq = request.track_seq;
                    if let Some(export) = &mut export {
                        export.clear();
                    }
                    let load = artwork(&caps, &providers, disk.as_ref(), request.track.as_ref());
                    let result = runtime.block_on(async {
                        tokio::select! {
                            biased;
                            _ = &mut stopped => Err(()),
                            bytes = load => Ok(bytes),
                        }
                    });
                    let Ok(bytes) = result else { break };
                    location = bytes.as_deref().and_then(|bytes| export.as_mut()?.write(bytes));
                    cache.replace(bytes, &caps);
                }
                let image = request.size.and_then(|size| cache.encode(size, &caps));
                let reply = Reply {
                    location: location.clone(),
                    seq: request.seq,
                    source: cache.generation,
                    image,
                    accent: cache.accent,
                };
                if tx.send(AppEvent::Cover(reply)).is_err() {
                    break;
                }
            }
        })?;
        Ok((Self { jobs: Some(jobs), _stop: Some(stop), ..Self::default() }, worker))
    }

    pub fn refresh(&mut self, current: Option<&TrackRef>) {
        if self.wanted.track.as_ref() != current {
            self.location = None;
            self.wanted.track_seq += 1;
            self.wanted.track = current.cloned();
            self.drop_images(0);
            self.accent = None;
            self.request();
        }
    }

    fn request(&mut self) {
        self.wanted.seq += 1;
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(self.wanted.clone());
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
            if self.wanted.track.is_some() {
                self.request();
            }
        }
        let Some(at) = place.at else { return };
        let Some(shown) = self.images.iter_mut().find(|shown| shown.image.slot == at.as_size())
        else {
            return;
        };
        let image = &shown.image;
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
    file: Option<tempfile::NamedTempFile>,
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

    fn clear(&mut self) {
        self.file = None;
    }

    /// The suffix names the format: readers such as SMTC go by it rather than the content.
    /// An image of no known format is not exported, as nothing could show it.
    fn write(&mut self, bytes: &[u8]) -> Option<Location> {
        let format = image::guess_format(bytes).ok()?;
        let suffix = format!(".{}", format.extensions_str().first()?);
        let written = std::fs::create_dir_all(&self.dir).and_then(|()| {
            let mut file = tempfile::Builder::new().suffix(&suffix).tempfile_in(&self.dir)?;
            file.write_all(bytes)?;
            Ok(file)
        });
        match written {
            Ok(file) => {
                let location = Location::File(file.path().to_owned());
                self.file = Some(file);
                Some(location)
            }
            Err(err) => {
                tracing::warn!(%err, "cannot export cover");
                None
            }
        }
    }
}

#[derive(Default)]
struct Cache {
    /// Changes with the bytes; tells the main thread a new artwork from a new encoding.
    generation: u64,
    bytes: Option<Vec<u8>>,
    source: Option<DynamicImage>,
    /// Most recent first, at most `KEPT_SLOTS`.
    encoded: Vec<Arc<Encoded>>,
    accent: Option<Accent>,
}

impl Cache {
    fn replace(&mut self, bytes: Option<Vec<u8>>, caps: &Capabilities) {
        if bytes == self.bytes {
            return;
        }
        self.generation += 1;
        self.bytes = bytes;
        self.encoded.clear();
        self.accent = None;
        self.source = self.bytes.as_ref().and_then(|bytes| {
            let image = image::load_from_memory(bytes)
                .inspect_err(|err| tracing::warn!(%err, "cannot decode artwork"))
                .ok()?;
            self.accent = accent::extract(&image, caps.canvas.rgb(), caps.canvas.depth());
            let (width, height) = cover_bounds(caps);
            Some(if image.width() > width || image.height() > height {
                image.thumbnail(width, height)
            } else {
                image
            })
        });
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
                source.clone(),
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
        let image = Arc::new(Encoded { slot, cells, kitty, over_grid });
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
        cover.refresh(Some(&TrackRef { provider: "remote".into(), id: "1".into() }));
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
    fn only_the_current_reply_can_replace_or_clear_the_cover() {
        let mut cover = Cover::default();
        let track = |id: &str| TrackRef { provider: "test".into(), id: id.into() };
        let mut cache = Cache::default();
        let caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor);
        cache.replace(Some(RED.to_vec()), &caps);
        cover.refresh(Some(&track("a")));
        assert!(cover.receive(reply(1, &mut cache, SLOT, &caps)));
        cover.refresh(Some(&track("b")));
        assert!(!cover.art().shown);
        assert!(cover.art().accent.is_none());
        cover.refresh(Some(&track("a")));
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
        cover.refresh(None);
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
        let mut cache = Cache { source: Some(source.into()), ..Default::default() };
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
        cover.refresh(Some(&TrackRef { provider: "test".into(), id: "a".into() }));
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
