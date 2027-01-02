//! Frame scheduling, input ordering and delivery of background replies.

use std::io::ErrorKind;
use std::path::PathBuf;

use super::*;
use crate::config_watch::ConfigWatch;

/// What the player does without a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifetime {
    /// Ends: its terminal is that of its own process.
    OwnTerminal,
    /// Ends after its last terminal, those of other processes.
    WhileAttached,
    Kept,
}

/// How the player goes on after a restart.
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only a player apart from its terminals restarts")
)]
#[derive(Debug)]
pub struct Restart {
    pub program: PathBuf,
    pub lifetime: Lifetime,
    pub play: bool,
}

/// What the loop leaves to the shutdown.
#[derive(Default)]
pub struct Left {
    /// Terminals still open in the end, which wait to hear of it.
    pub terminals: Vec<Sender<ToTerminal>>,
    pub restart: Option<Restart>,
}

/// How long a terminal may take from its process asking to attach until it opens; the probe
/// alone can take a second.
const ARRIVAL_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the config file has to rest before it is read: a program may still be writing it.
const CONFIG_REST: Duration = Duration::from_millis(200);

/// What the loop works with besides the session and its commands.
pub(super) struct Services<'a> {
    pub lookup: &'a Lookup,
    pub openings: Openings,
    /// Threads to wait for in the end; terminals that open add theirs.
    pub workers: &'a mut Vec<Worker>,
    pub left: &'a mut Left,
    pub lifetime: Lifetime,
    pub watch: Option<ConfigWatch>,
    pub lyrics: Option<(Chain, Handle)>,
    pub artwork: Artwork,
    pub media: Option<&'a mut crate::media::Publisher>,
}

/// Runs until something asks to quit, with any number of terminals showing it, even none.
pub(super) fn event_loop(
    fronts: Vec<Front>,
    (config, config_file): (Config, &Path),
    (tx, rx): (&Sender<AppEvent>, &Receiver<AppEvent>),
    session: &mut Session,
    (library, store, commands): (&Library, &StoreHandle, &mut Commands),
    services: Services,
) -> Result<QuitReason> {
    let mut model = crate::model::Model::default();

    let Services { lookup, openings, workers, left, lifetime, watch, lyrics, artwork, media } =
        services;
    if let Some((chain, runtime)) = lyrics {
        model.lyrics.attach(chain, runtime);
    }

    let mut app = MainLoop {
        fronts,
        config,
        config_file,
        tx,
        session,
        library,
        store,
        commands,
        lookup,
        openings,
        workers,
        left,
        arriving: match lifetime {
            Lifetime::WhileAttached => vec![(None, Instant::now() + ARRIVAL_TIMEOUT)],
            Lifetime::OwnTerminal | Lifetime::Kept => Vec::new(),
        },
        lifetime,
        detach: None,
        watch,
        config_due: None,
        config_error: None,
        artwork,
        media,
        model,
        quit: None,
    };
    let result = app.run(rx);
    app.update(|| ui::Step::Closing, Instant::now());
    for terminal in app.fronts.into_iter().filter_map(|front| front.terminal) {
        let restarts = app.left.restart.is_some();
        let _ = terminal.send(if restarts { ToTerminal::Restarting } else { ToTerminal::Restore });
        app.left.terminals.push(terminal);
    }
    result
}

struct MainLoop<'a> {
    fronts: Vec<Front<'a>>,
    config: Config,
    config_file: &'a Path,
    tx: &'a Sender<AppEvent>,
    session: &'a mut Session,
    library: &'a Library,
    store: &'a StoreHandle,
    commands: &'a mut Commands,
    lookup: &'a Lookup,
    openings: Openings,
    workers: &'a mut Vec<Worker>,
    left: &'a mut Left,
    lifetime: Lifetime,
    /// Terminals that are to attach, and until when each keeps the player from ending without
    /// one. The one it was started for has no id before it asks.
    arriving: Vec<(Option<FrontId>, Instant)>,
    /// The terminal that asked to leave.
    detach: Option<FrontId>,
    watch: Option<ConfigWatch>,
    /// When to read the config file, unless it changes again.
    config_due: Option<Instant>,
    /// What is wrong with the file on disk, which therefore is not in effect.
    config_error: Option<String>,
    artwork: Artwork,
    media: Option<&'a mut crate::media::Publisher>,
    model: crate::model::Model,
    quit: Option<QuitReason>,
}

