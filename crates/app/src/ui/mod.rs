//! Terminal UI: pages, the card beside them, notices.

mod bars;
mod chrome;
mod filter;
mod help;
mod input;
mod key;
pub mod keys;
pub mod layout;
mod list;
mod local;
mod mouse;
pub mod notice;
mod nowplaying;
mod overlay;
mod page;
mod play;
mod playlists;
mod queue;
mod search;
mod settings;
pub mod strings;
mod table;
mod text;
mod theme;
mod track;

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};

use crate::action::{Command, Feedback, Playback};
use crate::config::{Config, Setting, Value};
use crate::library::SyncReport;
use crate::library::catalog::{Catalog, Filtered};
use crate::nowplaying::Candidate;
use crate::nowplaying::Details;
use crate::player::{Phase, Providers};
use crate::playlists::{Playlist, PlaylistId, Refusal};
use crate::refs::Total;
use crate::rows::Rows;
use crate::session::Session;
use crate::spectrum::Spectrum;
use crate::ui::help::Help;
use crate::ui::key::Key;
use crate::ui::keys::{Action, Scope};
use crate::ui::layout::{CARD_WIDTH, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::ui::layout::{Column, SINGLE_SOURCE_TABLE, TRACK_TABLE};
use crate::ui::local::LocalPage;
use crate::ui::mouse::{Clicks, Pane, Target, Targets};
use crate::ui::notice::{Notices, Tone};
use crate::ui::nowplaying::{Block, LiveBitrate, Now, State};
use crate::ui::overlay::Overlay;
use crate::ui::page::Page;
use crate::ui::playlists::PlaylistsPage;
use crate::ui::queue::QueuePage;
use crate::ui::theme::{CONTENT_INSET, Theme};
use provider::TrackRef;

/// Rows when the caller keeps none.
static NO_ROWS: std::sync::LazyLock<Rows> = std::sync::LazyLock::new(Rows::default);

pub use crate::ui::local::Request as FilterRequest;
pub use crate::ui::playlists::Request as PlaylistsRequest;

/// What an input did: a key, a click, a paste.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Ignored,
    Redraw,
    Quit,
    Run(Command),
    Save(Setting, Value),
    ListDevices,
}

/// What a key did on the page: as any page's, or an overlay to open.
enum Done {
    Page(Outcome),
    Local(crate::library::filter::Value),
    Playlist(crate::playlists::PlaylistId),
    Open(Box<Overlay>),
    /// Tells why the key did nothing.
    Refuse(&'static str),
}

/// What the pages show, owned elsewhere.
#[derive(Default)]
pub struct View<'a> {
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
    config: Config,
    startup: Vec<(Setting, Value)>,
    notices: Notices,
    /// The open overlay; while it is, only its keys, list keys and `Esc` act.
    overlay: Option<Overlay>,
    config_file: PathBuf,
    /// `None` while the spectrum is off in the config.
    spectrum: Option<Bars>,
    /// What the last frame drew that a click acts on.
    targets: Targets,
    clicks: Clicks,
    /// The track playing when the progress bar was pressed; the seek on release is for it.
    seeking: Option<TrackRef>,
    live_bitrate: LiveBitrate,
    queue: QueuePage,
    search: search::Search,
    playlists: PlaylistsPage,
    /// A command to run ahead of the next key's.
    queued: Option<Command>,
    local: LocalPage,
    /// Entries the last sync could not read; a sync that finds more says so.
    unreachable: usize,
    /// Tracks the last frame listed without a known row.
    wanted: Vec<TrackRef>,
    /// Cells the source column needs: its name or the widest provider name.
    source_width: u16,
}

/// The spectrum's analysis and the buffer the engine fills for it.
#[derive(Default)]
struct Bars {
    /// Made for the engine's rate on first use.
    analysis: Option<Spectrum>,
    heard: Vec<f32>,
    /// Whether the last frame drew the bars; only drawn bars need animating.
    shown: bool,
}

impl Ui {
    pub fn config_for_edit(&mut self) -> (&mut Config, &Path) {
        (&mut self.config, &self.config_file)
    }

