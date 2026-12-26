//! Frame scheduling, input ordering and delivery of background replies.

use super::*;

/// The tracks' artwork and how the terminal shows it.
type Covers = (Artwork, Cover);

pub(super) fn event_loop(
    // Returns false when it could not draw yet; `AppEvent::Output` follows once it can.
    draw: impl FnMut(&mut Ui, &View, &mut Cover, bool) -> Result<bool>,
    ui: &mut Ui,
    (config, config_file): (Config, &Path),
    (tx, rx): (&Sender<AppEvent>, &Receiver<AppEvent>),
    session: &mut Session,
    (library, store, commands): (&Library, &StoreHandle, &mut Commands),
    (lookup, lyrics, (artwork, cover), media): (
        &Lookup,
        Option<(Chain, Handle)>,
        Covers,
        Option<&mut crate::media::Publisher>,
    ),
) -> Result<QuitReason> {
    let mut model = crate::model::Model::default();

    if let Some((chain, runtime)) = lyrics {
        ui.enable_lyrics(chain.sources.clone());
        model.lyrics.attach(chain, runtime);
    }

    let mut app = MainLoop {
        ui,
        config,
        config_file,
        tx,
        session,
        library,
        store,
        commands,
        lookup,
        artwork,
        cover,
        media,
        model,
        dirty: true,
        repaint: false,
        device_seq: 0,
        listing: false,
        quit: None,
    };
    let result = app.run(rx, draw);
    app.update(ui::Step::Closing, Instant::now());
    result
}

