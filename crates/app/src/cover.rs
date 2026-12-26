//! Artwork as one terminal shows it. A worker decodes and encodes it; the main thread draws the
//! encoded cells into the slot the UI lays out.
//!
//! The next track's artwork is made ready the same way ahead of time, so a track
//! change shows it in the same frame.

mod accent;
mod color;
mod worker;

pub use color::dark;

use std::sync::{Arc, mpsc::Sender};

use image::DynamicImage;
use ratatui::{
    buffer::Buffer,
    layout::{Rect, Size},
    widgets::Widget,
};
use ratatui_image::{FontSize, Image, Resize, picker::ProtocolType, picker::cap_parser::Parser};
use tokio::{runtime::Handle, sync::watch};
use ui::{Accent, CoverArt, CoverPlace};

use crate::{
    artwork::{Art, Arts, Loaded},
    event::{AppEvent, FrontEvent, FrontId},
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
    current: Option<Art>,
    next: Option<Art>,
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
    /// Holds the latest request only.
    jobs: Option<watch::Sender<Request>>,
    wanted: Request,
    next: Option<Ready>,
    /// The artwork generation `images` and `accent` belong to.
    source: u64,
    /// Encodings of the current artwork, most recent first.
    images: Vec<Shown>,
    accent: Option<Accent>,
    /// The cell at startup.
    probed: Option<FontSize>,
    tracker: Option<CellTracker>,
    /// Kitty deletions of dropped images, sent with the next cell drawn.
    deletions: String,
}

/// The widest slot's side in pixels; slots are square. The same cached image serves every
/// slot, including after a page switch.
fn cover_side(cell: FontSize) -> u32 {
    u32::from(ui::MAX_COVER_WIDTH) * u32::from(cell.width)
}

impl Cover {
    pub fn spawn(
        front: FrontId,
        caps: Capabilities,
        runtime: Handle,
        tx: Sender<AppEvent>,
    ) -> std::io::Result<(Self, Worker)> {
        let cell = caps.picker.font_size();
        let (jobs, worker) = worker::start(front, caps, runtime, tx)?;
        let tracker = CellTracker::new(cell);
        Ok((Self { jobs: Some(jobs), probed: Some(cell), tracker, ..Self::default() }, worker))
    }