    pub fn devices(&mut self, devices: Option<Vec<engine::OutputDevice>>) {
        if let Some(Overlay::Settings(settings)) = &mut self.overlay {
            settings.devices(&self.config, devices);
        }
    }

    /// `changed` tells whether the saved value differs from the one in effect before.
    pub fn setting_saved(&mut self, setting: Setting, changed: bool, now: Instant) {
        if let Some(Overlay::Settings(settings)) = &mut self.overlay {
            settings.saved();
        }
        match setting {
            Setting::Accent => self.theme = Theme::new(self.config.ui.accent),
            Setting::Spectrum => self.spectrum = self.config.ui.spectrum.then(Bars::default),
            Setting::Roots if changed => {
                self.notify(strings::RESCAN_STARTED.to_owned(), Tone::Plain, now);
            }
            Setting::Separators if changed => {
                self.notify(strings::REGROUP_STARTED.to_owned(), Tone::Plain, now);
            }
            _ => {}
        }
    }

    pub fn new(config: Config, config_file: &Path, providers: &Providers) -> Self {
        let names = providers.values().map(|p| p.name()).chain([strings::column(Column::Source)]);
        let source_width = names.map(text::width).max().unwrap_or(0);
        Self {
            page: Page::Play,
            theme: Theme::new(config.ui.accent),
            notices: Notices::default(),
            overlay: None,
            config_file: config_file.to_owned(),
            spectrum: config.ui.spectrum.then(Bars::default),
            startup: settings::startup(&config),
            config,
            targets: Targets::default(),
            clicks: Clicks::default(),
            seeking: None,
            live_bitrate: LiveBitrate::default(),
            queue: QueuePage::default(),
            search: search::Search::new(providers),
            playlists: PlaylistsPage::new(),
            queued: None,
            local: LocalPage::default(),
            unreachable: 0,
            wanted: Vec::new(),
            source_width: u16::try_from(source_width).unwrap_or(u16::MAX),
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
        self.clicks.forget();
        match self.press(key, view, now) {
            Outcome::Ignored if unhovered => Outcome::Redraw,
            outcome => outcome,
        }
    }

    /// Acts on `key` as pressed, by the keyboard or by a click on its hint.
    fn press(&mut self, key: Key, view: &View, now: Instant) -> Outcome {
        let moving = self.page == Page::Playlists
            && self.overlay.is_none()
            && matches!(
                self.config.keymap.action(Scope::Playlists, key),
                Some(Action::MoveDown | Action::MoveUp)
            );
        // Anything else acts on the order shown, so it goes after the moves made.
        if !moving {
            self.settle();
        }
        self.dispatch(key, view, now)
    }

    fn dispatch(&mut self, key: Key, view: &View, now: Instant) -> Outcome {
        if let Some(overlay) = &mut self.overlay {
            let outcome = match overlay {
                Overlay::Settings(settings) => settings.key(key, &self.config),
                Overlay::Help(help) => help.key(key, self.page, &self.config.keymap),
                Overlay::Filter(dialog) => dialog.key(key, &self.config.keymap, &mut self.local),
                Overlay::Prompt(prompt) => prompt.key(key),
                Overlay::Confirm(confirm) => confirm.key(key, &self.config.keymap),
                Overlay::Relink(relink) => relink.key(key, &self.config.keymap),
                Overlay::AddTo(picker) => picker.key(key, &self.config.keymap),
            };
            return self.overlay_outcome(outcome);
        }
        if self.page == Page::Search
            && let Some(outcome) = self.search.fixed(key, now)
        {
            return outcome;
        }
        if self.page == Page::Local && key.code() == crossterm::event::KeyCode::Esc {
            let changed = self.local.cancel() || self.local.unmark();
            return if changed { Outcome::Redraw } else { Outcome::Ignored };
        }
        let page_scope = Scope::of_page(self.page);
        let action = self
            .config
            .keymap
            .action(Scope::Global, key)
            .or_else(|| page_scope.and_then(|scope| self.config.keymap.action(scope, key)))
            .or_else(|| self.config.keymap.action(Scope::List, key));
        let Some(action) = action else { return Outcome::Ignored };
        self.page_action(action, view, now)
    }

    /// Applies what the open overlay did.
    fn overlay_outcome(&mut self, outcome: overlay::Outcome) -> Outcome {
        match outcome {
            overlay::Outcome::Close => {
                self.overlay = None;
                Outcome::Redraw
            }
            overlay::Outcome::Redraw => Outcome::Redraw,
            overlay::Outcome::Save(setting, value) => Outcome::Save(setting, value),
            overlay::Outcome::ListDevices => Outcome::ListDevices,
            overlay::Outcome::Ignored => Outcome::Ignored,
            overlay::Outcome::Run(command) => {
                self.overlay = None;
                if matches!(command, Command::Relink { .. }) {
                    self.local.cancel();
                }
                // What was selected is added; a further addition starts afresh.
                if matches!(command, Command::AddToPlaylist { .. }) && self.page == Page::Local {
                    self.local.unmark();
                }
                Outcome::Run(command)
            }
            overlay::Outcome::Submit(command) => Outcome::Run(command),
            overlay::Outcome::PickTarget(lost) => {
                if let Some(Overlay::Relink(relink)) = self.overlay.take() {
                    self.local.pick_target(lost, relink.into_title());
                }
                Outcome::Redraw
            }
        }
    }

    /// Runs `action` as its key would on the page shown: list and page actions on the page,
    /// the rest everywhere.
    fn page_action(&mut self, action: Action, view: &View, now: Instant) -> Outcome {
        let scope = action.scope();
        let rows = view.rows.unwrap_or(&NO_ROWS);
        let done = if self.page == Page::Queue && matches!(scope, Scope::List | Scope::Queue) {
            self.queue.key(action, view.session, rows)
        } else if self.page == Page::Search && matches!(scope, Scope::List | Scope::Search) {
            self.search.key(action, rows)
        } else if self.page == Page::Playlists && matches!(scope, Scope::List | Scope::Playlists) {
            self.playlists.key(action, rows, now)
        } else if self.page == Page::Local
            && matches!(scope, Scope::List | Scope::Local)
            && action != Action::Rescan
        {
            self.local.key(action, rows)
        } else {
            return self.act(action, now);
        };
        match done {
            Done::Page(outcome) => outcome,
            Done::Local(value) => {
                self.local.open(value);
                self.show(Page::Local)
            }
            Done::Playlist(id) => {
                self.playlists.open(id);
                self.show(Page::Playlists)
            }
            Done::Open(overlay) => self.open(*overlay),
            Done::Refuse(text) => {
                self.notify(text.to_owned(), Tone::Attention, now);
                Outcome::Redraw
            }
        }
    }

    /// Hovering marks what a click would act on; a left click acts on it. While an overlay
    /// is open, only what it draws takes or shows the pointer, as only its own keys act.
    pub fn mouse(&mut self, event: MouseEvent, view: &View, now: Instant) -> Outcome {
        let at = Position::new(event.column, event.row);
        // Every report says where the pointer is, a drag's and a release's included.
        let moved = self.targets.point(Some(at));
        let unchanged = if moved { Outcome::Redraw } else { Outcome::Ignored };
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // A bar still held lost its release, as when the button went up outside the
                // window.
                let released = self.targets.release().is_some();
                let Some((area, target)) = self.targets.at(at) else {
                    self.clicks.forget();
                    return if released { Outcome::Redraw } else { unchanged };
                };
                // What acts on the order shown goes after the moves made; a hint's key
                // decides that itself, as a key does, so clicked moves batch as pressed ones.
                if !matches!(target, Target::Hint(..)) {
                    self.settle();
                }
                match self.click(area, target, at, view, now) {
                    Outcome::Ignored if released => Outcome::Redraw,
                    Outcome::Ignored => unchanged,
                    outcome => outcome,
                }
            }
            // Some terminals report plain motion while the button is held.
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Moved
                if let Some((area, Target::Volume)) = self.targets.held() =>
            {
                set_volume(area, at, view).unwrap_or(unchanged)
            }
            MouseEventKind::Up(MouseButton::Left) if let Some(held) = self.targets.release() => {
                let seeking = self.seeking.take();
                let done = match held {
                    (area, Target::Seek) if seeking.as_ref() == current(view) => {
                        seek(area, at, view)
                    }
                    (area, Target::Volume) => set_volume(area, at, view),
                    _ => None,
                };
                done.unwrap_or(Outcome::Redraw)
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.settle();
                self.clicks.forget();
                let up = event.kind == MouseEventKind::ScrollUp;
                match self.targets.at(at).map(|(_, target)| target) {
                    Some(Target::Row(pane, _) | Target::Pane(pane)) => {
                        let action = if up { Action::Up } else { Action::Down };
                        self.wheel(pane, action, view, now)
                    }
                    Some(Target::Volume) => {
                        // The level it sets shows, not where a click would set it.
                        self.targets.point(None);
                        self.act(if up { Action::VolumeUp } else { Action::VolumeDown }, now)
                    }
                    _ => unchanged,
                }
            }
            _ => unchanged,
        }
    }

    /// A left press at `pressed` on `target`, drawn in `area`.
    ///
    /// A bar is held until the release:
    /// - the volume follows the pointer;
    /// - the seek waits for the release, as each seek drops what is buffered, and is dropped
    ///   when another track plays by then.
    fn click(
        &mut self,
        area: Rect,
        target: Target,
        pressed: Position,
        view: &View,
        now: Instant,
    ) -> Outcome {
        if !matches!(target, Target::Row(..)) {
            self.clicks.forget();
        }
        match target {
            Target::Action(action) => self.page_action(action, view, now),
            Target::Seek => {
                if Now::of(view.session, view.details).duration().is_none() {
                    return Outcome::Ignored;
                }
                self.targets.grab(target);
                self.seeking = current(view).cloned();
                Outcome::Redraw
            }
            Target::Volume => {
                self.targets.grab(target);
                set_volume(area, pressed, view).unwrap_or(Outcome::Redraw)
            }
            Target::Row(pane, at) => {
                let double = self.clicks.click(target, now);
                self.point(pane, Some(at), view);
                if pane.toggles() {
                    self.list_action(pane, Action::Select, view, now)
                } else if double {
                    self.list_action(pane, Action::Confirm, view, now)
                } else {
                    Outcome::Redraw
                }
            }
            Target::Pane(pane) => {
                self.point(pane, None, view);
                Outcome::Redraw
            }
            Target::Hint(pane, key) => {
                if let Some(pane) = pane {
                    self.point(pane, None, view);
                }
                match self.press(key, view, now) {
                    Outcome::Ignored if pane.is_some() => Outcome::Redraw,
                    outcome => outcome,
                }
            }
        }
    }

    /// Focuses the list `pane` and, given a row, puts its cursor there, as keys moving to it
    /// would.
    fn point(&mut self, pane: Pane, at: Option<usize>, view: &View) {
        match (pane, &mut self.overlay) {
            (Pane::NextUp | Pane::Queue, _) => self.queue.point(pane, at, view.session),
            (Pane::Playlists | Pane::Entries, _) => self.playlists.point(pane, at),
            (Pane::Local, _) => self.local.point(at),
            (Pane::SearchGroup(_) | Pane::SearchList, _) => self.search.point(pane, at),
            (Pane::Picker, Some(Overlay::AddTo(picker))) => picker.point(at),
            (Pane::Relink, Some(Overlay::Relink(relink))) => relink.point(at),
            (Pane::Dimensions | Pane::Values, Some(Overlay::Filter(dialog))) => {
                dialog.point(pane, at, &self.local);
            }
            _ => {}
        }
    }

    /// A wheel notch over the list `pane`: focuses it and moves its cursor by `action`
    /// `WHEEL_ROWS` times, as that many key presses would.
    fn wheel(&mut self, pane: Pane, action: Action, view: &View, now: Instant) -> Outcome {
        self.point(pane, None, view);
        // A cursor move only ever redraws, or asks for the next page of a Search group.
        for _ in 0..mouse::WHEEL_ROWS {
            self.list_action(pane, action, view, now);
        }
        Outcome::Redraw
    }

    /// Runs a list action on the list `pane`, where its key would.
    fn list_action(&mut self, pane: Pane, action: Action, view: &View, now: Instant) -> Outcome {
        if !pane.in_overlay() {
            return self.page_action(action, view, now);
        }
        let outcome = match &mut self.overlay {
            Some(Overlay::AddTo(picker)) => picker.act(action),
            Some(Overlay::Relink(relink)) => relink.act(action),
            Some(Overlay::Filter(dialog)) => dialog.act(action, &mut self.local),
            Some(Overlay::Help(help)) => help.act(action, self.page, &self.config.keymap),
            _ => return Outcome::Ignored,
        };
        self.overlay_outcome(outcome)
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
            Action::Settings => self.open(Overlay::Settings(Default::default())),
            Action::Help => self
                .open(Overlay::Help(Help::new(&self.config_file, self.search.multiple_sources()))),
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
            Action::Rescan if !self.local.scannable() => {
                self.notify(strings::NO_ROOTS_TO_SCAN.to_owned(), Tone::Attention, now);
                Outcome::Redraw
            }
            Action::Rescan => {
                self.notify(strings::RESCAN_STARTED.to_owned(), Tone::Plain, now);
                Outcome::Run(Command::Rescan)
            }
            // The pages take their own keys before they get here.
            Action::Search
            | Action::SwitchSource
            | Action::Expand
            | Action::SearchNext
            | Action::SearchAddTo
            | Action::AddNext
            | Action::RemoveNext
            | Action::SwitchPane
            | Action::Locate
            | Action::ClearQueue
            | Action::QueueAddTo
            | Action::PlaylistsSwitch
            | Action::CreatePlaylist
            | Action::RenamePlaylist
            | Action::Delete
            | Action::MoveDown
            | Action::MoveUp
            | Action::PushEntry
            | Action::EntryAddTo
            | Action::LocalAddTo
            | Action::Filter
            | Action::SaveSmart
            | Action::PushTrack
            | Action::Relink => Outcome::Ignored,
            // Pages without a list ignore list keys; overlays handle their own.
            Action::Up
            | Action::Down
            | Action::First
            | Action::Last
            | Action::PageUp
            | Action::PageDown
            | Action::Select
            | Action::Confirm
            | Action::SettingsClose
            | Action::SettingsSwitch
            | Action::Decrease
            | Action::Increase
            | Action::SettingsAdd
            | Action::SettingsDelete
            | Action::HelpSearch
            | Action::HelpClose
            | Action::FilterSwitch
            | Action::FilterSearch
            | Action::FilterClear
            | Action::FilterExclude
            | Action::FilterClearAll
            | Action::FilterClose => Outcome::Ignored,
        }
    }

    /// Pasted text goes to a focused input; elsewhere it is dropped, so it never fires
    /// actions.
    pub fn paste(&mut self, text: &str) -> Outcome {
        let pasted = match &mut self.overlay {
            None if self.page == Page::Search => self.search.paste(text),
            Some(Overlay::Settings(settings)) => settings.paste(text),
            Some(Overlay::Help(help)) => help.paste(text),
            Some(Overlay::Filter(dialog)) => dialog.paste(text),
            Some(Overlay::Prompt(prompt)) => {
                prompt.paste(text);
                true
            }
            _ => false,
        };
        if pasted { Outcome::Redraw } else { Outcome::Ignored }
    }

    fn open(&mut self, mut overlay: Overlay) -> Outcome {
        if let Overlay::AddTo(picker) = &mut overlay
            && let Some(targets) = self.playlists.targets(picker.except())
        {
            picker.targets(targets);
        }
        self.overlay = Some(overlay);
        // Only what it draws takes the pointer; what was hovered or held under it no longer
        // is.
        self.targets.release();
        self.targets.point(None);
        Outcome::Redraw
    }

    pub fn set_index(&mut self, index: std::sync::Arc<crate::library::search::SearchIndex>) {
        self.search.set_index(index);
    }

    pub fn search_requests(&mut self, now: Instant) -> Vec<crate::search::Request> {
        self.search.requests(self.playlists.summaries(), self.page == Page::Search, now)
    }

    pub fn searched(&mut self, reply: crate::search::Reply, now: Instant) {
        if let Some(message) = self.search.received(reply) {
            self.notify(message.into(), Tone::Attention, now);
        }
    }

    pub fn set_catalog(&mut self, catalog: std::sync::Arc<Catalog>) {
        self.local.set_catalog(catalog);
    }

    /// The filter run the Local page asks for, once per change.
    pub fn take_filter_request(&mut self) -> Option<FilterRequest> {
        self.local.take_request()
    }

    pub fn filtered(&mut self, seq: u64, filtered: Filtered) {
        self.local.filtered(seq, filtered);
    }

    /// The playlist reads the Playlists page asks for, once per change.
    pub fn take_playlists_requests(&mut self) -> Vec<PlaylistsRequest> {
        self.playlists.take_requests(self.page == Page::Playlists)
    }

    /// Something may have changed the playlists: a command ran, or the library changed.
    pub fn playlists_changed(&mut self) {
        self.playlists.changed();
    }

    /// Takes the playlists read by request `seq`; an open picker chooses from them.
    pub fn playlists_listed(
        &mut self,
        seq: u64,
        summaries: Option<Vec<(Playlist, usize)>>,
        now: Instant,
    ) {
        if !self.playlists.listed(seq, summaries, now) {
            return;
        }
        self.search.lists_changed();
        if let Some(Overlay::AddTo(picker)) = &mut self.overlay
            && let Some(targets) = self.playlists.targets(picker.except())
        {
            picker.targets(targets);
        }
    }

    pub fn entries_read(
        &mut self,
        seq: u64,
        id: PlaylistId,
        read: crate::nowplaying::EntriesRead,
        now: Instant,
    ) {
        self.playlists.entries_read(seq, id, read, now);
    }

    /// The lost track whose relink candidates to look up, once.
    pub fn take_candidates_request(&mut self) -> Option<i64> {
        self.local.take_candidates()
    }

    /// Hands found relink candidates to the dialog waiting for them.
    pub fn candidates(&mut self, lost: i64, found: Option<Vec<Candidate>>) {
        if let Some(Overlay::Relink(relink)) = &mut self.overlay
            && relink.lost() == lost
        {
            relink.found(found);
        }
    }

    /// Takes in how a sync ended, and tells it: a failure always, work the user asked for
    /// with what it did, unreadable entries when there are more than the last sync found.
    pub fn synced(&mut self, report: &SyncReport, now: Instant) {
        let stats = match &report.outcome {
            Ok(stats) => stats.as_ref(),
            Err(failure) => {
                self.local.set_roots(report.roots, None);
                self.notify(strings::sync_failed(*failure).to_owned(), Tone::Attention, now);
                return;
            }
        };
        self.local.set_roots(report.roots, stats.map(|stats| stats.offline_roots));
        if report.manual && report.regrouped {
            self.notify(strings::REGROUPED.to_owned(), Tone::Plain, now);
        }
        let Some(stats) = stats else { return };
        if report.manual {
            self.notify(strings::scan_done(stats), Tone::Plain, now);
        }
        // Every file change syncs again; an offline root is told once, not at each.
        if stats.unreachable > 0 && (report.manual || stats.unreachable > self.unreachable) {
            self.notify(strings::unreachable(stats.unreachable), Tone::Attention, now);
        }
        self.unreachable = stats.unreachable;
    }

    /// Tells the user what a command did.
    pub fn feedback(&mut self, feedback: Feedback, now: Instant) {
        let (text, tone) = match feedback {
            Feedback::SmartSaved(name) => {
                self.overlay = None;
                (strings::smart_saved(&name), Tone::Plain)
            }
            Feedback::Created { id, name } => {
                self.overlay = None;
                self.playlists.select(id);
                (strings::created(&name), Tone::Plain)
            }
            Feedback::Renamed(name) => {
                self.overlay = None;
                (strings::renamed(&name), Tone::Plain)
            }
            Feedback::Deleted(name) => (strings::deleted(&name), Tone::Plain),
            Feedback::Added { name, added } => {
                let text = strings::added(&name, added.added, added.present, added.gone);
                let tone = if added.added == 0 { Tone::Attention } else { Tone::Plain };
                (text, tone)
            }
            Feedback::Refused(Refusal::NameTaken) => {
                (strings::NAME_TAKEN.to_owned(), Tone::Attention)
            }
            Feedback::Refused(Refusal::EmptyName) => {
                (strings::NAME_EMPTY.to_owned(), Tone::Attention)
            }
            Feedback::Refused(_) => (strings::COMMAND_FAILED.to_owned(), Tone::Attention),
            Feedback::Relinked => (strings::RELINKED.to_owned(), Tone::Plain),
            Feedback::RelinkRefused => (strings::RELINK_REFUSED.to_owned(), Tone::Attention),
        };
        self.notify(text, tone, now);
    }

    fn show(&mut self, page: Page) -> Outcome {
        if page == self.page {
            return Outcome::Ignored;
        }
        // A relink target is picked on the Local page; coming back finds the list as usual.
        if self.page == Page::Local {
            self.local.cancel();
        }
        self.page = page;
        if page == Page::Search {
            self.search.show();
        }
        if page == Page::Queue {
            self.queue.locate();
        }
        Outcome::Redraw
    }

    /// Tracks the last frame listed without a known row, to look up.
    pub fn take_wanted(&mut self) -> Vec<TrackRef> {
        std::mem::take(&mut self.wanted)
    }

    pub fn notify(&mut self, text: String, tone: Tone, now: Instant) {
        self.notices.push(text, tone, now);
    }

    /// True when something changed on its own, e.g. a notice expired or a search settled.
    pub fn tick(&mut self, now: Instant) -> bool {
        let expired = self.notices.expire(now);
        let settled = self.page == Page::Search && self.search.tick(now);
        self.playlists.retry_due(now) || expired || settled
    }

    /// A command the UI runs on its own, before what the next key or click returns: the
    /// write of entry moves once their keys rest, or immediately on shutdown (`None`).
    pub fn take_command(&mut self, now: Option<Instant>) -> Option<Command> {
        self.queued.take().or_else(|| self.playlists.settle(now))
    }

    /// Queues the write of the entry moves shown, at once.
    fn settle(&mut self) {
        if self.queued.is_none() {
            self.queued = self.playlists.settle(None);
        }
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
        self.targets.clear(self.overlay.is_some());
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
            let page_area =
                chrome::play(frame, area, &self.config.keymap, self.theme, &mut self.targets);
            let block = Block { now: &playing, keys: Some(&self.config.keymap), theme: self.theme };
            let spectrum = self.spectrum.is_some() && view.session.is_some();
            let areas = play::layout(page_area, spectrum, |w| block.rows(w));
            block.draw(frame, areas.block, &mut self.targets);
            // An overlay covers the whole column, bars included.
            let bars_area = areas.spectrum.filter(|_| self.overlay.is_none());
            if let (Some(bars), Some(rect)) = (&mut self.spectrum, bars_area) {
                let heard = (playing.state() == State::Playing)
                    .then(|| view.session.map(|session| session.player().engine()))
                    .flatten();
                bars.draw(frame, rect, heard, now, self.theme);
            }
            page_area
        } else {
            let list_pane = self.page == Page::Playlists;
            let tabs = chrome::tabs_width(&self.config.keymap);
            let columns: &[Column] = match self.page {
                Page::Local => &SINGLE_SOURCE_TABLE,
                Page::Search => self.search.columns(),
                _ => &TRACK_TABLE,
            };
            let plan = layout::plan(area.width, columns, self.source_width, list_pane, tabs);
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
            let listed = match self.page {
                Page::Queue => queue::listed(view.session),
                Page::Local => self.local.listed(),
                _ => true,
            };
            let counts = match self.page {
                Page::Local => self.local.counts(),
                Page::Playlists => self.playlists.counts(),
                Page::Queue => view.session.filter(|_| listed).map(|session| {
                    let queue = session.player().queue();
                    strings::list_counts(queue.entries().len(), view.total)
                }),
                _ => None,
            };
            let hints = if self.page == Page::Search {
                self.search.prepare(page_area.height - 2, &self.config.keymap)
            } else {
                chrome::hints(self.page, listed, self.local.scannable(), &self.config.keymap)
            };
            let inner = chrome::page_box(
                frame,
                page_area,
                self.page,
                &self.config.keymap,
                self.theme,
                chrome::Footer { hints, counts },
                &mut self.targets,
            );
            let content = inner.inner(Margin::new(CONTENT_INSET, 0));
            if self.page == Page::Queue {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (session, keymap, theme) = (view.session, &self.config.keymap, self.theme);
                let columns = &plan.columns;
                let wanted = &mut self.wanted;
                let targets = &mut self.targets;
                let queue = &mut self.queue;
                queue.draw(frame, content, columns, session, rows, keymap, theme, wanted, targets);
            } else if self.page == Page::Playlists {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (keymap, theme, wanted) = (&self.config.keymap, self.theme, &mut self.wanted);
                self.playlists.draw(
                    frame,
                    content,
                    &plan.columns,
                    plan.list_pane,
                    view.session,
                    rows,
                    keymap,
                    theme,
                    wanted,
                    &mut self.targets,
                );
            } else if self.page == Page::Search {
                self.search.draw(
                    frame,
                    content,
                    &plan.columns,
                    view,
                    &self.config.keymap,
                    self.theme,
                    &mut self.wanted,
                    &mut self.targets,
                );
            } else if self.page == Page::Local {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let current = view.session.and_then(|s| s.player().queue().current());
                let current = current.map(|pick| &pick.track);
                let (keymap, theme, wanted) = (&self.config.keymap, self.theme, &mut self.wanted);
                self.local.draw(
                    frame,
                    content,
                    &plan.columns,
                    current,
                    rows,
                    keymap,
                    theme,
                    wanted,
                    &mut self.targets,
                );
            }
            page_area
        };
        // Only what the overlay draws takes the pointer, as only its keys act.
        if self.overlay.is_some() {
            self.targets.cover(area);
        }
        match &mut self.overlay {
            Some(Overlay::Settings(settings)) => {
                let (config, startup) = (&self.config, &self.startup);
                settings.draw(frame, page_area, config, startup, self.theme, &mut self.targets);
            }
            Some(Overlay::Help(help)) => {
                let keymap = &self.config.keymap;
                help.draw(frame, page_area, self.page, keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::Filter(dialog)) => {
                let keymap = &self.config.keymap;
                dialog.draw(frame, page_area, &self.local, keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::Prompt(prompt)) => {
                prompt.draw(frame, page_area, self.theme, &mut self.targets);
            }
            Some(Overlay::Confirm(confirm)) => {
                confirm.draw(frame, page_area, &self.config.keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::Relink(relink)) => {
                relink.draw(frame, page_area, &self.config.keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::AddTo(picker)) => {
                picker.draw(frame, page_area, &self.config.keymap, self.theme, &mut self.targets);
            }
            None => {}
        }
        self.notices.draw(frame, page_area, self.theme, &mut self.targets);
    }
}

/// The track playing.
fn current<'a>(view: &View<'a>) -> Option<&'a TrackRef> {
    view.session.and_then(|session| session.player().queue().current()).map(|pick| &pick.track)
}

/// The seek to where `at` falls along the progress bar drawn in `area`; `None` without a
/// track to seek in.
fn seek(area: Rect, at: Position, view: &View) -> Option<Outcome> {
    let duration = Now::of(view.session, view.details).duration()?;
    let to = mouse::seek_to(duration, mouse::share(area, at.x));
    Some(Outcome::Run(Command::Playback(Playback::SeekTo(to))))
}

/// Sets the volume to where `at` falls along the volume bar drawn in `area`; `None` when it
/// is there already.
fn set_volume(area: Rect, at: Position, view: &View) -> Option<Outcome> {
    let percent = mouse::volume_percent(mouse::share(area, at.x));
    let current = Now::of(view.session, view.details).volume;
    (mouse::volume_percent(f64::from(current)) != percent)
        .then_some(Outcome::Run(Command::Playback(Playback::SetVolume { percent })))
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
