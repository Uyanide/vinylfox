//! Drawing the frame: the page, the card beside it, the overlay and the notices.

use super::*;

impl Ui {
    /// Where this frame places the cover, and the windows drawn over the page.
    pub fn cover(&self) -> (CoverPlace, &[Rect]) {
        (self.cover, self.targets.windows())
    }

    /// Whether the page moves on its own and needs frames at the animation rate: the
    /// spectrum, while it is drawn, while playing and until its bars are down.
    pub fn animating(&self, view: &View) -> bool {
        let Some(bars) = self.spectrum.as_ref().filter(|bars| bars.shown) else { return false };
        let playing = view.session.is_some_and(|session| {
            let player = session.player();
            player.phase() == Phase::Loaded && player.is_running()
        });
        playing || !bars.analysis.as_ref().is_none_or(Spectrum::is_still)
    }

    pub fn draw(&mut self, frame: &mut Frame, view: &View, now: Instant) {
        self.cover = CoverPlace::default();
        self.targets.clear(self.overlay.is_some());
        if let Some(bars) = &mut self.spectrum {
            bars.shown = false;
        }
        let area = frame.area();
        if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
            chrome::too_small(frame, area, self.theme);
            return;
        }
        let mut playing = Now::of(view.session, view.details, view.position);
        self.live_bitrate.apply(&mut playing);
        let page_area = if self.page == Page::Play {
            let page_area = chrome::play(frame, area, view.config, self.theme, &mut self.targets);
            let block = Block { now: &playing, keys: Some(&view.config.keymap), theme: self.theme };
            let spectrum = self.spectrum.is_some() && playing.playback;
            let empty =
                view.lyric_state.and_then(|state| strings::lyrics::empty(state.result.status));
            let areas = play::layout(
                page_area,
                spectrum,
                view.lyrics.is_some() || empty.is_some(),
                view.config.ui.cover,
                |w| block.rows(w),
            );
            self.cover = areas.cover;
            if view.lyrics.is_none()
                && let (Some(rect), Some(message)) = (areas.lyrics, empty)
            {
                words::placeholder(frame, rect, message, self.theme);
            }
            block.draw(frame, areas.block, &mut self.targets);
            words::draw(
                frame,
                areas.lyrics,
                view.lyrics,
                self.theme,
                view.config.ui.lyrics_translation,
            );
            // An overlay covers the whole column, bars included.
            let bars_area = areas.spectrum.filter(|_| self.overlay.is_none());
            if let (Some(bars), Some(rect)) = (&mut self.spectrum, bars_area) {
                let heard = (playing.state() == State::Playing)
                    .then(|| view.session.and_then(|session| session.player().engine()))
                    .flatten();
                bars.draw(frame, rect, heard, now, self.theme);
            }
            page_area
        } else {
            let list_pane = self.page == Page::Playlists;
            let tabs = chrome::tabs_width(&view.config.keymap);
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
                let areas = play::card(
                    inner,
                    view.lyrics.is_some(),
                    view.config.ui.cover,
                    view.cover.shown,
                    |w| block.rows(w),
                );
                self.cover = areas.cover;
                block.draw(frame, areas.block, &mut self.targets);
                words::draw(
                    frame,
                    areas.lyrics,
                    view.lyrics,
                    self.theme,
                    view.config.ui.lyrics_translation,
                );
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
                self.search.prepare(page_area.height - 2, &view.config.keymap)
            } else {
                chrome::hints(self.page, listed, self.local.scannable(), view.config)
            };
            let inner = chrome::page_box(
                frame,
                page_area,
                self.page,
                &view.config.keymap,
                self.theme,
                chrome::Footer { hints, counts },
                &mut self.targets,
            );
            let content = inner.inner(Margin::new(CONTENT_INSET, 0));
            if self.page == Page::Queue {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (session, keymap, theme) = (view.session, &view.config.keymap, self.theme);
                let columns = &plan.columns;
                let wanted = &mut self.wanted;
                let targets = &mut self.targets;
                let queue = &mut self.queue;
                queue.draw(frame, content, columns, session, rows, keymap, theme, wanted, targets);
            } else if self.page == Page::Playlists {
                let rows = view.rows.unwrap_or(&NO_ROWS);
                let (keymap, theme, wanted) = (&view.config.keymap, self.theme, &mut self.wanted);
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
                    &view.config.keymap,
                    self.theme,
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
                    self.theme,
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
                picker.draw(frame, page_area, view, self.theme, &mut self.targets)
            }
            Some(Overlay::Settings(settings)) => {
                let (config, startup) = (view.config, &self.startup);
                settings.draw(frame, page_area, config, startup, self.theme, &mut self.targets);
            }
            Some(Overlay::Help(help)) => {
                let keymap = &view.config.keymap;
                help.draw(frame, page_area, self.page, keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::Filter(dialog)) => {
                let keymap = &view.config.keymap;
                dialog.draw(frame, page_area, &self.local, keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::Prompt(prompt)) => {
                prompt.draw(frame, page_area, self.theme, &mut self.targets);
            }
            Some(Overlay::Confirm(confirm)) => {
                confirm.draw(frame, page_area, &view.config.keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::Relink(relink)) => {
                relink.draw(frame, page_area, &view.config.keymap, self.theme, &mut self.targets);
            }
            Some(Overlay::AddTo(picker)) => {
                picker.draw(frame, page_area, &view.config.keymap, self.theme, &mut self.targets);
            }
            None => {}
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
            return;
        };
        let heard = engine.map(|engine| {
            self.heard.resize(analysis.window_len(), 0.0);
            engine.heard(&mut self.heard);
            self.heard.as_slice()
        });
        analysis.update(heard, bars::count(area.width), now);
        // Paused or stopped with every bar down is idle; silence while playing keeps the floor.
        if engine.is_none() && analysis.is_still() {
            return;
        }
        let peaks: Vec<f32> = analysis.peaks().collect();
        let levels: Vec<f32> = analysis.levels().collect();
        bars::draw(frame, area, &levels, &peaks, theme);
    }
}

#[test]
fn settled_bars_without_playback_draw_no_floor() {
    let mut bars = Bars { analysis: Some(Spectrum::new(48_000)), heard: Vec::new(), shown: false };
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(5, 3)).unwrap();
    let frame = term.draw(|f| bars.draw(f, f.area(), None, Instant::now(), Theme::new(5))).unwrap();
    assert!(frame.buffer.content.iter().all(|cell| cell.symbol() == " "));
}