    /// The side in pixels of the largest artwork this terminal shows.
    pub fn side(&self) -> Option<u32> {
        self.wanted.cell.or(self.probed).map(cover_side)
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
    fn refresh(&mut self, current: Option<&provider::TrackRef>, next: Option<&provider::TrackRef>) {
        let Request { targets, current: art, next: ahead, .. } = &self.wanted;
        let mut arts = Arts { targets: targets.clone(), current: art.clone(), next: ahead.clone() };
        arts.targets.follow(current, next);
        self.follow(&arts);
    }

    pub fn follow(&mut self, arts: &Arts) {
        fn id(art: &Option<Art>) -> Option<(&Target, u64)> {
            art.as_ref().map(|art| (&art.target, art.loaded.generation))
        }
        let (wanted, targets) = (&self.wanted.targets, &arts.targets);
        if wanted.current == targets.current
            && wanted.next == targets.next
            && id(&self.wanted.current) == id(&arts.current)
            && id(&self.wanted.next) == id(&arts.next)
        {
            return;
        }
        // A new generation of the same track refreshes the published artwork in place.
        if wanted.track() != targets.track() {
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
        self.wanted.current.clone_from(&arts.current);
        self.wanted.next.clone_from(&arts.next);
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

fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    image::load_from_memory(bytes)
        .inspect_err(|err| tracing::warn!(%err, "cannot decode artwork"))
        .ok()
}

/// The image no larger than the widest slot shows it.
fn bounded(image: DynamicImage, caps: &Capabilities) -> Arc<DynamicImage> {
    let side = cover_side(caps.picker.font_size());
    Arc::new(if image.width() > side || image.height() > side {
        image.thumbnail(side, side)
    } else {
        image
    })
}

/// One artwork and what was made of it; clones share the pixels.
#[derive(Clone, Default)]
struct Cache {
    /// The one of `Loaded`; tells the main thread a new artwork from a new encoding.
    generation: u64,
    bytes: Option<Arc<[u8]>>,
    source: Option<Arc<DynamicImage>>,
    /// Most recent first, at most `KEPT_SLOTS`.
    encoded: Vec<Arc<Encoded>>,
    accent: Option<Accent>,
}

impl Cache {
    fn load(art: &Loaded, caps: &Capabilities) -> Self {
        let mut accent = None;
        let source = art.bytes.as_deref().and_then(|bytes| {
            let image = decode(bytes)?;
            accent = accent::extract(&image, caps.canvas.rgb(), caps.canvas.depth());
            Some(bounded(image, caps))
        });
        let Loaded { generation, bytes } = art.clone();
        Self { generation, bytes, source, encoded: Vec::new(), accent }
    }

    /// Starts over from the bytes for another cell size; it stays the same artwork.
    fn refit(&mut self, caps: &Capabilities) {
        self.encoded.clear();
        self.source = self.bytes.as_deref().and_then(decode).map(|image| bounded(image, caps));
    }

    #[cfg(test)]
    fn replace(&mut self, bytes: Option<Vec<u8>>, caps: &Capabilities) {
        *self = Self::load(&Loaded::new(bytes), caps);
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
    use provider::TrackRef;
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
        Reply { seq, source: cache.generation, image, accent: cache.accent }
    }

    #[test]
    fn a_track_change_shows_the_prepared_cover_and_a_refresh_keeps_it() -> anyhow::Result<()> {
        use crate::consts::TEST_WAIT;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (tx, rx) = std::sync::mpsc::channel();
        let caps = capabilities(ProtocolType::Halfblocks, ColorDepth::Truecolor);
        let (mut cover, worker) =
            Cover::spawn(FrontId::next(), caps, runtime.handle().clone(), tx)?;
        let track = |id: &str| TrackRef { provider: "test".into(), id: id.into() };
        let art = |target: &Option<Target>, loaded: &Loaded| {
            Some(Art { target: target.clone().unwrap(), loaded: loaded.clone() })
        };
        // Handles replies until the worker answered the latest request in full.
        let settle = |cover: &mut Cover| -> anyhow::Result<()> {
            loop {
                match rx.recv_timeout(TEST_WAIT)? {
                    AppEvent::Front(_, FrontEvent::Cover(reply)) => _ = cover.receive(reply),
                    AppEvent::Front(_, FrontEvent::NextCover(ready)) => cover.receive_next(ready),
                    _ => unreachable!(),
                }
                let wanted = &cover.wanted;
                let sized = cover.images.iter().any(|s| Some(s.image.slot) == wanted.size);
                let ahead = cover.next.as_ref().is_some_and(|next| next.images.len() == 2);
                if sized && (ahead || wanted.next.is_none()) {
                    return Ok(());
                }
            }
        };
        let (red, blue) = (Loaded::new(Some(RED.to_vec())), Loaded::new(Some(BLUE.to_vec())));
        let mut arts = Arts::default();
        arts.targets.follow(Some(&track("a")), Some(&track("b")));
        arts.current = art(&arts.targets.current, &red);
        let mut buf = Buffer::empty(SLOT);
        cover.follow(&arts);
        for slot in [SLOT, CARD] {
            cover.draw(&mut buf, place(slot), &[]);
            settle(&mut cover)?;
        }
        let accent = cover.art().accent;
        arts.next = art(&arts.targets.next, &blue);
        cover.follow(&arts);
        settle(&mut cover)?;

        arts.targets.follow(Some(&track("b")), None);
        arts.current = arts.next.take();
        cover.follow(&arts);
        assert_eq!(cover.images.len(), 2, "both slots at once");
        assert!(cover.art().accent.is_some() && cover.art().accent != accent);

        // Read again: the old artwork stands in until the new one is there.
        arts.targets.invalidate(false);
        arts.targets.follow(Some(&track("b")), None);
        cover.follow(&arts);
        assert!(cover.art().shown);
        arts.current = art(&arts.targets.current, &Loaded::new(None));
        cover.follow(&arts);
        while cover.art().shown {
            let AppEvent::Front(_, FrontEvent::Cover(reply)) = rx.recv_timeout(TEST_WAIT)? else {
                continue;
            };
            cover.receive(reply);
        }
        assert!(cover.art().accent.is_none());
        drop(cover);
        worker.join_for_test();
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
        assert!(!cover.receive(Reply { seq: 2, source: 9, image: None, accent: None }));
        assert!(!cover.art().shown);
        cache.replace(Some(RED.to_vec()), &caps);
        assert!(cover.receive(reply(3, &mut cache, SLOT, &caps)));
        assert!(cover.art().shown);
        assert!(cover.art().accent.is_some());
        cover.refresh(None, None);
        assert!(cover.art().accent.is_none());
        cache.replace(None, &caps);
        assert!(!cover.receive(reply(4, &mut cache, SLOT, &caps)));
        assert!(!cover.receive(Reply { seq: 3, source: 1, image: None, accent: None }));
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