impl MainLoop<'_> {
    fn run(&mut self, rx: &Receiver<AppEvent>) -> Result<QuitReason> {
        loop {
            self.advance(Instant::now());
            // Backwards, as one that fails is removed.
            for at in (0..self.fronts.len()).rev() {
                if let Err(err) = self.draw(at) {
                    self.update_front(at, ui::Step::Closing, Instant::now());
                    let front = self.fronts.remove(at);
                    self.failed(front.terminal, err)?;
                }
            }
            if let Some(media) = self.media.as_deref() {
                media.pump();
            }
            let now = Instant::now();
            let frames = self.fronts.iter().filter_map(Front::next_frame);
            let wait = frames.map(|at| at.saturating_duration_since(now)).min();
            let event = rx.recv_timeout(wait.unwrap_or(LOOP_TICK).min(LOOP_TICK));
            let now = Instant::now();
            self.session.tick(now);
            if let Some(track) = self.session.take_played() {
                self.commands.record(track);
            }

            match event {
                Ok(event) => self.event(event, now)?,
                Err(RecvTimeoutError::Timeout) => self.tick(now),
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("all event sources stopped"),
            }
            if self.config_due.is_some_and(|due| now >= due) {
                self.config_due = None;
                self.read_config(now);
            }
            if let Some(id) = self.detach.take() {
                self.detach(id, now);
            }
            if self.arriving.iter().any(|(_, until)| now >= *until) {
                self.arriving.retain(|(_, until)| now < *until);
                self.end_if_alone();
            }
            if let Some(reason) = self.quit.take() {
                return Ok(reason);
            }
        }
    }

    fn draw(&mut self, at: usize) -> Result<()> {
        let now = Instant::now();
        let clock = (self.model.clock.at.map(|at| at.as_secs()), self.session.player().buffering());
        let front = &mut self.fronts[at];
        let view = self.model.view(&self.config, self.config_file, self.session, &front.cover);
        if !front.due(&view, clock, now) {
            return Ok(());
        }
        self.update_front(at, ui::Step::BeforeDraw, now);
        let front = &mut self.fronts[at];
        let view = self.model.view(&self.config, self.config_file, self.session, &front.cover);
        if front.draw(&view, clock, now, self.config.ui.frame_rate)? {
            self.update_front(at, ui::Step::Drawn, now);
        }
        Ok(())
    }

    /// Something every terminal shows changed.
    fn redraw(&mut self) {
        for front in &mut self.fronts {
            front.dirty = true;
        }
    }

    fn advance(&mut self, now: Instant) {
        self.commands.dispatch(self.session, self.store, self.tx, now);
        if self.model.snapshots_changed(self.store.snapshot_revision()) {
            self.playlists_changed();
            self.redraw();
        }
        let mut changed = self.model.rows.retry_due(now);
        self.model.lyrics.configure(&self.config.lyrics);
        let side = self.fronts.iter().filter_map(|front| front.cover.side()).max();
        self.model.refresh(self.session, self.lookup, &mut self.artwork, side, self.tx, now);
        for front in &mut self.fronts {
            front.cover.follow(self.artwork.arts());
        }
        self.model.clock = self.session.player().clock();
        if let Some(media) = self.media.as_deref_mut() {
            media.set_presence(self.config.playback.discord_status);
            media.update(
                self.session,
                self.model.details(self.session),
                self.model.clock.at,
                self.artwork.location(),
            );
        }
        changed |= self.model.lyrics.tick(self.model.clock.at, self.commands);
        if changed {
            self.redraw();
        }

        self.update(|| ui::Step::Poll, now);
    }

    fn playlists_changed(&mut self) {
        for front in &mut self.fronts {
            front.ui.playlists_changed();
        }
    }

    fn tick(&mut self, now: Instant) {
        self.update(|| ui::Step::Input(ui::Input::Tick), now);
    }

    fn update(&mut self, step: impl Fn() -> ui::Step, now: Instant) {
        for at in 0..self.fronts.len() {
            self.update_front(at, step(), now);
        }
    }

    fn update_front(&mut self, at: usize, step: ui::Step, now: Instant) {
        let front = &mut self.fronts[at];
        let view = self.model.view(&self.config, self.config_file, self.session, &front.cover);
        for effect in front.ui.update(step, &view, now) {
            match effect {
                ui::Effect::Query(q) => self.fronts[at].queries.request(q),
                ui::Effect::Rows(rows) => {
                    self.model.request_rows(self.session, self.lookup, rows, now)
                }
                ui::Effect::Input(outcome) => self.apply(at, outcome, now),
            }
        }
    }

    fn run_command(&mut self, from: Option<FrontId>, command: ui::action::Command) {
        if let Some(id) = self.commands.run(from, command, self.session, self.library) {
            for front in &mut self.fronts {
                front.ui.edit_started(id);
            }
        }
        self.redraw();
    }

    /// Carries out what an input of the terminal `at` asked for.
    fn apply(&mut self, at: usize, outcome: Outcome, now: Instant) {
        let front = &mut self.fronts[at];
        match outcome {
            Outcome::Ignored => return,
            Outcome::Redraw => {}
            Outcome::Repaint => front.repaint = true,
            Outcome::ReloadLyrics => self.model.lyrics.reload(),
            Outcome::ListDevices => front.list_devices(),
            Outcome::Save(setting, value) => {
                match crate::settings::save(
                    &mut self.config,
                    self.config_file,
                    setting,
                    value,
                    self.library,
                    self.session,
                ) {
                    Ok(changed) => {
                        front.ui.setting_saved(setting, changed, now);
                        // The first save may have made the directory.
                        if let Some(watch) = &mut self.watch {
                            watch.follow();
                        }
                    }
                    Err(err) => {
                        tracing::error!("cannot save {}: {err:#}", setting.name());
                        front.ui.notify(ui::strings::SAVE_FAILED.into(), Tone::Attention, now);
                    }
                }
                return self.redraw();
            }
            Outcome::Quit => self.quit = Some(QuitReason::Key),
            Outcome::Detach => self.detach = Some(front.id),
            Outcome::Run(command) => {
                let from = front.id;
                return self.run_command(Some(from), command);
            }
        }
        self.fronts[at].dirty = true;
    }

    /// Takes over what changed in the config file. In this thread like a save from the settings,
    /// so neither works on what the other is about to replace.
    fn read_config(&mut self, now: Instant) {
        if let Some(watch) = &mut self.watch {
            watch.follow();
        }
        // About to be written: taken as it is, it would clear the library.
        if std::fs::metadata(self.config_file).is_ok_and(|file| file.len() == 0) {
            return;
        }
        let (notice, tone) = match config::load(self.config_file, true, self.config.sections) {
            Ok(loaded) => {
                let repaired = self.config_error.take().is_some();
                let keys = loaded.config.keymap != self.config.keymap;
                let changed = self.config.adopt(loaded.config);
                // Such as after a save from the settings.
                if changed.is_empty() && !keys && !repaired {
                    return;
                }
                let names: Vec<_> = changed.iter().map(|setting| setting.name()).collect();
                tracing::info!(?names, keys, "took over the config file");
                for warning in &loaded.warnings {
                    tracing::warn!("{warning}");
                }
                crate::settings::apply(&changed, &self.config, self.library, self.session);
                (ui::strings::CONFIG_APPLIED, Tone::Plain)
            }
            Err(err) => {
                let missing = |cause: &std::io::Error| cause.kind() == ErrorKind::NotFound;
                if err.downcast_ref().is_some_and(missing) {
                    return;
                }
                let message = format!("{err:#}");
                if self.config_error.as_ref() == Some(&message) {
                    return;
                }
                tracing::warn!("{message}");
                self.config_error = Some(message);
                (ui::strings::CONFIG_INVALID, Tone::Attention)
            }
        };
        for front in &mut self.fronts {
            front.ui.notify(notice.into(), tone, now);
        }
        self.redraw();
    }

    /// Lets go of a terminal that is gone.
    fn closed(&mut self, at: usize, now: Instant) {
        self.update_front(at, ui::Step::Closing, now);
        self.fronts.remove(at);
        // Also with another arriving, which may never open.
        let last = self.fronts.is_empty();
        if last && self.lifetime == Lifetime::WhileAttached && self.config.background.keep_on_close
        {
            self.lifetime = Lifetime::Kept;
        }
        self.end_if_alone();
    }

    fn arrived(&mut self, id: FrontId) {
        self.arriving.retain(|(arriving, _)| *arriving != Some(id));
    }

    fn alone(&self) -> bool {
        self.fronts.is_empty() && self.arriving.is_empty()
    }

    fn end_if_alone(&mut self) {
        if self.alone() && self.lifetime != Lifetime::Kept {
            self.quit = Some(QuitReason::TerminalClosed);
        }
    }

    fn can_detach(&self) -> bool {
        self.lifetime != Lifetime::OwnTerminal
    }

    /// Hands a terminal back to its shell and goes on without it.
    fn detach(&mut self, id: FrontId, now: Instant) {
        let Some(at) = self.fronts.iter().position(|front| front.id == id) else { return };
        if !self.can_detach() {
            let refusal = ui::strings::CANNOT_DETACH.into();
            self.fronts[at].ui.notify(refusal, Tone::Attention, now);
            self.fronts[at].dirty = true;
            return;
        }
        self.lifetime = Lifetime::Kept;
        self.update_front(at, ui::Step::Closing, now);
        if let Some(terminal) = self.fronts.remove(at).terminal {
            let _ = terminal.send(ToTerminal::Done(None));
        }
    }

    #[cfg(unix)]
    fn asked(&mut self, asked: Asked, now: Instant) -> Reply {
        match asked {
            Asked::Attach { id, regardless, play } => {
                let settings = self.openings.outdated(&self.config);
                // Without an output at the start there is no engine. There may be one by now,
                // unless the player only just started, for this terminal.
                let new = self.lifetime == Lifetime::WhileAttached && self.fronts.is_empty();
                let silent = !new && self.session.player().engine().is_none();
                if !regardless && (settings || silent) {
                    tracing::info!(settings, silent, "a restart would help");
                    return Reply::Outdated;
                }
                self.arriving.retain(|(id, _)| id.is_some());
                self.arriving.push((Some(id), now + ARRIVAL_TIMEOUT));
                if play {
                    self.play();
                }
            }
            Asked::Restart { program } => {
                let play = self.session.player().is_running();
                self.left.restart = Some(Restart { program, lifetime: self.lifetime, play });
                self.quit = Some(QuitReason::Restart);
            }
            Asked::Gone(id) => {
                self.arrived(id);
                self.end_if_alone();
            }
            Asked::Keep { play } => {
                self.lifetime = Lifetime::Kept;
                if play {
                    self.play();
                }
            }
        }
        Reply::Agreed
    }

    #[cfg(unix)]
    fn play(&mut self) {
        self.session.play();
        self.redraw();
    }

    /// Lets go of a terminal that cannot be shown to, which ends the app only with the last one.
    fn failed(&mut self, terminal: Option<Sender<ToTerminal>>, err: anyhow::Error) -> Result<()> {
        if self.alone() && self.lifetime != Lifetime::Kept {
            self.left.terminals.extend(terminal);
            return Err(err);
        }
        tracing::error!("cannot show the app in a terminal: {err:#}");
        if let Some(terminal) = terminal {
            let _ = terminal.send(ToTerminal::Done(Some(format!("{err:#}"))));
        }
        Ok(())
    }

    fn stored(&mut self, reply: Result<crate::action::Reply>, now: Instant) {
        let completion = self.commands.complete(reply, self.session, now);
        if let Some(id) = completion.edit_finished {
            for front in &mut self.fronts {
                front.ui.edit_finished(id);
            }
        }
        let from = completion.from;
        match completion.result {
            Ok(effects) => {
                if let Some((track, settings)) = effects.lyrics {
                    self.model.lyrics.saved(track, settings);
                }
                // It closes the dialog that asked, so it is for that terminal alone.
                if let Some(feedback) = effects.feedback
                    && let Some(front) = self.fronts.iter_mut().find(|f| Some(f.id) == from)
                {
                    front.ui.feedback(feedback, now);
                }
                if effects.playlists_changed {
                    self.playlists_changed();
                }
                if let Some(track) = effects.relinked {
                    self.model.lyrics.relinked(&track);
                }
                if effects.details_changed {
                    self.model.invalidate_details();
                }
            }
            Err(err) => {
                tracing::warn!("store command failed: {err:#}");
                let concerned = |f: &&mut Front| from.is_none_or(|from| f.id == from);
                for front in self.fronts.iter_mut().filter(concerned) {
                    front.ui.notify(ui::strings::COMMAND_FAILED.into(), Tone::Attention, now);
                }
            }
        }
        self.redraw();
    }

    fn event(&mut self, event: AppEvent, now: Instant) -> Result<()> {
        if let AppEvent::Front(id, event) = event {
            // Its terminal may have left meanwhile.
            let Some(at) = self.fronts.iter().position(|front| front.id == id) else {
                return Ok(());
            };
            match event {
                FrontEvent::Terminal(ToCore::Input(input)) => {
                    self.update_front(at, ui::Step::Input(input), now);
                }
                FrontEvent::Terminal(ToCore::Closed) => self.closed(at, now),
                event => {
                    self.tick(now);
                    self.fronts[at].receive(event, &self.config, now);
                }
            }
            return Ok(());
        }
        self.tick(now);
        match event {
            AppEvent::Front(..) => unreachable!("handled above"),
            AppEvent::ConfigTouched => self.config_due = Some(now + CONFIG_REST),
            #[cfg(unix)]
            AppEvent::Asked(asked, answer) => {
                let _ = answer.send(self.asked(asked, now));
            }
            AppEvent::Opened(opened) => {
                self.arrived(opened.id);
                let terminal = opened.terminal.clone();
                match self.openings.open(
                    *opened,
                    &self.config,
                    self.session,
                    self.lookup,
                    self.tx,
                    now,
                ) {
                    Ok((mut front, worker)) => {
                        front.ui.set_can_detach(self.can_detach());
                        if self.config_error.is_some() {
                            let notice = ui::strings::CONFIG_INVALID.into();
                            front.ui.notify(notice, Tone::Attention, now);
                        }
                        self.workers.retain(|worker| !worker.ended());
                        self.workers.push(worker);
                        self.fronts.push(front);
                    }
                    Err(err) => self.failed(Some(terminal), err)?,
                }
            }
            AppEvent::Quit(reason) => self.quit = Some(reason),
            AppEvent::Media(request) => {
                tracing::debug!(?request, "media control");
                if let Some(command) =
                    request.command(self.session, self.model.details(self.session))
                {
                    self.run_command(None, command);
                }
            }
            AppEvent::Artwork(reply) => self.artwork.receive(reply),
            AppEvent::NextArtwork(art) => self.artwork.receive_next(art),
            AppEvent::Stored(reply) => self.stored(*reply, now),
            AppEvent::Lyrics(reply) => {
                if self.model.lyrics.receive(*reply) {
                    self.redraw();
                }
            }
            AppEvent::LibraryChanged { catalog, index } => {
                for front in &mut self.fronts {
                    front.ui.set_index(index.clone());
                    front.ui.set_catalog(catalog.clone());
                }
                self.openings.library_changed(index, catalog);
                // Smart playlists follow the library; lost tracks change their marks.
                self.playlists_changed();
                self.model.library_changed();
                self.redraw();
            }
            AppEvent::Details { seq, track, details } => {
                if self.model.details_read(seq, track, details, now) {
                    self.redraw();
                }
            }
            AppEvent::NextDetails { seq, track, details } => {
                self.model.next_details_read(seq, track, details);
            }
            AppEvent::SourceTotal { writes, total } => {
                if self.model.total_read(writes, total, now) {
                    self.redraw();
                }
            }
            AppEvent::Synced(report) => {
                // The roots it found decide what an empty Local page says.
                for front in &mut self.fronts {
                    front.ui.synced(&report, now);
                }
                self.openings.synced(report);
                self.redraw();
            }
            AppEvent::Rows { generation, found, failed } => {
                self.model.rows.insert(generation, found, failed, now);
                self.redraw();
            }
            AppEvent::Player(event) => {
                for notice in self.session.handle(event) {
                    tracing::info!(?notice, "playback");
                    for front in &mut self.fronts {
                        front.ui.playback_notice(&notice, now);
                    }
                }
                self.redraw();
            }
        }
        Ok(())
    }
}
