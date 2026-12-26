//! One terminal showing the app: its pages, its artwork and how it draws.

use std::{
    sync::{Arc, mpsc::Sender},
    time::{Duration, Instant},
};

use anyhow::Result;
use config::{Config, Setting, Value};
use library::{SyncReport, SyncStats, catalog::Catalog, search::SearchIndex};
use lyrics::lookup::Sources;
use playback::session::Session;
use provider::Profiles;
use ratatui::layout::Size;
use tokio::runtime::Handle;
use ui::{Ui, View, notice::Tone};

use crate::{
    cover::Cover,
    event::{AppEvent, FrontEvent, FrontId, Opened},
    link::{ToCore, ToTerminal},
    reader::{Lookup, Queries},
    terminal::{Capabilities, Screen},
    worker::Worker,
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
    /// Where to tell the terminal that the app lets go of it.
    pub terminal: Option<Sender<ToTerminal>>,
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
            terminal: None,
            size,
            writing: false,
            dirty: true,
            // The terminal still shows what the player drew before a restart.
            repaint: true,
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
    pub fn receive(&mut self, event: FrontEvent, config: &Config, now: Instant) {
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

fn of_terminal(setting: Setting) -> bool {
    matches!(setting, Setting::Graphics | Setting::Background | Setting::Colors)
}

/// What the front of a terminal is made of, whenever that one opens.
pub struct Openings {
    started: Vec<(Setting, Value)>,
    log_override: Option<&'static str>,
    providers: Profiles,
    /// Names of the providers left out of this run.
    unavailable: Vec<&'static str>,
    lyrics: Option<Sources>,
    runtime: Handle,
    library: Option<(Arc<SearchIndex>, Arc<Catalog>)>,
    /// The roots of the last sync, and what the last finished scan found.
    synced: Option<(usize, Option<SyncStats>)>,
}

impl Openings {
    pub fn new(
        config: &Config,
        log_override: Option<&'static str>,
        providers: Profiles,
        unavailable: Vec<&'static str>,
        lyrics: Option<Sources>,
        runtime: Handle,
    ) -> Self {
        Self {
            started: ui::startup(config),
            log_override,
            providers,
            unavailable,
            lyrics,
            runtime,
            library: None,
            synced: None,
        }
    }

    /// Whether settings changed that this run keeps the first value of. Those of a terminal
    /// apply to the next one that opens.
    #[cfg(unix)]
    pub fn outdated(&self, config: &Config) -> bool {
        self.started
            .iter()
            .any(|(setting, value)| !of_terminal(*setting) && setting.read(config) != *value)
    }

    pub fn library_changed(&mut self, index: Arc<SearchIndex>, catalog: Arc<Catalog>) {
        self.library = Some((index, catalog));
    }

    pub fn synced(&mut self, report: SyncReport) {
        let last = self.synced.take().and_then(|(_, stats)| stats);
        self.synced = Some((report.roots, report.outcome.ok().flatten().or(last)));
    }

    pub fn open(
        &self,
        Opened { id, info, terminal }: Opened,
        config: &Config,
        session: &Session,
        lookup: &Lookup,
        tx: &Sender<AppEvent>,
        now: Instant,
    ) -> Result<(Front<'static>, Worker)> {
        let capabilities = Capabilities::resolve(&config.terminal, &info);
        let mut screen = Screen::new(info.size, terminal.clone())?;
        // The terminal's own settings apply to each one that opens.
        let started = self.started.iter().map(|(setting, value)| {
            (*setting, if of_terminal(*setting) { setting.read(config) } else { value.clone() })
        });
        let mut ui = Ui::new(started.collect(), self.log_override, self.providers.clone());
        if session.protects_unread_queue() {
            ui.notify(ui::strings::QUEUE_UNREAD.into(), Tone::Attention, now);
        }
        for name in &self.unavailable {
            ui.notify(ui::strings::provider_unavailable(name), Tone::Attention, now);
        }
        if let Some(sources) = &self.lyrics {
            ui.enable_lyrics(sources.clone());
        }
        if let Some((index, catalog)) = &self.library {
            ui.set_index(index.clone());
            ui.set_catalog(catalog.clone());
        }
        if let Some((roots, stats)) = &self.synced {
            ui.synced_before(*roots, stats.as_ref());
        }
        let canvas = capabilities.canvas;
        ui.set_terminal(canvas, crate::cover::dark(canvas.rgb()));
        ui.set_cell(ui::CellSize::new(info.cell.width, info.cell.height));
        let (cover, worker) = Cover::spawn(id, capabilities, self.runtime.clone(), tx.clone())?;
        let draw =
            Box::new(move |ui: &mut Ui, view: &View, cover: &mut Cover, repaint: Option<_>| {
                screen.draw(repaint, |frame| {
                    // Only once the frame that clears the screen is drawn: images marked unsent
                    // before it could be dropped without being freed.
                    if repaint.is_some() {
                        cover.repaint();
                    }
                    ui.draw(frame, view, |buf, place, windows| cover.draw(buf, place, windows))
                })
            });
        let front = Front::new((id, info.size), ui, cover, lookup.queries(id), draw);
        Ok((Front { terminal: Some(terminal), ..front }, worker))
    }
}
