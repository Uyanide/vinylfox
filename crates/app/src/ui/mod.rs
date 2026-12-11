//! Terminal UI: pages, the card beside them, notices.

mod bars;
mod chrome;
mod help;
mod input;
mod key;
pub mod keys;
pub mod layout;
mod list;
mod mouse;
mod notice;
mod nowplaying;
mod page;
mod play;
mod queue;
pub mod strings;
mod table;
mod text;
mod theme;

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};

use crate::action::{Command, Playback};
use crate::config::UiConfig;
use crate::nowplaying::Details;
use crate::player::Phase;
use crate::rows::Rows;
use crate::session::Session;
use crate::spectrum::Spectrum;
use crate::state::Total;
use crate::ui::help::Help;
use crate::ui::key::Key;
use crate::ui::keys::{Action, Keymap, Scope};
use crate::ui::layout::TRACK_TABLE;
use crate::ui::layout::{CARD_WIDTH, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::ui::mouse::{Target, Targets};
use crate::ui::notice::Notices;
use crate::ui::nowplaying::{Block, LiveBitrate, Now, State};
use crate::ui::page::Page;
use crate::ui::queue::QueuePage;
use crate::ui::theme::{CONTENT_INSET, Theme};
use provider::TrackRef;

/// Rows when the caller keeps none.
static NO_ROWS: std::sync::LazyLock<Rows> = std::sync::LazyLock::new(Rows::default);

/// What an input did: a key, a click, a paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Redraw,
    Quit,
    Run(Command),
}

/// What the pages show, owned elsewhere.
#[derive(Default)]
pub struct View<'a> {
    /// Library size, once the first index arrived.
    pub tracks: Option<usize>,
    /// `None` when playback could not start.
    pub session: Option<&'a Session>,
    /// What the store holds about the current track, once looked up.
    pub details: Option<&'a Details>,
    /// Rows of listed tracks looked up so far.
    pub rows: Option<&'a Rows>,
    /// The queue's source's total length, once summed for its current entries.
    pub total: Option<Total>,
}

pub struct Ui {
    page: Page,
    theme: Theme,
    keymap: Keymap,
    notices: Notices,
    /// The open overlay; while it is, only its keys and `Esc` act.
    help: Option<Help>,
    config_file: PathBuf,
    /// `None` while the spectrum is off in the config.
    spectrum: Option<Bars>,
    /// What the last frame drew that a click acts on.
    targets: Targets,
    live_bitrate: LiveBitrate,
    queue: QueuePage,
    /// Tracks the last frame listed without a known row.
    wanted: Vec<TrackRef>,
}

/// The spectrum's analysis and the buffer the engine fills for it.
struct Bars {
    /// Made for the engine's rate on first use.
    analysis: Option<Spectrum>,
    heard: Vec<f32>,
    /// Whether the last frame drew the bars; only drawn bars need animating.
    shown: bool,
}

impl Ui {
    pub fn new(config: &UiConfig, keymap: Keymap, config_file: &Path) -> Self {
        Self {
            page: Page::Play,
            theme: Theme::new(config.accent),
            keymap,
            notices: Notices::default(),
            help: None,
            config_file: config_file.to_owned(),
            spectrum: config.spectrum.then(|| Bars {
                analysis: None,
                heard: Vec::new(),
                shown: false,
            }),
            targets: Targets::default(),
            live_bitrate: LiveBitrate::default(),
            queue: QueuePage::default(),
            wanted: Vec::new(),
        }
    }

    /// Any key press clears the hover: the keyboard is in use, and a hover left from the
    /// mouse would mark a stale target.
    pub fn key(&mut self, event: KeyEvent, view: &View, now: Instant) -> Outcome {
        let key = match (event.kind, Key::from_event(event)) {
            (KeyEventKind::Press, Some(key)) => key,
            _ => return Outcome::Ignored,
        };
        let unhovered = self.targets.point(None);
        match self.dispatch(key, view, now) {
            Outcome::Ignored if unhovered => Outcome::Redraw,
            outcome => outcome,
        }
    }

    fn dispatch(&mut self, key: Key, view: &View, now: Instant) -> Outcome {
        if let Some(help) = &mut self.help {
            return match help.key(key, self.page, &self.keymap) {
                help::Outcome::Close => {
                    self.help = None;
                    Outcome::Redraw
                }
                help::Outcome::Redraw => Outcome::Redraw,
                help::Outcome::Ignored => Outcome::Ignored,
            };
        }
        let page_scope = Scope::of_page(self.page);
        let action = self
            .keymap
            .action(Scope::Global, key)
            .or_else(|| page_scope.and_then(|scope| self.keymap.action(scope, key)))
            .or_else(|| self.keymap.action(Scope::List, key));
        let Some(action) = action else { return Outcome::Ignored };
        let scope = action.scope();
        if self.page == Page::Queue && matches!(scope, Scope::List | Scope::Queue) {
            self.queue.key(action, view.session)
        } else {
            self.act(action, now)
        }
    }

