//! Terminal UI: pages, the card beside them, notices.

mod catalog;
mod chrome;
mod discover;
mod field;
mod filter;
#[cfg(test)]
mod fixture;
mod help;
mod input;
use config::{key, keys};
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
mod words;

mod effects;
pub use effects::{Effect, Input, Query, Step};
mod dispatch;
mod draw;
mod pointer;
mod results;

use std::path::Path;
use std::time::Instant;

use crossterm::event::{KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};

use crate::action::{Command, Feedback, Playback};
use crate::rows::Rows;
use crate::views::help::Help;
use crate::views::key::Key;
use crate::views::keys::{Action, Scope};
use crate::views::layout::{CARD_WIDTH, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::views::layout::{Column, SINGLE_SOURCE_TABLE, TRACK_TABLE};
use crate::views::local::LocalPage;
use crate::views::mouse::{Clicks, Pane, Target, Targets};
use crate::views::notice::{Notices, Tone};
use crate::views::nowplaying::{Block, LiveBitrate, Now};
use crate::views::overlay::Overlay;
use crate::views::page::Page;
use crate::views::playlists::PlaylistsPage;
use crate::views::queue::QueuePage;
use crate::views::theme::{CONTENT_INSET, Theme};
use config::{Config, Setting, Value};
use library::SyncReport;
use library::catalog::{Catalog, Filtered};
use playback::session::PlaybackView;
use provider::Profiles;
use provider::TrackRef;
use store::playlists::{Playlist, PlaylistId, Refusal};
use store::read::Candidate;
use store::read::Details;
use store::refs::Total;

fn available(action: Action, lyrics_enabled: bool) -> bool {
    lyrics_enabled
        || !(matches!(
            action,
            Action::Lyrics
                | Action::LyricsPrevious
                | Action::LyricsNext
                | Action::LyricsEarlier
                | Action::LyricsLater
                | Action::ResetLyrics
        ) || action.scope() == Scope::LyricsOverlay)
}

/// Rows when the caller keeps none.
static NO_ROWS: std::sync::LazyLock<Rows> = std::sync::LazyLock::new(Rows::default);

pub use crate::views::local::Request as FilterRequest;
pub use crate::views::play::{CellSize, CoverPlace, MAX_COVER_WIDTH};
pub use crate::views::playlists::{EntriesRead, Request as PlaylistsRequest};
pub use crate::views::settings::startup;
pub use crate::views::theme::{Accent, Canvas, TerminalColors};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CandidateRequest {
    pub lost: i64,
    pub seq: u64,
}

/// What an input did: a key, a click, a paste.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Ignored,
    Redraw,
    Repaint,
    Quit,
    /// Leaves this terminal while the music plays on.
    Detach,
    Run(Command),
    Save(Setting, Value),
    ListDevices,
    ReloadLyrics,
}

use page::Done;
#[derive(Clone, Copy)]
pub struct LyricView<'a> {
    pub timeline: &'a lyrics::Timeline,
    pub cursor: Option<lyrics::Cursor>,
    pub revision: u64,
}

/// What the pages show, owned elsewhere.
pub struct View<'a> {
    pub config: &'a Config,
    pub config_file: &'a Path,
    pub playback: Option<PlaybackView<'a>>,
    /// What the store holds about the current track, once looked up.
    pub details: Option<&'a Details>,
    pub clock: playback::player::Clock,
    pub lyrics: Option<LyricView<'a>>,
    pub lyric_state: Option<lyrics::lookup::State<'a>>,
    /// Rows of listed tracks looked up so far.
    pub rows: Option<&'a Rows>,
    /// The queue's source's total length, once summed for its current entries.
    pub total: Option<Total>,
    pub cover: CoverArt,
}

/// The current track's artwork as far as the frame needs it; the image itself is drawn
/// outside the UI, into the slot `Ui::cover` gives.
#[derive(Debug, Clone, Copy, Default)]
pub struct CoverArt {
    /// An image is encoded for the slot and can be drawn.
    pub shown: bool,
    /// Needs only the decoded artwork, so it exists with the slot hidden too.
    pub accent: Option<Accent>,
}

impl View<'_> {
    fn current_item(&self) -> Option<::queue::ItemId> {
        self.playback.as_ref()?.queue.current_id()
    }

    fn track_duration(&self) -> Option<std::time::Duration> {
        Now::track_duration(self.playback.as_ref()?, self.details)
    }

    fn current_track(&self) -> Option<&TrackRef> {
        self.playback.as_ref()?.queue.current().map(|pick| &pick.track)
    }
}

