//! One terminal showing the app: its pages, its artwork and how it draws.

use std::time::{Duration, Instant};

use anyhow::Result;
use ui::{Ui, View};

use crate::{
    cover::Cover,
    event::{FrontEvent, FrontId},
    reader::Queries,
};

/// Draws a frame, or returns false when the terminal cannot take one yet;
/// `FrontEvent::Output` follows once it can. The flag asks to clear the terminal first.
pub type Draw<'a> = Box<dyn FnMut(&mut Ui, &View, &mut Cover, bool) -> Result<bool> + 'a>;

pub struct Front<'a> {
    pub id: FrontId,
    pub ui: Ui,
    pub cover: Cover,
    pub queries: Queries,
    draw: Draw<'a>,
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
    pub fn new(id: FrontId, ui: Ui, cover: Cover, queries: Queries, draw: Draw<'a>) -> Self {
        Self {
            id,
            ui,
            cover,
            queries,
            draw,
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
        if !(self.draw)(&mut self.ui, view, &mut self.cover, self.repaint)? {
            return Ok(false);
        }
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

    /// Takes a reply or a change of this terminal; input goes through `Ui::update`.
    pub fn receive(
        &mut self,
        event: FrontEvent,
        config: &config::Config,
        now: Instant,
    ) -> Result<()> {
        match event {
            FrontEvent::Input(_) => {}
            // What it waits for is still to be drawn.
            FrontEvent::Output(result) => return Ok(result?),
            FrontEvent::Resize => {
                if let Some(cell) = self.cover.resized() {
                    self.ui.set_cell(ui::CellSize::new(cell.width, cell.height));
                }
                self.repaint = true;
            }
            FrontEvent::Cover(reply) => {
                self.dirty |= self.cover.receive(reply);
                return Ok(());
            }
            FrontEvent::NextCover(ready) => {
                self.cover.receive_next(ready);
                return Ok(());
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
                    return Ok(());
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
        Ok(())
    }
}
