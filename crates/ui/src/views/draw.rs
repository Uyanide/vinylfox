//! Drawing the frame: the page, the card beside it, the overlay and the notices.

use super::*;
use crate::views::field::Field;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;

impl Ui {
    /// Whether the page moves on its own and needs frames at `ui.frame_rate`: the visualizer,
    /// while some of it shows, while something is heard and until it comes to rest.
    pub fn animating(&self, view: &View) -> bool {
        self.page == Page::Play
            && self.field.as_ref().is_some_and(|field| {
                field.shown
                    && (view.playback.as_ref().and_then(|p| p.audio).is_some() || !field.is_still())
            })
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
        if self.targets.area(Target::Lyrics).is_none() {
            self.words.clear();
        }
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
        self.targets.track = view.current_track().cloned();
        self.targets.item = view.current_item();
        let area = frame.area();
        if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
            chrome::too_small(frame, area, theme);
            return;
        }
        let mut playing = Now::of(view.playback.as_ref(), view.details, view.clock.at);
        self.live_bitrate.apply(&mut playing);
        let page_area = if self.page == Page::Play {
            let global = chrome::global_hints(&view.config.keymap, self.can_detach);
            let page_area =
                chrome::play(frame, area, view.config, global, theme, &mut self.targets);
            self.draw_playback(frame, page_area, &playing, view, theme);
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
                self.draw_playback(
                    frame,
                    inner.inner(Margin::new(CONTENT_INSET, 0)),
                    &playing,
                    view,
                    theme,
                );
                rest
            } else {
                area
            };
            let footer = self.footer(view, page_area.height);
            let inner = chrome::page_box(
                frame,
                page_area,
                self.page,
                &view.config.keymap,
                theme,
                footer,
                &mut self.targets,
            );
            let content = inner.inner(Margin::new(CONTENT_INSET, 0));
            self.draw_content(frame, content, &plan, view, theme);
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

    fn draw_playback(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        playing: &Now,
        view: &View,
        theme: Theme,
    ) {
        let full = self.page == Page::Play;
        let block = Block { now: playing, keys: full.then_some(&view.config.keymap), theme };
        let rows = |w| block.rows(w);
        let layout = if full { play::layout } else { play::card };
        let areas = layout(area, self.cell, view.config.lyrics.enabled, view.config.ui.cover, rows);
        self.cover = areas.cover;
        block.draw(frame, areas.block, &mut self.targets);
        fill(frame, &areas, view, theme);
        if let Some(area) = areas.lyrics {
            self.words.draw(frame, area, view, theme, areas.align, &mut self.targets);
        }
    }

    fn footer(&mut self, view: &View, height: u16) -> chrome::Footer {
        let listed = match self.page {
            Page::Queue => queue::listed(view.playback.as_ref()),
            Page::Local => self.local.listed(),
            _ => true,
        };
        let counts = match self.page {
            Page::Local => self.local.counts(),
            Page::Playlists => self.playlists.counts(),
            Page::Queue => view.playback.as_ref().filter(|_| listed).map(|playback| {
                let queue = playback.queue;
                strings::list_counts(queue.entries().len(), view.total)
            }),
            _ => None,
        };
        let global = chrome::global_hints(&view.config.keymap, self.can_detach);
        let mut hints = if self.page == Page::Discover {
            self.discover.hints(&view.config.keymap, global)
        } else if self.page == Page::Search {
            self.search.prepare(height - 2, &view.config.keymap, global)
        } else {
            chrome::hints(self.page, listed, self.local.scannable(), view.config, global)
        };
        if self.page == Page::Queue
            && matches!(
                view.playback.as_ref().and_then(|s| s.source),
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

        chrome::Footer { hints, counts }
    }

    fn draw_content(
        &mut self,
        frame: &mut Frame,
        content: Rect,
        plan: &layout::Plan,
        view: &View,
        theme: Theme,
    ) {
        let rows = view.rows.unwrap_or(&NO_ROWS);
        let keys = &view.config.keymap;
        let wanted = &mut self.wanted;
        let targets = &mut self.targets;
        let columns = &plan.columns;
        match self.page {
            Page::Queue => self.queue.draw(
                frame,
                content,
                columns,
                view.playback.as_ref(),
                rows,
                keys,
                theme,
                wanted,
                targets,
            ),
            Page::Playlists => self.playlists.draw(
                frame,
                content,
                columns,
                plan.list_pane,
                view.playback.as_ref(),
                rows,
                keys,
                theme,
                wanted,
                targets,
            ),
            Page::Discover => {
                self.discover.draw(frame, content, plan, view, theme, wanted, targets)
            }
            Page::Search => {
                self.search.draw(frame, content, columns, view, keys, theme, wanted, targets)
            }
            Page::Local => {
                let current = view.current_track();
                self.local.draw(
                    frame,
                    content,
                    columns,
                    current,
                    rows,
                    view.config,
                    theme,
                    wanted,
                    targets,
                );
            }
            Page::Play => unreachable!("Play has its own layout"),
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
        field.advance(view.playback.as_ref().and_then(|p| p.audio), Instant::now());
        let mut keep = self.targets.windows().to_vec();
        keep.extend(self.cover.at);
        field.draw(buf, area, &keep, view.config.ui.spectrum_gain);
    }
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
}