struct AccountState {
    epoch: u64,
    auth_seq: u64,
}

pub struct Ui {
    lyric_services: Option<lyrics::lookup::Sources>,
    page: Page,
    log_override: Option<&'static str>,
    startup: Vec<(Setting, Value)>,
    notices: Notices,
    /// The open overlay; while it is, only its keys, list keys and `Esc` act.
    overlay: Option<Overlay>,

    /// What the last frame drew that a click acts on.
    targets: Targets,
    clicks: Clicks,
    words: words::Viewport,
    /// The same track may follow itself as a different entry.
    seeking: Option<::queue::ItemId>,
    cover: CoverPlace,
    live_bitrate: LiveBitrate,
    queue: QueuePage,
    discover: discover::Discover,
    accounts: std::collections::HashMap<&'static str, AccountState>,
    providers: Profiles,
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
    /// The terminal background is dark; the `auto` accent follows it.
    dark_background: bool,
    /// The background cells show and how many colors the terminal shows.
    canvas: Canvas,
    cell: CellSize,
    /// The Play page's visualizer while `ui.spectrum` is on and the terminal can show it.
    field: Option<field::Field>,
    can_detach: bool,
}

impl Ui {
    pub fn enable_lyrics(&mut self, sources: lyrics::lookup::Sources) {
        self.lyric_services = Some(sources);
    }

    fn poll_lyrics(&mut self, view: &View) -> Outcome {
        let Some(Overlay::Lyrics(picker)) = &mut self.overlay else { return Outcome::Ignored };
        let outcome = picker.poll(view);
        self.overlay_outcome(outcome)
    }

    pub fn waiting_for_devices(&self) -> bool {
        matches!(&self.overlay, Some(Overlay::Settings(settings)) if settings.waiting)
    }

    pub fn devices(&mut self, config: &Config, devices: Option<Vec<engine::OutputDevice>>) {
        if let Some(Overlay::Settings(settings)) = &mut self.overlay {
            settings.devices(config, devices);
        }
    }

    /// `changed` tells whether the saved value differs from the one in effect before.
    pub fn setting_saved(&mut self, setting: Setting, changed: bool, now: Instant) {
        if let Some(Overlay::Settings(settings)) = &mut self.overlay {
            settings.saved();
        }
        match setting {
            Setting::Roots if changed => {
                self.notify(strings::RESCAN_STARTED.to_owned(), Tone::Plain, now);
            }
            Setting::Separators if changed => {
                self.notify(strings::REGROUP_STARTED.to_owned(), Tone::Plain, now);
            }
            _ => {}
        }
    }

    /// `startup` holds the values in effect of the settings that wait for a restart.
    pub fn new(
        startup: Vec<(Setting, Value)>,
        log_override: Option<&'static str>,
        providers: Profiles,
    ) -> Self {
        let names = providers
            .values()
            .map(|p| p.name())
            .chain([strings::column(Column::Source), strings::provider(None)]);
        let source_width = names.map(text::width).max().unwrap_or(0);
        Self {
            page: Page::Play,
            notices: Notices::default(),
            overlay: None,
            log_override,
            startup,
            targets: Targets::default(),
            clicks: Clicks::default(),
            words: Default::default(),
            seeking: None,
            cover: CoverPlace::default(),
            live_bitrate: LiveBitrate::default(),
            queue: QueuePage::default(),
            accounts: providers
                .values()
                .filter(|p| p.supports_auth())
                .map(|p| (p.id(), AccountState { epoch: p.account_epoch(), auth_seq: 0 }))
                .collect(),
            discover: discover::Discover::new(&providers),
            search: search::Search::new(&providers),
            playlists: PlaylistsPage::with_providers(&providers),
            providers,
            queued: None,
            lyric_services: None,
            local: LocalPage::default(),
            unreachable: 0,
            wanted: Vec::new(),
            source_width: u16::try_from(source_width).unwrap_or(u16::MAX),
            dark_background: true,
            canvas: Canvas::default(),
            cell: CellSize::default(),
            field: None,
            can_detach: false,
        }
    }

    /// The background cells show, whether it is `dark`, and how many colors the terminal shows.
    pub fn set_terminal(&mut self, canvas: Canvas, dark: bool) {
        self.dark_background = dark;
        self.canvas = canvas;
        self.field = None;
    }

    /// Whether the player can go on without this terminal; hinted only if so.
    pub fn set_can_detach(&mut self, can_detach: bool) {
        self.can_detach = can_detach;
    }

    pub fn set_cell(&mut self, cell: CellSize) {
        self.cell = cell;
    }
}
