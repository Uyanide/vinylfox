//! One terminal showing the app: its pages, its artwork and how it draws.

use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::layout::Size;
use ui::{Ui, View};

use crate::{
    cover::Cover,
    event::{FrontEvent, FrontId},
    link::ToCore,
    reader::Queries,
};

/// Draws a frame and sends it; `ToCore::Drawn` follows once the terminal took it. A size asks to
/// clear the terminal first, which has that size now.
pub type Draw<'a> = Box<dyn FnMut(&mut Ui, &View, &mut Cover, Option<Size>) -> Result<()> + 'a>;

pub struct Front<'a> {
    pub id: FrontId,
    pub ui: Ui,
    pub cover: Cover,
    pub queries: Queries,
    draw: Draw<'a>,
    size: Size,
    /// The terminal has yet to take the last frame.
    writing: bool,
    pub dirty: bool,
    pub repaint: bool,
    animating: bool,
    next_frame: Instant,
    /// The second and the buffering mark the last frame showed.
    shown: Clock,
    device_seq: u64,
    listing: bool,
}

/// What of the playback position shows without an animation.
pub type Clock = (Option<u64>, bool);

impl<'a> Front<'a> {
    pub fn new(
        (id, size): (FrontId, Size),
        ui: Ui,
        cover: Cover,
        queries: Queries,
        draw: Draw<'a>,
    ) -> Self {
        Self {
            id,
            ui,
            cover,
            queries,
            draw,
            size,
            writing: false,
            dirty: true,
            repaint: false,
            animating: false,
            next_frame: Instant::now(),
            shown: (None, false),
            device_seq: 0,
            listing: false,
        }
    }

    /// Whether a frame is to be drawn now.
    pub fn due(&mut self, view: &View, clock: Clock, now: Instant) -> bool {
        self.animating = self.ui.animating(view);
        self.dirty |= clock != self.shown || self.animating && now >= self.next_frame;
        self.dirty
    }

    /// Draws the frame due; false when it stays due as the terminal is still busy.
    pub fn draw(&mut self, view: &View, clock: Clock, now: Instant, rate: u16) -> Result<bool> {
        // Not drawn and then dropped: its cells would stay in the baseline the next frame is
        // compared against, and never reach the terminal.
        if self.writing {
            return Ok(false);
        }
        (self.draw)(&mut self.ui, view, &mut self.cover, self.repaint.then_some(self.size))?;
        self.writing = true;
        self.dirty = false;
        self.repaint = false;
        self.shown = clock;
        self.next_frame = now + Duration::from_secs(1) / u32::from(rate);
        Ok(true)
    }

    /// When the next frame of an animation is due. One that is due but held up waits for the
    /// terminal, not for its time.
    pub fn next_frame(&self) -> Option<Instant> {
        (self.animating && !self.dirty).then_some(self.next_frame)
    }

    pub fn list_devices(&mut self) {
        self.device_seq += 1;
        if !self.listing {
            self.listing = true;
            self.queries.devices(self.device_seq);
        }
    }

    /// Takes a reply or a change of this terminal; the main loop handles input and the end.
    pub fn receive(&mut self, event: FrontEvent, config: &config::Config, now: Instant) {
        match event {
            FrontEvent::Terminal(ToCore::Input(_) | ToCore::Closed) => {}
            FrontEvent::Terminal(ToCore::Drawn) => {
                self.writing = false;
                return;
            }
            FrontEvent::Terminal(ToCore::Resize { size, cell }) => {
                self.size = size;
                if let Some(cell) = cell {
                    self.cover.resized(cell);
                    self.ui.set_cell(ui::CellSize::new(cell.width, cell.height));
                }
                self.repaint = true;
            }
            FrontEvent::Cover(reply) => {
                self.dirty |= self.cover.receive(reply);
                return;
            }
            FrontEvent::NextCover(ready) => {
                self.cover.receive_next(ready);
                return;
            }
            FrontEvent::Devices(seq, devices) => {
                if seq == self.device_seq {
                    self.listing = false;
                    self.ui.devices(config, devices);
                } else {
                    self.listing = self.ui.waiting_for_devices();
                    if self.listing {
                        self.queries.devices(self.device_seq);
                    }
                    return;
                }
            }
            FrontEvent::Searched(reply) => self.ui.searched(reply, now),
            FrontEvent::Filtered { seq, filtered } => self.ui.filtered(seq, filtered),
            FrontEvent::Playlists { seq, summaries } => {
                self.ui.playlists_listed(seq, summaries, now);
            }
            FrontEvent::Entries { seq, id, read } => self.ui.entries_read(seq, id, read, now),
            FrontEvent::Candidates { request, found } => self.ui.candidates(request, found),
        }
        self.dirty = true;
    }
}
