//! Keys and the actions they run, wherever they came from: a key press or a clicked hint.

use super::*;

const LYRICS_OFFSET_STEP: i64 = 100;
const LYRICS_OFFSET_RANGE: std::ops::RangeInclusive<i64> = -60_000..=60_000;

impl Ui {
    /// Any key press clears the hover: the keyboard is in use, and a hover left from the
    /// mouse would mark a stale target.
    pub(super) fn key(&mut self, event: KeyEvent, view: &View, now: Instant) -> Outcome {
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
    pub(super) fn press(&mut self, key: Key, view: &View, now: Instant) -> Outcome {
        let moving = self.page == Page::Playlists
            && self.overlay.is_none()
            && matches!(
                view.config.keymap.action(Scope::Playlists, key),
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
                Overlay::Lyrics(picker) => picker.key(key, &view.config.keymap),
                Overlay::Settings(settings) => settings.key(key, view.config),
                Overlay::Help(help) => help.key(key, self.page, &view.config.keymap),
                Overlay::Filter(dialog) => dialog.key(key, &view.config.keymap, &mut self.local),
                Overlay::Prompt(prompt) => prompt.key(key),
                Overlay::Confirm(confirm) => confirm.key(key, &view.config.keymap),
                Overlay::Relink(relink) => relink.key(key, &view.config.keymap),
                Overlay::AddTo(picker) => picker.key(key, &view.config.keymap),
            };
            return self.overlay_outcome(outcome);
        }
        if self.page == Page::Search
            && let Some(outcome) = self.search.fixed(key, now)
        {
            return outcome;
        }
        if key.code() == crossterm::event::KeyCode::Esc {
            let changed = match self.page {
                Page::Local => self.local.cancel() || self.local.unmark(),
                Page::Playlists => self.playlists.back(),
                Page::Discover => self.discover.back(),
                _ => false,
            };
            return if changed { Outcome::Redraw } else { Outcome::Ignored };
        }
        let page_scope = self.page.scope();
        let action = view
            .config
            .keymap
            .action(Scope::Global, key)
            .or_else(|| page_scope.and_then(|scope| view.config.keymap.action(scope, key)))
            .or_else(|| view.config.keymap.action(Scope::List, key));
        let Some(action) = action else { return Outcome::Ignored };
        self.page_action(action, view, now)
    }