struct MainLoop<'a> {
    ui: &'a mut Ui,
    config: Config,
    config_file: &'a Path,
    tx: &'a Sender<AppEvent>,
    session: &'a mut Session,
    library: &'a Library,
    store: &'a StoreHandle,
    commands: &'a mut Commands,
    lookup: &'a Lookup,
    artwork: Artwork,
    cover: Cover,
    media: Option<&'a mut crate::media::Publisher>,
    model: crate::model::Model,
    dirty: bool,
    repaint: bool,
    device_seq: u64,
    listing: bool,
    quit: Option<QuitReason>,
}
impl MainLoop<'_> {
    fn run(
        &mut self,
        rx: &Receiver<AppEvent>,
        mut draw: impl FnMut(&mut Ui, &View, &mut Cover, bool) -> Result<bool>,
    ) -> Result<QuitReason> {
        let mut next_frame = Instant::now();
        let mut shown = (None, false);
        loop {
            self.advance(Instant::now());
            let now = Instant::now();
            let playback =
                (self.model.position.map(|at| at.as_secs()), self.session.player().buffering());
            let animating = self.ui.animating(&self.model.view(
                &self.config,
                self.config_file,
                self.session,
                &self.cover,
            ));
            self.dirty |= playback != shown || animating && now >= next_frame;
            if self.dirty {
                self.update(ui::Step::BeforeDraw, now);
            }
            let view = self.model.view(&self.config, self.config_file, self.session, &self.cover);
            if self.dirty && draw(self.ui, &view, &mut self.cover, self.repaint)? {
                self.dirty = false;
                self.repaint = false;
                self.update(ui::Step::Drawn, now);
                shown = playback;
                next_frame = now + Duration::from_secs(1) / u32::from(self.config.ui.frame_rate);
            }
            if let Some(media) = self.media.as_deref() {
                media.pump();
            }
            // A frame that is due but held up waits for the terminal, not for its time.
            let wait = if animating && !self.dirty {
                next_frame.saturating_duration_since(Instant::now())
            } else {
                LOOP_TICK
            };
            let event = rx.recv_timeout(wait.min(LOOP_TICK));
            let now = Instant::now();
            self.session.tick(now);
            if let Some(track) = self.session.take_played() {
                self.commands.record(track);
            }

            match event {
                Ok(event) => self.event(event, now)?,
                Err(RecvTimeoutError::Timeout) => {
                    self.update(ui::Step::Input(ui::Input::Tick), now)
                }
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("all event sources stopped"),
            }
            if let Some(reason) = self.quit.take() {
                return Ok(reason);
            }
        }
    }

    fn advance(&mut self, now: Instant) {
        self.commands.dispatch(self.session, self.store, self.tx, now);
        if self.model.snapshots_changed(self.store.snapshot_revision()) {
            self.ui.playlists_changed();
            self.dirty = true;
        }
        self.dirty |= self.model.rows.retry_due(now);
        self.model.lyrics.configure(&self.config.lyrics);
        self.model.refresh(
            self.session,
            self.lookup,
            &mut self.artwork,
            self.cover.side(),
            self.tx,
            now,
        );
        self.cover.follow(self.artwork.arts());
        self.model.position = self.session.player().position();
        if let Some(media) = self.media.as_deref_mut() {
            media.set_presence(self.config.playback.discord_status);
            media.update(
                self.session,
                self.model.details(self.session),
                self.model.position,
                self.artwork.location(),
            );
        }
        self.dirty |= self.model.lyrics.tick(self.model.position, self.commands);

        self.update(ui::Step::Poll, now);
    }

    fn update(&mut self, step: ui::Step, now: Instant) {
        let view = self.model.view(&self.config, self.config_file, self.session, &self.cover);
        for effect in self.ui.update(step, &view, now) {
            match effect {
                ui::Effect::Query(q) => self.lookup.request(q),
                ui::Effect::Rows(rows) => {
                    self.model.request_rows(self.session, self.lookup, rows, now)
                }
                ui::Effect::Input(outcome) => self.apply(outcome, now),
            }
        }
    }

    fn apply(&mut self, outcome: Outcome, now: Instant) {
        match outcome {
            Outcome::ReloadLyrics => self.model.lyrics.reload(),
            Outcome::ListDevices => {
                self.device_seq += 1;
                if !self.listing {
                    self.listing = true;
                    self.lookup.devices(self.device_seq);
                }
            }
            Outcome::Save(setting, value) => match crate::settings::save(
                &mut self.config,
                self.config_file,
                setting,
                value,
                self.library,
                self.session,
            ) {
                Ok(changed) => self.ui.setting_saved(setting, changed, now),
                Err(err) => {
                    tracing::error!("cannot save {}: {err:#}", setting.name());
                    self.ui.notify(ui::strings::SAVE_FAILED.into(), Tone::Attention, now);
                }
            },
            Outcome::Repaint => self.repaint = true,
            Outcome::Quit => self.quit = Some(QuitReason::Key),
            Outcome::Redraw => {}
            Outcome::Run(command) => {
                if let Some(id) = self.commands.run(command, self.session, self.library) {
                    self.ui.edit_started(id);
                }
            }
            Outcome::Ignored => return,
        }
        self.dirty = true;
    }

    fn stored(&mut self, reply: Result<crate::action::Reply>, now: Instant) {
        let completion = self.commands.complete(reply, self.session, now);
        if let Some(id) = completion.edit_finished {
            self.ui.edit_finished(id);
        }
        match completion.result {
            Ok(effects) => {
                if let Some((track, settings)) = effects.lyrics {
                    self.model.lyrics.saved(track, settings);
                }
                if let Some(feedback) = effects.feedback {
                    self.ui.feedback(feedback, now);
                }
                if effects.playlists_changed {
                    self.ui.playlists_changed();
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
                self.ui.notify(ui::strings::COMMAND_FAILED.to_owned(), Tone::Attention, now);
            }
        }
        self.dirty = true;
    }

    fn event(&mut self, event: AppEvent, now: Instant) -> Result<()> {
        if !matches!(event, AppEvent::Input(_)) {
            self.update(ui::Step::Input(ui::Input::Tick), now);
        }
        match event {
            AppEvent::Input(input) => self.update(ui::Step::Input(input), now),
            AppEvent::Quit(reason) => self.quit = Some(reason),
            AppEvent::Media(request) => {
                if let Some(command) =
                    request.command(self.session, self.model.details(self.session))
                {
                    self.apply(Outcome::Run(command), now);
                }
            }
            // What it waits for is still to be drawn.
            AppEvent::Output(Ok(())) => {}
            AppEvent::Output(Err(err)) => return Err(err.into()),
            AppEvent::Resize => {
                if let Some(cell) = self.cover.resized() {
                    self.ui.set_cell(ui::CellSize::new(cell.width, cell.height));
                }
                self.repaint = true;
                self.dirty = true;
            }
            AppEvent::Artwork(reply) => self.artwork.receive(reply),
            AppEvent::NextArtwork(art) => self.artwork.receive_next(art),
            AppEvent::Cover(reply) => self.dirty |= self.cover.receive(reply),
            AppEvent::NextCover(ready) => self.cover.receive_next(ready),
            AppEvent::Stored(reply) => self.stored(*reply, now),
            AppEvent::Devices(seq, devices) => {
                if seq == self.device_seq {
                    self.listing = false;
                    self.ui.devices(&self.config, devices);
                    self.dirty = true;
                } else if self.ui.waiting_for_devices() {
                    self.lookup.devices(self.device_seq);
                } else {
                    self.listing = false;
                }
            }
            AppEvent::Lyrics(reply) => {
                self.dirty |= self.model.lyrics.receive(*reply);
            }
            AppEvent::Searched(reply) => {
                self.ui.searched(reply, now);
                self.dirty = true;
            }
            AppEvent::LibraryChanged { catalog, index } => {
                self.ui.set_index(index);
                self.ui.set_catalog(catalog);
                // Smart playlists follow the library; lost tracks change their marks.
                self.ui.playlists_changed();
                self.model.library_changed();
                self.dirty = true;
            }
            AppEvent::Details { seq, track, details } => {
                self.dirty |= self.model.details_read(seq, track, details, now)
            }
            AppEvent::NextDetails { seq, track, details } => {
                self.model.next_details_read(seq, track, details);
            }
            AppEvent::SourceTotal { writes, total } => {
                self.dirty |= self.model.total_read(writes, total, now)
            }
            AppEvent::Synced(report) => {
                // The roots it found decide what an empty Local page says.
                self.ui.synced(&report, now);
                self.dirty = true;
            }
            AppEvent::Filtered { seq, filtered } => {
                self.ui.filtered(seq, filtered);
                self.dirty = true;
            }
            AppEvent::Playlists { seq, summaries } => {
                self.ui.playlists_listed(seq, summaries, now);
                self.dirty = true;
            }
            AppEvent::Entries { seq, id, read } => {
                self.ui.entries_read(seq, id, read, now);
                self.dirty = true;
            }
            AppEvent::Candidates { request, found } => {
                self.ui.candidates(request, found);
                self.dirty = true;
            }
            AppEvent::Rows { generation, found, failed } => {
                self.model.rows.insert(generation, found, failed, now);
                self.dirty = true;
            }
            AppEvent::Player(event) => {
                for notice in self.session.handle(event) {
                    tracing::info!(?notice, "playback");
                    self.ui.playback_notice(&notice, now);
                }
                self.dirty = true;
            }
        }
        Ok(())
    }
}
