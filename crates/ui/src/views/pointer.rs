//! The pointer: what a click, a drag or the wheel over a drawn target does.

use super::*;

impl Ui {
    /// Hovering marks what a click would act on; a left click acts on it. While an overlay
    /// is open, only what it draws takes or shows the pointer, as only its own keys act.
    pub(super) fn mouse(&mut self, event: MouseEvent, view: &View, now: Instant) -> Outcome {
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
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Moved => {
                let Some((area, Target::Volume)) = self.targets.held() else { return unchanged };
                set_volume(area, at, view).unwrap_or(unchanged)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(held) = self.targets.release() else { return unchanged };
                let seeking = self.seeking.take();
                let done = match held {
                    (area, Target::Seek) if seeking.is_some() && seeking == view.current_item() => {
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
                    Some(Target::Lyrics | Target::Phrase(_)) if self.overlay.is_none() => {
                        if let Some(area) = self.targets.area(Target::Lyrics)
                            && self.words.scroll(view, area, up, now)
                        {
                            Outcome::Redraw
                        } else {
                            unchanged
                        }
                    }
                    Some(Target::Volume) => {
                        // The level it sets shows, not where a click would set it.
                        self.targets.point(None);
                        self.act(if up { Action::VolumeUp } else { Action::VolumeDown }, view, now)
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
    ///   when another entry plays by then.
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
            Target::Action(Action::Like) if self.targets.track.as_ref() != view.current_track() => {
                Outcome::Ignored
            }
            Target::Action(action) => self.page_action(action, view, now),
            Target::Seek if self.targets.item != view.current_item() => Outcome::Ignored,
            Target::Seek => {
                if view.track_duration().is_none() {
                    return Outcome::Ignored;
                }
                self.targets.grab(target);
                self.seeking = view.current_item();
                Outcome::Redraw
            }
            Target::Lyrics => Outcome::Ignored,
            Target::Phrase(i) => {
                if self.overlay.is_some() {
                    return Outcome::Ignored;
                }
                self.words.click(view, i).unwrap_or(Outcome::Ignored)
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
                } else if double && pane.confirms() {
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
            (Pane::NextUp | Pane::Queue, _) => self.queue.point(pane, at, view.playback.as_ref()),
            (Pane::Playlists | Pane::Entries, _) => self.playlists.point(pane, at),
            (Pane::Local, _) => self.local.point(at),
            (Pane::SearchGroup(_) | Pane::SearchList, _) => self.search.point(pane, at),
            (Pane::Directory | Pane::Preview, _) => self.discover.point(pane, at),
            (Pane::Picker, Some(Overlay::AddTo(picker))) => picker.point(at),
            (Pane::Lyrics, Some(Overlay::Lyrics(picker))) => picker.point(at),
            (Pane::Relink, Some(Overlay::Relink(relink))) => relink.point(at),
            (_, Some(Overlay::Settings(settings))) => settings.point(pane, at),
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
            Some(Overlay::Lyrics(picker)) => picker.act(action),
            Some(Overlay::Relink(relink)) => relink.act(action),
            Some(Overlay::Filter(dialog)) => dialog.act(action, &mut self.local),
            Some(Overlay::Settings(settings)) => settings.act(action, view.config),
            Some(Overlay::Help(help)) => help.act(action, self.page, &view.config.keymap),
            _ => return Outcome::Ignored,
        };
        self.overlay_outcome(outcome)
    }
}

/// The seek to where `at` falls along the progress bar drawn in `area`; `None` without a
/// track to seek in.
fn seek(area: Rect, at: Position, view: &View) -> Option<Outcome> {
    let duration = view.track_duration()?;
    let to = mouse::seek_to(duration, mouse::share(area, at.x));
    Some(Outcome::Run(Command::SeekTo(view.current_item()?, to)))
}

/// Sets the volume to where `at` falls along the volume bar drawn in `area`; `None` when it
/// is there already.
fn set_volume(area: Rect, at: Position, view: &View) -> Option<Outcome> {
    let percent = mouse::volume_percent(mouse::share(area, at.x));
    let current = view.playback.as_ref()?.volume;
    (mouse::volume_percent(f64::from(current)) != percent)
        .then_some(Outcome::Run(Command::Playback(Playback::SetVolume(f32::from(percent) / 100.0))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::settings::Settings;
    use crossterm::event::KeyModifiers;
    use playback::session::Session;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 30;

    #[test]
    fn settings_double_click_saves_a_choice_but_keeps_a_list_draft() {
        let config = Config::default();
        let view = View {
            config: &config,
            config_file: "".as_ref(),
            playback: None,
            details: None,
            clock: Default::default(),
            lyrics: None,
            lyric_state: None,
            rows: None,
            total: None,
            cover: Default::default(),
        };
        let local: std::sync::Arc<dyn provider::Provider> = std::sync::Arc::new(
            library::local::LocalProvider::new(store::open(":memory:".as_ref()).unwrap()),
        );
        let mut ui = Ui::new(
            crate::startup(&config),
            None,
            provider::profiles(&[(local.id(), local)].into()),
        );
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(WIDTH, HEIGHT)).unwrap();
        let now = Instant::now();
        for (category, editor) in [(0, Pane::SettingPick), (1, Pane::SettingList)] {
            ui.overlay = Some(Overlay::Settings(Settings::default()));
            let mut click = |pane, index| {
                term.draw(|frame| {
                    ui.draw(frame, &view, |_, _, _| ());
                })
                .unwrap();
                let at = (0..HEIGHT)
                    .flat_map(|y| (0..WIDTH).map(move |x| Position::new(x, y)))
                    .find(|&at| {
                        ui.targets.at(at).is_some_and(|(_, t)| t == Target::Row(pane, index))
                    })
                    .unwrap();
                let kind = MouseEventKind::Down(MouseButton::Left);
                let event =
                    MouseEvent { kind, column: at.x, row: at.y, modifiers: KeyModifiers::NONE };
                ui.mouse(event, &view, now)
            };
            click(Pane::Categories, category);
            click(Pane::SettingRows, 1);
            click(Pane::SettingRows, 1);
            assert_eq!(click(editor, 1), Outcome::Redraw);
            let result = click(editor, 1);
            if editor == Pane::SettingPick {
                assert_eq!(
                    result,
                    Outcome::Save(Setting::Mode, Setting::Mode.choices()[1].clone())
                );
            } else {
                assert_eq!(result, Outcome::Redraw);
            }
        }
    }

    fn playing(f: &fixture::Fixture) -> (Session, engine::TestOutput, Details) {
        let (e, out) = engine::Engine::with_test_output(44100, |_| {}).unwrap();
        let p = playback::player::Player::new(
            e,
            f.providers.clone(),
            f.runtime.handle().clone(),
            std::sync::Arc::new(|_| {}),
            fastrand::Rng::new(),
        );
        let mut s = Session::restore(p, f.store.handle()).unwrap();
        let tracks = vec![fixture::track(1), fixture::track(1)];
        s.play_search(tracks, 0, playback::Source::Search { name: "s".into() });
        let details = Details {
            info: Some(provider::TrackInfo {
                duration: Some(std::time::Duration::from_secs(60)),
                ..Default::default()
            }),
            ..Default::default()
        };
        (s, out, details)
    }

    use crossterm::event::KeyCode;
    use lyrics::lookup::{ResultSet, State};
    use ratatui::{Terminal, backend::TestBackend, layout::Alignment};
    use std::time::Duration;

    fn phrases() -> ResultSet {
        ResultSet {
            timeline: lyrics::parse(
                "[0:00]a<0:02>b\n[0:03]\n[0:05]1234567890\n[0:09]end",
                Some("[0:00]A"),
            ),
            ..Default::default()
        }
    }

    fn lyric_view<'a>(
        config: &'a Config,
        session: &'a Session,
        details: &'a Details,
        result: &'a ResultSet,
        seconds: u64,
    ) -> View<'a> {
        let timeline = result.timeline.as_ref().unwrap();
        let at = Some(Duration::from_secs(seconds));
        let offset = 100;
        View {
            playback: Some(session.view()),
            clock: playback::player::Clock { at, ..Default::default() },
            details: Some(details),
            lyrics: Some(LyricView { timeline, cursor: timeline.cursor(at, offset), revision: 1 }),
            lyric_state: Some(State { result, prepared: None, offset }),
            ..fixture::empty(config)
        }
    }

    fn draw_words(ui: &mut Ui, view: &View) -> ratatui::buffer::Buffer {
        let mut term = Terminal::new(TestBackend::new(3, 3)).unwrap();
        ui.targets.clear(false);
        term.draw(|frame| {
            ui.words.draw(
                frame,
                frame.area(),
                view,
                Theme::new(5),
                Alignment::Center,
                &mut ui.targets,
            )
        })
        .unwrap()
        .buffer
        .clone()
    }

    fn mouse(kind: MouseEventKind) -> MouseEvent {
        MouseEvent { kind, column: 1, row: 2, modifiers: KeyModifiers::NONE }
    }

    #[test]
    fn lyric_clicks_and_keys_seek_only_to_playable_phrases() {
        let mut f = fixture::Fixture::new(false);
        let (session, _out, details) = playing(&f);
        let result = phrases();
        let view = |at| lyric_view(&f.config, &session, &details, &result, at);
        let v = view(1);
        let hover = Theme::new(5).lyric_hover().add_modifier;
        let click = mouse(MouseEventKind::Down(MouseButton::Left));
        let jump = |ms| {
            Outcome::Run(Command::SeekTo(v.current_item().unwrap(), Duration::from_millis(ms)))
        };
        draw_words(&mut f.ui, &v);
        f.ui.mouse(mouse(MouseEventKind::Moved), &v, f.now);
        let buf = draw_words(&mut f.ui, &v);
        for at in [(0, 1), (1, 1), (1, 2)] {
            assert!(buf[at].modifier.contains(hover));
        }
        assert_ne!(buf[(0, 1)].fg, buf[(1, 1)].fg);
        assert!(!buf[(0, 2)].modifier.contains(hover));
        assert_eq!(f.ui.mouse(click, &v, f.now), jump(0));
        f.ui.mouse(mouse(MouseEventKind::ScrollDown), &v, f.now);
        draw_words(&mut f.ui, &v);
        assert_eq!(f.ui.mouse(click, &v, f.now), jump(4900));
        assert_eq!(f.ui.key(KeyCode::Char(']').into(), &v, f.now), jump(4900));
        assert_eq!(f.ui.key(KeyCode::Char('[').into(), &view(5), f.now), jump(0));
        let mut replaced = view(1);
        replaced.lyrics.as_mut().unwrap().revision += 1;
        assert!(!matches!(f.ui.mouse(click, &replaced, f.now), Outcome::Run(_)));

        for enabled in [false, true] {
            let mut unavailable = view(5);
            unavailable.playback.as_mut().unwrap().enabled = enabled;
            if enabled {
                unavailable.details = None;
            }
            f.ui.mouse(mouse(MouseEventKind::Moved), &unavailable, f.now);
            let buf = draw_words(&mut f.ui, &unavailable);
            assert!(!buf[(1, 2)].modifier.contains(hover));
            assert_eq!(f.ui.mouse(click, &unavailable, f.now), Outcome::Ignored);
            for key in ['[', ']'] {
                assert_eq!(
                    f.ui.key(KeyCode::Char(key).into(), &unavailable, f.now),
                    Outcome::Ignored
                );
            }
        }
    }

    #[test]
    fn wheel_browses_long_phrases_in_both_directions_until_hidden() {
        let mut f = fixture::Fixture::new(false);
        let (session, _out, details) = playing(&f);
        let result = phrases();
        let v = lyric_view(&f.config, &session, &details, &result, 1);
        let down = mouse(MouseEventKind::ScrollDown);
        let up = mouse(MouseEventKind::ScrollUp);
        draw_words(&mut f.ui, &v);
        assert_eq!(f.ui.mouse(up, &v, f.now), Outcome::Redraw, "new hover");
        assert_eq!(f.ui.mouse(up, &v, f.now), Outcome::Ignored);
        for _ in 0..3 {
            f.ui.mouse(down, &v, f.now);
        }
        assert_eq!(draw_words(&mut f.ui, &v)[(0, 1)].symbol(), "e");
        assert_eq!(f.ui.mouse(down, &v, f.now), Outcome::Ignored);
        f.ui.mouse(up, &v, f.now);
        assert_eq!(draw_words(&mut f.ui, &v)[(1, 2)].symbol(), "0");
        f.ui.mouse(up, &v, f.now);
        assert_eq!(draw_words(&mut f.ui, &v)[(0, 0)].symbol(), "1");
        let mut small = Terminal::new(TestBackend::new(8, 4)).unwrap();
        small
            .draw(|frame| {
                f.ui.draw(frame, &v, |_, _, _| {});
            })
            .unwrap();
        assert_eq!(draw_words(&mut f.ui, &v)[(1, 2)].symbol(), "A");
    }

    #[test]
    fn browsing_waits_for_a_seek_even_past_the_idle_deadline() {
        let mut f = fixture::Fixture::new(false);
        let (mut session, _out, details) = playing(&f);
        let result = phrases();
        let mut v = lyric_view(&f.config, &session, &details, &result, 1);
        let down = mouse(MouseEventKind::ScrollDown);
        draw_words(&mut f.ui, &v);
        f.ui.mouse(down, &v, f.now);
        f.now += Duration::from_secs(4);
        f.ui.update(Step::Poll, &v, f.now);
        assert_eq!(draw_words(&mut f.ui, &v)[(1, 2)].symbol(), "A");
        f.ui.mouse(down, &v, f.now);
        v.clock.seeking = true;
        f.now += Duration::from_secs(4);
        f.ui.update(Step::Poll, &v, f.now);
        assert_eq!(draw_words(&mut f.ui, &v)[(0, 0)].symbol(), "1");
        f.ui.mouse(down, &v, f.now);
        session.seek(Duration::from_millis(1100));
        let mut v = lyric_view(&f.config, &session, &details, &result, 1);
        v.clock = session.player().clock();
        f.ui.update(Step::Poll, &v, f.now);
        assert_eq!(draw_words(&mut f.ui, &v)[(1, 2)].symbol(), "A");
    }

    #[test]
    fn seek_release_does_not_cross_duplicate_entries() {
        let mut f = fixture::Fixture::new(false);
        let (mut s, _out, details) = playing(&f);
        let ev = |kind| MouseEvent {
            kind,
            column: 5,
            row: 0,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        f.ui.targets.item = s.player().queue().current_id();
        f.ui.targets.add(Rect::new(0, 0, 11, 1), Target::Seek);
        let mut mouse = |session: &Session, kind| {
            let v = View {
                playback: Some(session.view()),
                details: Some(&details),
                ..fixture::empty(&f.config)
            };
            f.ui.mouse(ev(kind), &v, f.now)
        };
        let before = s.player().queue().current_id();
        mouse(&s, MouseEventKind::Down(MouseButton::Left));
        assert!(matches!(mouse(&s, MouseEventKind::Up(MouseButton::Left)),
            Outcome::Run(Command::SeekTo(item, _)) if Some(item) == before));
        mouse(&s, MouseEventKind::Down(MouseButton::Left));
        s.next();
        assert_ne!(before, s.player().queue().current_id());
        assert_eq!(mouse(&s, MouseEventKind::Up(MouseButton::Left)), Outcome::Redraw);
    }

    #[test]
    fn favorite_click_cannot_follow_a_track_change_before_redraw() {
        let mut f = fixture::Fixture::new(false);
        let player = playback::player::Player::new(
            None,
            f.providers.clone(),
            f.runtime.handle().clone(),
            std::sync::Arc::new(|_| {}),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, f.store.handle()).unwrap();
        session.play_search(
            vec![fixture::track(2)],
            0,
            playback::Source::Search { name: "s".into() },
        );
        let view = View { playback: Some(session.view()), ..fixture::empty(&f.config) };
        let target = Target::Action(Action::Like);
        let click =
            |ui: &mut Ui| ui.click(Rect::default(), target, Position::default(), &view, f.now);
        f.ui.targets.track = Some(fixture::track(1).track);
        assert_eq!(click(&mut f.ui), Outcome::Ignored);
        f.ui.targets.track = view.current_track().cloned();
        assert_eq!(
            click(&mut f.ui),
            Outcome::Run(Command::ToggleFavorite(fixture::track(2).track))
        );
    }
}