    /// Applies what the open overlay did.
    pub(super) fn overlay_outcome(&mut self, outcome: overlay::Outcome) -> Outcome {
        self.take_auth();
        match outcome {
            overlay::Outcome::Close => {
                self.overlay = None;
                Outcome::Redraw
            }
            overlay::Outcome::Redraw => Outcome::Redraw,
            overlay::Outcome::Save(setting, value) => Outcome::Save(setting, value),
            overlay::Outcome::ReloadLyrics => {
                self.overlay = None;
                Outcome::ReloadLyrics
            }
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
    pub(super) fn page_action(&mut self, action: Action, view: &View, now: Instant) -> Outcome {
        if !available(action, view.config.lyrics.enabled) {
            if action == Action::Lyrics {
                self.notify(strings::lyrics::DISABLED.into(), Tone::Plain, now);
                return Outcome::Redraw;
            }
            return Outcome::Ignored;
        }
        let scope = action.scope();
        let rows = view.rows.unwrap_or(&NO_ROWS);
        let done = if self.page == Page::Queue && matches!(scope, Scope::List | Scope::Queue) {
            self.queue.key(action, view.playback.as_ref(), rows)
        } else if self.page == Page::Search && matches!(scope, Scope::List | Scope::Search) {
            self.search.key(action, rows)
        } else if self.page == Page::Discover && matches!(scope, Scope::List | Scope::Discover) {
            self.discover.key(action, rows, now)
        } else if self.page == Page::Playlists && matches!(scope, Scope::List | Scope::Playlists) {
            self.playlists.key(action, rows, now)
        } else if self.page == Page::Local
            && matches!(scope, Scope::List | Scope::Local)
            && action != Action::Rescan
        {
            self.local.key(action, rows)
        } else {
            return self.act(action, view, now);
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

    pub(super) fn act(&mut self, action: Action, view: &View, now: Instant) -> Outcome {
        let playback = |playback| Outcome::Run(Command::Playback(playback));
        match action {
            Action::PagePlay => self.show(Page::Play),
            Action::PageQueue => self.show(Page::Queue),
            Action::PageDiscover => self.show(Page::Discover),
            Action::PageSearch => self.show(Page::Search),
            Action::PagePlaylists => self.show(Page::Playlists),
            Action::PageLocal => self.show(Page::Local),
            Action::Quit => Outcome::Quit,
            Action::Redraw => Outcome::Repaint,
            Action::Settings => {
                let sources = self
                    .lyric_services
                    .as_ref()
                    .map(|(chain, _)| chain.sources.iter().map(|s| s.id().to_owned()).collect())
                    .unwrap_or_default();
                self.open(Overlay::Settings(settings::Settings::new(
                    self.log_override,
                    sources,
                    view.config,
                    &self.providers,
                )))
            }
            Action::Help => self.open(Overlay::Help(Help::new(
                view.config_file,
                help::MultipleSources {
                    search: self.search.multiple_sources(),
                    discover: self.discover.multiple_sources(),
                },
                view.config.lyrics.enabled,
            ))),
            Action::ReloadAudio => playback(Playback::ReloadAudio),
            Action::PlayPause => playback(Playback::PlayPause),
            Action::Next => playback(Playback::Next),
            Action::Previous => playback(Playback::Previous),
            Action::SeekBackward => playback(Playback::SeekBackward),
            Action::SeekForward => playback(Playback::SeekForward),
            Action::VolumeDown => playback(Playback::VolumeDown),
            Action::VolumeUp => playback(Playback::VolumeUp),
            Action::Shuffle => playback(Playback::ToggleShuffle),
            Action::Repeat => playback(Playback::CycleRepeat),
            Action::Lyrics | Action::LyricsEarlier | Action::LyricsLater => {
                let Some(playback) = view.playback.as_ref() else { return Outcome::Ignored };
                let Some(pick) = playback.queue.current() else {
                    self.notify(strings::NOT_PLAYING.into(), Tone::Plain, now);
                    return Outcome::Redraw;
                };
                if action == Action::Lyrics {
                    let Some((chain, handle)) = &self.lyric_services else {
                        return Outcome::Ignored;
                    };
                    let picker = overlay::Picker::new(
                        pick.track.clone(),
                        chain.configured(view.config.lyrics.sources.as_deref()),
                        handle.clone(),
                        view,
                    );
                    return self.open(Overlay::Lyrics(Box::new(picker)));
                }
                if playback.relinking {
                    return Outcome::Ignored;
                }
                let Some(state) = view.lyric_state else { return Outcome::Ignored };
                if state.prepared.is_none() {
                    self.notify(strings::LOADING.into(), Tone::Plain, now);
                    return Outcome::Redraw;
                }
                let step = if action == Action::LyricsEarlier {
                    LYRICS_OFFSET_STEP
                } else {
                    -LYRICS_OFFSET_STEP
                };
                let ms = state
                    .offset
                    .saturating_add(step)
                    .clamp(*LYRICS_OFFSET_RANGE.start(), *LYRICS_OFFSET_RANGE.end());
                self.notices.offset(ms, now);
                Outcome::Run(Command::Lyrics(pick.track.clone(), store::lyrics::Edit::Offset(ms)))
            }
            Action::Like => match view.current_track() {
                Some(track) => Outcome::Run(Command::ToggleFavorite(track.clone())),
                None => Outcome::Ignored,
            },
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
            | Action::DiscoverRefresh
            | Action::DiscoverSource
            | Action::DiscoverSwitch
            | Action::DiscoverNext
            | Action::DiscoverAddTo
            | Action::SwitchSource
            | Action::Expand
            | Action::SearchNext
            | Action::SearchAddTo
            | Action::AddNext
            | Action::RemoveNext
            | Action::SwitchPane
            | Action::Locate
            | Action::LeaveStation
            | Action::RefreshLibrary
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
            | Action::ResetLyrics
            | Action::LyricsClose
            | Action::LyricsSearch
            | Action::LyricsSource
            | Action::LyricsReload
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
    pub(super) fn paste(&mut self, text: &str) -> Outcome {
        let pasted = match &mut self.overlay {
            None if self.page == Page::Search => self.search.paste(text),
            Some(Overlay::Lyrics(picker)) => picker.paste(text),
            Some(Overlay::Settings(settings)) => settings.paste(text),
            Some(Overlay::Help(help)) => help.paste(text),
            Some(Overlay::Filter(dialog)) => dialog.paste(text),
            Some(Overlay::Prompt(prompt)) => {
                prompt.paste(text);
                true
            }
            _ => false,
        };
        self.take_auth();
        if pasted { Outcome::Redraw } else { Outcome::Ignored }
    }

    fn take_auth(&mut self) {
        if let Some(Overlay::Settings(s)) = &mut self.overlay
            && let Some((provider, action)) = s.request.take()
        {
            let state = self.accounts.get_mut(provider).expect("registered account");
            state.auth_seq += 1;
            let auth = self.providers[provider].auth().expect("registered account");
            let future = auth.act(action);
            self.auth_requests.push(crate::search::Request::Auth {
                provider,
                epoch: auth.epoch(),
                seq: state.auth_seq,
                future,
            });
        }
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

    fn show(&mut self, page: Page) -> Outcome {
        if page == self.page {
            return Outcome::Ignored;
        }
        // A relink target is picked on the Local page; coming back finds the list as usual.
        if self.page == Page::Local {
            self.local.cancel();
        }
        if self.page == Page::Discover {
            self.discover.pause();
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

    /// Queues the write of the entry moves shown, at once.
    pub(super) fn settle(&mut self) {
        if self.queued.is_none() {
            self.queued = self.playlists.settle(None);
        }
    }
}