    /// Hovering marks what a click would act on; a left click acts on it. Ignored while an
    /// overlay is open, as keys other than its own are.
    pub fn mouse(&mut self, event: MouseEvent, view: &View, now: Instant) -> Outcome {
        if self.help.is_some() {
            return Outcome::Ignored;
        }
        let at = Position::new(event.column, event.row);
        // Every report says where the pointer is, a drag's and a release's included.
        let moved = self.targets.point(Some(at));
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((area, target)) = self.targets.at(at) else { return Outcome::Ignored };
                let share = mouse::share(area, at.x);
                match target {
                    Target::Action(action) => self.act(action, now),
                    Target::Seek => {
                        let Some(duration) = Now::of(view.session, view.details).duration() else {
                            return Outcome::Ignored;
                        };
                        let to = mouse::seek_to(duration, share);
                        Outcome::Run(Command::Playback(Playback::SeekTo(to)))
                    }
                    Target::Volume => {
                        let percent = mouse::volume_percent(share);
                        Outcome::Run(Command::Playback(Playback::SetVolume { percent }))
                    }
                }
            }
            _ if moved => Outcome::Redraw,
            _ => Outcome::Ignored,
        }
    }

    fn act(&mut self, action: Action, now: Instant) -> Outcome {
        let playback = |playback| Outcome::Run(Command::Playback(playback));
        match action {
            Action::PagePlay => self.show(Page::Play),
            Action::PageQueue => self.show(Page::Queue),
            Action::PageSearch => self.show(Page::Search),
            Action::PagePlaylists => self.show(Page::Playlists),
            Action::PageLocal => self.show(Page::Local),
            Action::Quit => Outcome::Quit,
            Action::Help => {
                self.help = Some(Help::new(&self.config_file));
                // The mouse is ignored while it is open; what was hovered no longer is.
                self.targets.point(None);
                Outcome::Redraw
            }
            Action::PlayPause => playback(Playback::PlayPause),
            Action::Next => playback(Playback::Next),
            Action::Previous => playback(Playback::Previous),
            Action::SeekBackward => playback(Playback::SeekBackward),
            Action::SeekForward => playback(Playback::SeekForward),
            Action::VolumeDown => playback(Playback::VolumeDown),
            Action::VolumeUp => playback(Playback::VolumeUp),
            Action::Shuffle => playback(Playback::ToggleShuffle),
            Action::Repeat => playback(Playback::CycleRepeat),
            Action::Like => Outcome::Run(Command::ToggleFavorite),
            Action::Rescan => {
                self.notify(strings::RESCAN_STARTED.to_owned(), now);
                Outcome::Run(Command::Rescan)
            }
            // The Queue page takes its own keys before they get here.
            Action::AddNext | Action::RemoveNext | Action::SwitchPane | Action::Locate => {
                Outcome::Ignored
            }
            // Pages without a list ignore list keys; overlays handle their own.
            Action::Up
            | Action::Down
            | Action::First
            | Action::Last
            | Action::PageUp
            | Action::PageDown
            | Action::Select
            | Action::Confirm
            | Action::HelpSearch
            | Action::HelpClose => Outcome::Ignored,
        }
    }

    /// Pasted text goes to a focused input; elsewhere it is dropped, so it never fires
    /// actions.
    pub fn paste(&mut self, text: &str) -> Outcome {
        let pasted = self.help.as_mut().is_some_and(|help| help.paste(text));
        if pasted { Outcome::Redraw } else { Outcome::Ignored }
    }

    fn show(&mut self, page: Page) -> Outcome {
        if page == self.page {
            return Outcome::Ignored;
        }
        self.page = page;
        if page == Page::Queue {
            self.queue.locate();
        }
        Outcome::Redraw
    }

    /// Tracks the last frame listed without a known row, to look up.
    pub fn take_wanted(&mut self) -> Vec<TrackRef> {
        std::mem::take(&mut self.wanted)
    }

    pub fn notify(&mut self, text: String, now: Instant) {
        self.notices.push(text, now);
    }

    /// True when something changed on its own, e.g. a notice expired.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.notices.expire(now)
    }

    /// Whether the page moves on its own and needs frames at the animation rate: the
    /// spectrum, while it is drawn, while playing and until its bars are down.
    pub fn animating(&self, view: &View) -> bool {
        let Some(bars) = self.spectrum.as_ref().filter(|bars| bars.shown) else { return false };
        let playing = view.session.is_some_and(|session| {
            let player = session.player();
            player.phase() == Phase::Loaded && !player.engine().is_paused()
        });
        playing || !bars.analysis.as_ref().is_none_or(Spectrum::is_still)
    }

    pub fn draw(&mut self, frame: &mut Frame, view: &View, now: Instant) {
        self.targets.clear();
        if let Some(bars) = &mut self.spectrum {
            bars.shown = false;
        }
        let area = frame.area();
        if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
            chrome::too_small(frame, area, self.theme);
            return;
        }
        let mut playing = Now::of(view.session, view.details);
        self.live_bitrate.apply(&mut playing);
        let page_area = if self.page == Page::Play {
            let page_area = chrome::play(frame, area, &self.keymap, self.theme, &mut self.targets);
            let block = Block { now: &playing, keys: Some(&self.keymap), theme: self.theme };
            let spectrum = self.spectrum.is_some() && view.session.is_some();
            let areas = play::layout(page_area, spectrum, |w| block.rows(w));
            block.draw(frame, areas.block, &mut self.targets);
            // The help covers the whole column, bars included.
            let bars_area = areas.spectrum.filter(|_| self.help.is_none());
            if let (Some(bars), Some(rect)) = (&mut self.spectrum, bars_area) {
                let heard = (playing.state() == State::Playing)
                    .then(|| view.session.map(|session| session.player().engine()))
                    .flatten();
                bars.draw(frame, rect, heard, now, self.theme);
            }
            page_area
        } else {
            let plan = layout::plan(area.width, &TRACK_TABLE, chrome::tabs_width(&self.keymap));
            let page_area = if plan.card {
                let [card, rest] =
                    Layout::horizontal([Constraint::Length(CARD_WIDTH), Constraint::Fill(1)])
                        .areas(area);
                let inner = chrome::card(frame, card, self.theme);
                let block = Block { now: &playing, keys: None, theme: self.theme };
                let inner = inner.inner(Margin::new(CONTENT_INSET, 0));
                let areas = play::card(inner, |w| block.rows(w));
                block.draw(frame, areas.block, &mut self.targets);
                rest
            } else {
                area
            };
            let listed = self.page != Page::Queue || queue::listed(view.session);
            let counts = match self.page {
                Page::Local => view.tracks.map(strings::track_count),
                Page::Queue => view.session.filter(|_| listed).map(|session| {
                    let queue = session.player().queue();
                    strings::queue_counts(queue.entries().len(), view.total)
                }),
                _ => None,
            };
            let inner = chrome::page_box(
                frame,
                page_area,
                self.page,
                &self.keymap,
                self.theme,
                chrome::Footer { listed, counts },
                &mut self.targets,
            );
            let content = inner.inner(Margin::new(CONTENT_INSET, 0));
            if self.page == Page::Queue {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (session, keymap, theme) = (view.session, &self.keymap, self.theme);
                let columns = &plan.columns;
                let wanted = &mut self.wanted;
                self.queue.draw(frame, content, columns, session, rows, keymap, theme, wanted);
            }
            page_area
        };
        if let Some(help) = &self.help {
            help.draw(frame, page_area, self.page, &self.keymap, self.theme);
        }
        self.notices.draw(frame, page_area, self.theme, &mut self.targets);
    }
}

impl Bars {
    /// Updates the levels from what `engine` heard, or lets them fall when it is `None`,
    /// then draws them.
    fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        engine: Option<&engine::Engine>,
        now: Instant,
        theme: Theme,
    ) {
        if let Some(engine) = engine
            && self.analysis.as_ref().is_none_or(|analysis| analysis.rate() != engine.output_rate())
        {
            self.analysis = Some(Spectrum::new(engine.output_rate()));
        }
        self.shown = true;
        let Some(analysis) = &mut self.analysis else {
            bars::draw(frame, area, &vec![0.0; bars::count(area.width)], &[], theme);
            return;
        };
        let heard = engine.map(|engine| {
            self.heard.resize(analysis.window_len(), 0.0);
            engine.heard(&mut self.heard);
            self.heard.as_slice()
        });
        analysis.update(heard, bars::count(area.width), now);
        let peaks: Vec<f32> = analysis.peaks().collect();
        let levels: Vec<f32> = analysis.levels().collect();
        bars::draw(frame, area, &levels, &peaks, theme);
    }
}
