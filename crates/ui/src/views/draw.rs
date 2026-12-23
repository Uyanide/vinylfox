//! Drawing the frame: the page, the card beside it, the overlay and the notices.

use super::*;
use crate::views::field::Field;
use playback::player::Phase;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;

impl Ui {
    /// Whether the page moves on its own and needs frames at `ui.frame_rate`: the visualizer,
    /// while some of it shows, while something is heard and until it comes to rest.
    pub fn animating(&self, view: &View) -> bool {
        self.page == Page::Play
            && self
                .field
                .as_ref()
                .is_some_and(|field| field.shown && (audible(view).is_some() || !field.is_still()))
    }

    /// Draws the frame; `cover` draws the artwork where this frame places it, given the windows
    /// drawn over the page.
    ///
    /// Returns the cell under the cursor of the input that takes typed text, if one is focused.
    ///
    /// The background fill comes last: cells the cover copies in carry no background of their
    /// own, and a kitty placeholder or the erase before a sixel shows it around the image.
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        view: &View,
        cover: impl FnOnce(&mut Buffer, CoverPlace, &[Rect]),
    ) -> Option<Position> {
        self.draw_frame(frame, view);
        cover(frame.buffer_mut(), self.cover, self.targets.windows());
        theme::fill_background(frame.buffer_mut(), self.canvas);
        self.targets.caret()
    }

    fn draw_frame(&mut self, frame: &mut Frame, view: &View) {
        let theme =
            Theme::for_frame(&view.config.ui, view.cover.accent, self.dark_background, self.canvas);
        self.cover = CoverPlace::default();
        if let Some(field) = &mut self.field {
            field.shown = false;
        }
        self.targets.clear(self.overlay.is_some());
        let area = frame.area();
        if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
            chrome::too_small(frame, area, theme);
            return;
        }
        let mut playing = Now::of(view.session, view.details, view.position);
        self.live_bitrate.apply(&mut playing);
        let page_area = if self.page == Page::Play {
            let page_area = chrome::play(frame, area, view.config, theme, &mut self.targets);
            let block = Block { now: &playing, keys: Some(&view.config.keymap), theme };
            let areas = play::layout(
                page_area,
                self.cell,
                view.config.lyrics.enabled,
                view.config.ui.cover,
                |w| block.rows(w),
            );
            self.cover = areas.cover;
            block.draw(frame, areas.block, &mut self.targets);
            fill(frame, &areas, view, theme);
            page_area
        } else {
            let list_pane = self.page == Page::Playlists
                || (self.page == Page::Discover && self.discover.available());
            let tabs = chrome::tabs_width(&view.config.keymap);
            let columns: &[Column] = match self.page {
                Page::Local | Page::Search | Page::Discover => &SINGLE_SOURCE_TABLE,
                _ => &TRACK_TABLE,
            };
            let plan = layout::plan(area.width, columns, self.source_width, list_pane, tabs);
            let page_area = if plan.card {
                let [card, rest] =
                    Layout::horizontal([Constraint::Length(CARD_WIDTH), Constraint::Fill(1)])
                        .areas(area);
                let inner = chrome::card(frame, card, theme);
                let block = Block { now: &playing, keys: None, theme };
                let inner = inner.inner(Margin::new(CONTENT_INSET, 0));
                let areas = play::card(
                    inner,
                    self.cell,
                    view.config.lyrics.enabled,
                    view.config.ui.cover,
                    |w| block.rows(w),
                );
                self.cover = areas.cover;
                block.draw(frame, areas.block, &mut self.targets);
                fill(frame, &areas, view, theme);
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
            let mut hints = if self.page == Page::Discover {
                self.discover.hints(&view.config.keymap)
            } else if self.page == Page::Search {
                self.search.prepare(page_area.height - 2, &view.config.keymap)
            } else {
                chrome::hints(self.page, listed, self.local.scannable(), view.config)
            };
            if self.page == Page::Queue
                && matches!(
                    view.session.and_then(|s| s.source()),
                    Some(playback::Source::Station { .. })
                )
                && let Some(h) = chrome::Hint::of(
                    &view.config.keymap,
                    Action::LeaveStation,
                    strings::action(Action::LeaveStation),
                )
            {
                hints.insert(0, h);
            }
            if self.page == Page::Playlists
                && self.playlists.has_remote()
                && let Some(h) = chrome::Hint::of(
                    &view.config.keymap,
                    Action::RefreshLibrary,
                    strings::action(Action::RefreshLibrary),
                )
            {
                hints.insert(0, h);
            }
            let inner = chrome::page_box(
                frame,
                page_area,
                self.page,
                &view.config.keymap,
                theme,
                chrome::Footer { hints, counts },
                &mut self.targets,
            );
            let content = inner.inner(Margin::new(CONTENT_INSET, 0));
            if self.page == Page::Queue {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (session, keymap) = (view.session, &view.config.keymap);
                let columns = &plan.columns;
                let wanted = &mut self.wanted;
                let targets = &mut self.targets;
                let queue = &mut self.queue;
                queue.draw(frame, content, columns, session, rows, keymap, theme, wanted, targets);
            } else if self.page == Page::Playlists {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (keymap, wanted) = (&view.config.keymap, &mut self.wanted);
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
            } else if self.page == Page::Discover {
                self.discover.draw(
                    frame,
                    content,
                    &plan,
                    view,
                    theme,
                    &mut self.wanted,
                    &mut self.targets,
                );
            } else if self.page == Page::Search {
                self.search.draw(
                    frame,
                    content,
                    &plan.columns,
                    view,
                    &view.config.keymap,
                    theme,
                    &mut self.wanted,
                    &mut self.targets,
                );
            } else if self.page == Page::Local {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let current = view.session.and_then(|s| s.player().queue().current());
                let current = current.map(|pick| &pick.track);
                self.local.draw(
                    frame,
                    content,
                    &plan.columns,
                    current,
                    rows,
                    view.config,
                    theme,
                    &mut self.wanted,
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
            Some(Overlay::Lyrics(picker)) => {
                picker.draw(frame, page_area, view, theme, &mut self.targets)
            }
            Some(Overlay::Settings(settings)) => {
                let (config, startup) = (view.config, &self.startup);
                settings.draw(frame, page_area, config, startup, theme, &mut self.targets);
            }
            Some(Overlay::Help(help)) => {
                let keymap = &view.config.keymap;
                help.draw(frame, page_area, self.page, keymap, theme, &mut self.targets);
            }
            Some(Overlay::Filter(dialog)) => {
                let keymap = &view.config.keymap;
                dialog.draw(frame, page_area, &self.local, keymap, theme, &mut self.targets);
            }
            Some(Overlay::Prompt(prompt)) => {
                prompt.draw(frame, page_area, theme, &mut self.targets);
            }
            Some(Overlay::Confirm(confirm)) => {
                confirm.draw(frame, page_area, &view.config.keymap, theme, &mut self.targets);
            }
            Some(Overlay::Relink(relink)) => {
                relink.draw(frame, page_area, &view.config.keymap, theme, &mut self.targets);
            }
            Some(Overlay::AddTo(picker)) => {
                picker.draw(frame, page_area, &view.config.keymap, theme, &mut self.targets);
            }
            None => {}
        }
        self.notices.draw(frame, page_area, theme, &mut self.targets);
        if self.page == Page::Play {
            self.draw_field(frame.buffer_mut(), page_area, view, theme);
        }
    }

    /// Draws the visualizer last, so it knows every cell the page, the overlay and the
    /// notices drew, and stays out of them.
    fn draw_field(&mut self, buf: &mut Buffer, area: Rect, view: &View, theme: Theme) {
        if !view.config.ui.spectrum || self.canvas.depth() != crate::colors::ColorDepth::Truecolor {
            self.field = None;
            return;
        }
        let field = self.field.get_or_insert_with(Field::default);
        if field.glow.as_ref().is_none_or(|glow| !glow.suits(theme)) {
            field.glow = Some(theme.glow(self.canvas, self.dark_background));
        }
        field.advance(audible(view), Instant::now());
        let mut keep = self.targets.windows().to_vec();
        keep.extend(self.cover.at);
        field.draw(buf, area, &keep, view.config.ui.spectrum_gain);
    }
}

/// The engine while it plays something; paused or stopped, nothing more is heard.
fn audible<'a>(view: &View<'a>) -> Option<&'a engine::Engine> {
    let player = view.session?.player();
    (player.phase() == Phase::Loaded && player.is_running()).then(|| player.engine()).flatten()
}

/// Fills the cover square and the lyrics area, which the layout reserves whatever the track has.
/// A square without an image shows its corners, an area without lines the lookup's status.
fn fill(frame: &mut Frame, areas: &play::Areas, view: &View, theme: Theme) {
    if !view.cover.shown
        && let Some(at) = areas.cover.at
    {
        chrome::corners(frame, at, theme);
    }
    let status = view.lyric_state.and_then(|state| strings::lyrics::empty(state.result.status));
    if view.lyrics.is_none()
        && let (Some(rect), Some(message)) = (areas.lyrics, status)
    {
        words::placeholder(frame, rect, message, theme, areas.align);
    }
    let translation = view.config.ui.lyrics_translation;
    words::draw(frame, areas.lyrics, view.lyrics, theme, translation, areas.align);
}
