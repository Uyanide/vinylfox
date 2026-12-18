use super::Outcome;
use crate::action::Command;
use crate::views::{
    View,
    chrome::Hint,
    input::{self, Input},
    key::Key,
    keys::{Action, Keymap, Scope},
    list::List,
    mouse::{Pane, Target, Targets},
    strings::{self, lyrics as s},
    text,
    theme::Theme,
};
use lyrics::lookup::{self, Chain, Source, Status};
use provider::{LyricAnswer, LyricCandidate, TrackInfo, TrackRef};
use ratatui::{Frame, layout::Rect, text::Line};
use std::sync::mpsc;
use store::lyrics::{Choice, Edit, Pin};
use tokio::{runtime::Handle, task::JoinHandle};

const PREVIEW_WIDTH: u16 = 60;
const CHOICES: usize = 2;
const HIDE: usize = 1;

// Each operation owns its return channel. Closing the window or replacing
// a query drops the receiver even if a reply is already in flight.
struct Task<T> {
    worker: JoinHandle<()>,
    rx: mpsc::Receiver<T>,
}
impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
impl<T: Send + 'static> Task<T> {
    fn new(runtime: &Handle, future: impl Future<Output = T> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = runtime.spawn(async move {
            let _ = tx.send(future.await);
        });
        Self { worker, rx }
    }
    fn poll(&self) -> Option<Result<T, ()>> {
        match self.rx.try_recv() {
            Ok(value) => Some(Ok(value)),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

struct Row {
    label: String,
    candidate: LyricCandidate,
}

struct Group {
    source: Source,
    task: Option<Task<Result<Vec<Row>, provider::Error>>>,
    rows: Vec<Row>,
    note: Option<&'static str>,
}

impl Group {
    fn new(source: Source, task: Task<Result<Vec<Row>, provider::Error>>) -> Self {
        Self { source, task: Some(task), rows: Vec::new(), note: Some(strings::LOADING) }
    }
    fn receive(&mut self) -> bool {
        let Some(reply) = self.task.as_ref().and_then(Task::poll) else { return false };
        self.task = None;
        self.note = match reply {
            Ok(Ok(rows)) => {
                self.rows = rows;
                self.rows.is_empty().then_some(strings::SEARCH_EMPTY)
            }
            Ok(Err(err)) => {
                tracing::warn!(%err,"lyric candidates unavailable");
                Some(s::FAILED)
            }
            Err(()) => Some(s::FAILED),
        };
        true
    }
}

fn candidates(source: &Source, list: Vec<LyricCandidate>) -> Vec<Row> {
    list.into_iter()
        .filter_map(|candidate| {
            if matches!(candidate.inline, Some(LyricAnswer::Instrumental)) {
                return None;
            }
            if let Some(LyricAnswer::Documents(docs)) = &candidate.inline
                && !docs.iter().any(|d| lyrics::timeline(d).is_some())
            {
                return None;
            }
            Some(Row { label: s::label(source.name(), &candidate.info), candidate })
        })
        .collect()
}

pub struct Picker {
    track: TrackRef,
    chain: Chain,
    runtime: Handle,
    services: Vec<Source>,
    service: usize,
    groups: Vec<Group>,
    list: List,
    input: Input,
    editing: bool,
    started: bool,
    online: bool,
    note: Option<&'static str>,
    fetching: Option<Task<Option<Pin>>>,
    pinned: bool,
}

impl Picker {
    pub fn new(track: TrackRef, chain: Chain, runtime: Handle, online: bool) -> Self {
        let services = chain.sources.iter().filter(|s| s.search().is_some()).cloned().collect();
        Self {
            track,
            chain,
            runtime,
            online,
            services,
            service: 0,
            groups: vec![],
            list: List::default(),
            input: Input::default(),
            editing: false,
            started: false,
            fetching: None,
            note: None,
            pinned: false,
        }
    }

    fn automatic(&mut self, info: &TrackInfo) {
        self.started = true;
        self.groups.clear();
        self.list = List::default();
        for source in &self.chain.sources {
            if let Source::Audio(p) = source
                && p.id() == self.track.provider
                && p.lyrics().is_some()
                && (self.online || p.id() == store::LOCAL_PROVIDER)
            {
                let (chain, p, id) = (self.chain.clone(), p.clone(), self.track.id.clone());
                let task = Task::new(&self.runtime, async move {
                    let name = p.name();
                    let answer = chain.own(p, id).await?;
                    let LyricAnswer::Documents(docs) = answer else { return Ok(Vec::new()) };
                    Ok(docs
                        .into_iter()
                        .enumerate()
                        .filter_map(|(n, doc)| {
                            let timeline = lyrics::timeline(&doc)?;
                            let preview = timeline.groups().iter().find_map(|g| g.lines.first())?;
                            let label = s::local(name, n + 1, &text::fit(preview, PREVIEW_WIDTH));
                            let candidate = LyricCandidate {
                                id: doc.id.clone(),
                                info: doc.info.clone(),
                                matched: false,
                                inline: Some(LyricAnswer::Documents(vec![doc])),
                            };
                            Some(Row { label, candidate })
                        })
                        .collect())
                });
                self.groups.push(Group::new(source.clone(), task));
            }
        }
        if self.online && lyrics::queryable(info) {
            for source in &self.services {
                let (s, info) = (source.clone(), info.clone());
                let task = Task::new(&self.runtime, async move {
                    let list = s.search().unwrap().lookup(&info).await?;
                    Ok(candidates(&s, list))
                });
                self.groups.push(Group::new(source.clone(), task));
            }
        }
    }

    fn search(&mut self) {
        let query = self.input.text().trim().to_owned();
        if query.is_empty() {
            self.started = false;
            return;
        }
        let Some(source) = self.services.get(self.service).cloned() else { return };
        self.started = true;
        let s = source.clone();
        let task = Task::new(&self.runtime, async move {
            let list = s.search().unwrap().search(&query).await?;
            Ok(candidates(&s, list))
        });
        self.groups = vec![Group::new(source, task)];
        self.list = List::default();
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if self.editing {
            self.input.paste(text);
        }
        self.editing
    }

    pub fn key(&mut self, key: Key, keys: &Keymap) -> Outcome {
        let action = keys.action(Scope::LyricsOverlay, key);
        if key.code() == crossterm::event::KeyCode::Esc && !self.editing {
            return Outcome::Close;
        }
        if self.editing {
            if action == Some(Action::LyricsSource) {
                return self.act(Action::LyricsSource);
            }
            match self.input.key(key) {
                input::Outcome::Leave => self.editing = false,
                input::Outcome::Submit => {
                    self.editing = false;
                    self.search();
                }
                _ => {}
            }
            return Outcome::Redraw;
        }
        action.or_else(|| keys.action(Scope::List, key)).map_or(Outcome::Ignored, |a| self.act(a))
    }

    pub fn point(&mut self, at: Option<usize>) {
        if let Some(at) = at {
            self.list.select(at);
        }
    }

    pub fn act(&mut self, action: Action) -> Outcome {
        if action == Action::LyricsClose {
            return Outcome::Close;
        }
        if self.fetching.is_some() {
            return Outcome::Ignored;
        }
        self.note = None;
        match action {
            Action::LyricsSearch if !self.online => self.note = Some(s::OFFLINE),
            Action::LyricsSearch if self.services.is_empty() => self.note = Some(s::FAILED),
            Action::LyricsSearch => self.editing = true,
            Action::LyricsSource if !self.services.is_empty() => {
                self.service = (self.service + 1) % self.services.len()
            }
            Action::LyricsReload if self.pinned => self.note = Some(s::PINNED),
            Action::LyricsReload => {
                self.groups.clear();
                self.started = false;
                return Outcome::ReloadLyrics;
            }
            Action::Confirm if !self.editing => {
                let at = self.list.selected();
                if at < CHOICES {
                    let pin = (at == HIDE).then_some(Choice::Hidden);
                    return Outcome::Run(Command::Lyrics(self.track.clone(), Edit::Choose(pin)));
                }
                let Some((source, row)) = self
                    .groups
                    .iter()
                    .flat_map(|g| g.rows.iter().map(|r| (&g.source, r)))
                    .nth(at - CHOICES)
                else {
                    return Outcome::Ignored;
                };
                let (source, candidate, label) =
                    (source.clone(), row.candidate.clone(), row.label.clone());
                self.fetching = Some(Task::new(&self.runtime, async move {
                    let answer = lookup::resolve(&source, &candidate)
                        .await
                        .inspect_err(|err| tracing::warn!(%err,"cannot fetch lyrics"))
                        .ok()?;
                    lookup::pin(source.id(), &candidate.id, label, answer)
                        .filter(|p| p.text.is_some())
                }));
            }
            _ => {
                let count = CHOICES + self.groups.iter().map(|g| g.rows.len()).sum::<usize>();
                if !self.list.act(action, count, |_| true) {
                    return Outcome::Ignored;
                }
            }
        }
        Outcome::Redraw
    }

    pub fn poll(&mut self, view: &View) -> Outcome {
        let current = view.session.and_then(|s| s.player().queue().current());
        if current.map(|p| &p.track) != Some(&self.track)
            || self.online != view.config.lyrics.online
        {
            return Outcome::Close;
        }
        let Some((result, _)) = view.lyric_state else { return Outcome::Close };
        self.pinned = result.settings.pin.is_some();
        let mut dirty = false;
        if !self.started && result.status != Status::Preparing {
            if self.input.text().is_empty() && !self.editing {
                self.input.paste(&s::seed(&result.info));
            }
            self.automatic(&result.info);
            dirty = true;
        }
        let mut first = CHOICES;
        for group in &mut self.groups {
            if group.receive() {
                if self.list.selected() >= first {
                    self.list.select(self.list.selected() + group.rows.len());
                }
                dirty = true;
            }
            first += group.rows.len();
        }
        if let Some(reply) = self.fetching.as_ref().and_then(Task::poll) {
            self.fetching = None;
            if let Ok(Some(pin)) = reply {
                return Outcome::Run(Command::Lyrics(
                    self.track.clone(),
                    Edit::Choose(Some(Choice::Pinned(pin))),
                ));
            }
            self.note = Some(s::FAILED);
            dirty = true;
        }
        if dirty { Outcome::Redraw } else { Outcome::Ignored }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        view: &View,
        theme: Theme,
        targets: &mut Targets,
    ) {
        let keys = &view.config.keymap;
        let hints = if self.editing {
            vec![
                Hint::new(input::fixed_key(input::SUBMIT_KEY), strings::SUBMIT_SEARCH),
                Hint::new(input::fixed_key(input::LEAVE_KEY), strings::CANCEL),
            ]
        } else {
            [
                Action::Confirm,
                Action::LyricsSearch,
                Action::LyricsSource,
                Action::LyricsReload,
                Action::LyricsClose,
            ]
            .into_iter()
            .filter_map(|a| Hint::of(keys, a, strings::action(a)))
            .collect()
        };
        let mut inner = super::hinted_window(
            frame,
            area,
            strings::action(Action::Lyrics),
            hints.into_iter(),
            theme,
            targets,
        );
        let Some((result, ms)) = view.lyric_state else { return };
        let name = self
            .chain
            .sources
            .iter()
            .find(|s| Some(s.id()) == result.source.as_deref())
            .map(Source::name);
        let header = s::status(result, ms, name);
        inner = super::top_line(frame, inner, Line::styled(header, theme.text()));
        if self.editing {
            inner =
                super::top_line(frame, inner, self.input.line(s::PROMPT, true, inner.width, theme));
        }
        let mut notes = Vec::new();
        if let Some(note) = self.note {
            notes.push(note.to_owned());
        }
        if self.fetching.is_some() {
            notes.push(strings::LOADING.into());
        }
        if !self.online {
            notes.push(s::OFFLINE.into());
        } else if let Some(service) = self.services.get(self.service) {
            notes.push(service.name().into());
        }
        for g in &self.groups {
            if let Some(note) = g.note {
                notes.push(s::service(g.source.name(), note));
            }
        }
        inner = super::top_line(
            frame,
            inner,
            Line::styled(notes.join(strings::SEPARATOR), theme.detail()),
        );
        let rows: Vec<_> = [s::AUTO, s::HIDE]
            .into_iter()
            .chain(self.groups.iter().flat_map(|g| g.rows.iter().map(|r| r.label.as_str())))
            .collect();
        let range = self.list.window(rows.len(), inner.height.into());
        if !self.editing {
            targets.add(inner, Target::Pane(Pane::Lyrics));
        }
        for (y, at) in (inner.y..inner.bottom()).zip(range) {
            let rect = Rect { y, height: 1, ..inner };
            if !self.editing {
                targets.add(rect, Target::Row(Pane::Lyrics, at));
            }
            let style = if at == self.list.selected() && !self.editing {
                theme.selected()
            } else {
                theme.text()
            };
            frame.render_widget(Line::styled(text::fit(rows[at], inner.width), style), rect);
        }
    }
}
