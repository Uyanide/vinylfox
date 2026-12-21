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
    theme::{GAP, SPACING, Theme},
};
use lyrics::lookup::{self, Chain, Source, Status};
use provider::{LyricAnswer, LyricCandidate, TrackInfo, TrackRef};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
};
use std::sync::mpsc;
use store::lyrics::{Choice, Edit, Pin};
use tokio::{runtime::Handle, task::JoinHandle};

const PREVIEW_WIDTH: u16 = 60;

#[derive(Clone, Copy, PartialEq)]
enum Switch {
    Restore,
    Hide,
}

fn switches(view: &View) -> &'static [Switch] {
    use Switch::*;
    match view.lyric_state {
        Some(state) if state.result.status != Status::Preparing => match state.choice() {
            None => &[Hide],
            Some(Choice::Hidden) => &[Restore],
            Some(Choice::Pinned(_)) => &[Restore, Hide],
        },
        _ => &[],
    }
}

/// One selectable row: the switches first, then each group's candidates.
enum Entry<'a> {
    Switch(Switch),
    Candidate(&'a Source, &'a Row),
}

impl<'a> Entry<'a> {
    fn label(&self) -> &'a str {
        match self {
            Self::Switch(Switch::Restore) => s::RESTORE,
            Self::Switch(Switch::Hide) => s::HIDE,
            Self::Candidate(_, row) => &row.label,
        }
    }
}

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
                self.rows.is_empty().then_some(s::NO_MATCH)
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

fn documents(name: &str, answer: LyricAnswer) -> Vec<Row> {
    let LyricAnswer::Documents(docs) = answer else { return Vec::new() };
    docs.into_iter()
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
        .collect()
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
    query: Option<String>,
    online: bool,
    note: Option<&'static str>,
    fetching: Option<Task<Option<Pin>>>,
    switches: &'static [Switch],
}

impl Picker {
    pub fn new(track: TrackRef, chain: Chain, runtime: Handle, view: &View) -> Self {
        let services = chain
            .sources
            .iter()
            .filter(|s| s.can_search(view.config.lyrics.online))
            .cloned()
            .collect();
        Self {
            track,
            chain,
            runtime,
            online: view.config.lyrics.online,
            services,
            service: 0,
            groups: vec![],
            list: List::default(),
            input: Input::default(),
            editing: false,
            started: false,
            query: None,
            fetching: None,
            note: None,
            switches: switches(view),
        }
    }

    fn automatic(&mut self, info: &TrackInfo) {
        self.started = true;
        self.groups.clear();
        self.list = List::default();
        self.query = None;
        for step in self.chain.steps(&self.track, info) {
            if !step.access.allowed(self.online) {
                continue;
            }
            let (source, own) = (step.source.clone(), step.own);
            let (id, info) = (self.track.id.clone(), info.clone());
            let task = Task::new(&self.runtime, async move {
                if own {
                    return Ok(documents(source.name(), source.own(&id).await?));
                }
                let Some(search) = source.search() else { return Ok(Vec::new()) };
                Ok(candidates(&source, source.for_account(search.lookup(&info)).await?))
            });
            self.groups.push(Group::new(step.source.clone(), task));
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
        self.query = Some(query.clone());
        let s = source.clone();
        let task = Task::new(&self.runtime, async move {
            let list = s.for_account(s.search().unwrap().search(&query)).await?;
            Ok(candidates(&s, list))
        });
        self.groups = vec![Group::new(source, task)];
        self.list = List::default();
    }

    fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        let switches = self.switches.iter().map(|&switch| Entry::Switch(switch));
        let rows = self
            .groups
            .iter()
            .flat_map(|g| g.rows.iter().map(move |row| Entry::Candidate(&g.source, row)));
        switches.chain(rows)
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if self.editing {
            self.input.paste(text);
        }
        self.editing
    }

    pub fn key(&mut self, key: Key, keys: &Keymap) -> Outcome {
        if key.code() == crossterm::event::KeyCode::Esc && !self.editing {
            return Outcome::Close;
        }
        if self.editing {
            if key == input::fixed_key(config::keys::SOURCE_KEY) {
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
        keys.action(Scope::LyricsOverlay, key)
            .or_else(|| keys.action(Scope::List, key))
            .map_or(Outcome::Ignored, |a| self.act(a))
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
            Action::LyricsSearch if self.services.is_empty() && !self.online => {
                self.note = Some(s::OFFLINE)
            }
            Action::LyricsSearch if self.services.is_empty() => self.note = Some(s::NO_SEARCH),
            Action::LyricsSearch => self.editing = true,
            Action::LyricsSource if self.services.len() > 1 => {
                self.service = (self.service + 1) % self.services.len();
                self.editing = true;
            }
            Action::LyricsReload if self.switches.is_empty() => return Outcome::Ignored,
            Action::LyricsReload if self.switches.contains(&Switch::Restore) => {
                self.note = Some(s::PINNED)
            }
            Action::LyricsReload => return Outcome::ReloadLyrics,
            Action::Confirm if !self.editing => {
                let (source, row) = match self.entries().nth(self.list.selected()) {
                    None => return Outcome::Ignored,
                    Some(Entry::Switch(switch)) => {
                        let pin = match switch {
                            Switch::Restore => None,
                            Switch::Hide => Some(Choice::Hidden),
                        };
                        return Outcome::Run(Command::Lyrics(
                            self.track.clone(),
                            Edit::Choose(pin),
                        ));
                    }
                    Some(Entry::Candidate(source, row)) => (source, row),
                };
                if row.candidate.inline.is_none() && !source.can_search(self.online) {
                    self.note = Some(s::OFFLINE);
                    return Outcome::Redraw;
                }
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
                let count = self.entries().count();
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
        let Some(state) = view.lyric_state else { return Outcome::Close };
        let info = state.prepared.map(|p| &p.info);
        let next = switches(view);
        let mut dirty = self.switches != next;
        if dirty {
            self.switches = next;
            self.list = List::default();
        }
        if !self.started
            && let Some(info) = info.filter(|_| state.result.status != Status::Preparing)
        {
            if self.input.text().is_empty() && !self.editing {
                self.input.paste(&s::seed(info));
            }
            self.automatic(info);
            dirty = true;
        }
        let mut first = self.switches.len();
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
        let Some(state) = view.lyric_state else { return };
        let result = state.result;
        let mut hints = Vec::new();
        if self.editing {
            hints.push(Hint::new(input::fixed_key(input::SUBMIT_KEY), strings::SUBMIT_SEARCH));
            if self.services.len() > 1 {
                hints.push(Hint::new(
                    input::fixed_key(config::keys::SOURCE_KEY),
                    strings::action(Action::LyricsSource),
                ));
            }
        } else {
            if self.fetching.is_none() {
                if !self.switches.is_empty() {
                    let confirm =
                        if self.list.selected() < self.switches.len() { s::ASSIGN } else { s::PIN };
                    hints.extend(Hint::of(keys, Action::Confirm, confirm));
                }
                if !self.services.is_empty() {
                    hints.extend(Hint::of(keys, Action::LyricsSearch, strings::SUBMIT_SEARCH));
                    if self.services.len() > 1 {
                        hints.extend(Hint::of(
                            keys,
                            Action::LyricsSource,
                            strings::action(Action::LyricsSource),
                        ));
                    }
                }
                if self.switches == [Switch::Hide] {
                    let reload =
                        if self.online { strings::action(Action::LyricsReload) } else { s::CLEAR };
                    hints.extend(Hint::of(keys, Action::LyricsReload, reload));
                }
            }
        }
        let fallback = TrackInfo::default();
        let info = view
            .details
            .and_then(|d| d.info.as_ref())
            .or(state.prepared.map(|p| &p.info))
            .unwrap_or(&fallback);
        let name = self
            .chain
            .sources
            .iter()
            .find(|s| Some(s.id()) == result.source.as_deref())
            .map(Source::name);
        let track = s::track(info);
        let status = s::status(state, name);
        let candidates: usize = self.groups.iter().map(|group| group.rows.len()).sum();
        let header = match &self.query {
            Some(query) => Line::from(Span::styled(s::query(query), theme.heading())),
            None => Line::from(vec![
                Span::styled(s::LOOKUP, theme.heading()),
                Span::raw(" ".repeat(GAP.into())),
                Span::styled(candidates.to_string(), theme.detail()),
            ]),
        };
        let notes = self.notes(result.status);
        let search = self.editing.then(|| s::search(self.services[self.service].name()));
        let mut width = text::width(&track);
        for (label, value) in &status {
            width = width.max(text::width(label) + usize::from(GAP) + text::width(value));
        }
        let gap = if self.switches.is_empty() { 0 } else { SPACING };
        let count = self.switches.len() + candidates;
        let rows = if let Some(search) = &search {
            width = width.max(text::width(search));
            2
        } else if self.fetching.is_some() {
            width = width.max(text::width(s::FETCH));
            1
        } else {
            for entry in self.entries() {
                width = width.max(text::width(entry.label()));
            }
            width = width.max(header.width());
            for note in self.note.into_iter().chain(notes.iter().map(String::as_str)) {
                width = width.max(text::width(note));
            }
            count + usize::from(gap) + 1 + notes.len() + usize::from(self.note.is_some())
        };
        let leave = if self.editing { strings::CANCEL } else { strings::CLOSE };
        let rect = super::content_window(
            area,
            width,
            1 + status.len() + usize::from(SPACING) + rows,
            &hints,
            leave,
        );
        let mut inner = super::hinted_window(
            frame,
            rect,
            strings::action(Action::Lyrics),
            hints.into_iter(),
            leave,
            theme,
            targets,
        );
        let width = inner.width;
        let mut line = |content: Line| {
            if inner.height > 0 {
                frame.render_widget(content, Rect { height: 1, ..inner });
                inner.y += 1;
                inner.height -= 1;
            }
        };
        line(Line::styled(text::fit(&track, width), theme.title()));
        for (label, value) in status {
            let room = width.saturating_sub(text::width(label) as u16 + GAP);
            line(Line::from(vec![
                Span::styled(label, theme.text()),
                Span::raw(" ".repeat(GAP.into())),
                Span::styled(text::fit(&value, room), theme.setting_value()),
            ]));
        }
        for _ in 0..SPACING {
            line(Line::default());
        }
        if let Some(search) = search {
            line(Line::styled(search, theme.heading()));
            self.input.draw(frame, inner, strings::QUERY_PROMPT, true, theme, targets);
            return;
        }
        if self.fetching.is_some() {
            line(Line::styled(s::FETCH, theme.detail()));
            return;
        }
        if let Some(note) = self.note {
            line(Line::styled(note, theme.text()));
        }
        targets.add(inner, Target::Pane(Pane::Lyrics));
        let range = self.list.window(count, usize::from(inner.height.saturating_sub(1 + gap)));
        let labels: Vec<&str> = self.entries().map(|e| e.label()).collect();
        let switches = self.switches.len();
        let mut row = |area: Rect, at: usize, label: &str| {
            targets.add(area, Target::Row(Pane::Lyrics, at));
            let style = if at == self.list.selected() { theme.selected() } else { theme.text() };
            frame.render_widget(Line::styled(text::fit(label, area.width), style), area);
        };
        let mut y = inner.y;
        for at in range.clone().take_while(|&i| i < switches) {
            row(Rect { y, height: 1, ..inner }, at, labels[at]);
            y += 1;
        }
        if y != inner.y {
            y += SPACING;
        }
        let header_area = Rect { y, height: 1, ..inner };
        y += 1;
        for at in range.filter(|&i| i >= switches) {
            row(Rect { y, height: 1, ..inner }, at, labels[at]);
            y += 1;
        }
        frame.render_widget(Line::from(text::fit_spans(header.spans, inner.width)), header_area);
        for (y, note) in (y..inner.bottom()).zip(notes) {
            frame.render_widget(
                Line::styled(text::fit(&note, inner.width), theme.detail()),
                Rect { y, height: 1, ..inner },
            );
        }
    }

    fn notes(&self, status: Status) -> Vec<String> {
        let suggest = self.query.is_none()
            && !self.groups.is_empty()
            && self.groups.iter().all(|g| g.note == Some(s::NO_MATCH))
            && matches!(status, Status::Missing | Status::Offline);
        if suggest {
            let tip = if !self.services.is_empty() {
                s::TRY_SEARCH
            } else if self.groups.iter().any(|g| g.source.id() == store::LOCAL_PROVIDER) {
                s::TRY_LOCAL
            } else {
                s::NO_MATCH
            };
            return vec![tip.to_owned()];
        }
        let notes =
            self.groups.iter().filter_map(|g| g.note.map(|n| s::service(g.source.name(), n)));
        let empty = (self.started && self.groups.is_empty()).then(|| s::NO_SOURCES.to_owned());
        notes.chain(empty).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn view<'a>(config: &'a config::Config, result: &'a lookup::ResultSet) -> View<'a> {
        View {
            config,
            config_file: "".as_ref(),
            session: None,
            details: None,
            position: None,
            lyrics: None,
            lyric_state: Some(lookup::State { result, prepared: None, offset: 0 }),
            rows: None,
            total: None,
            cover: Default::default(),
        }
    }

    #[tokio::test]
    async fn printable_source_binding_only_switches_outside_the_query() {
        let store = store::Store::spawn(store::open(":memory:".as_ref()).unwrap()).unwrap();
        let config = config::Config::default();
        let result = lookup::ResultSet::default();
        let view = view(&config, &result);
        let track = TrackRef { provider: "local".into(), id: "1".into() };
        let mut picker =
            Picker::new(track, Chain::new(store.handle(), vec![]), Handle::current(), &view);
        let source = Source::Audio(std::sync::Arc::new(library::local::LocalProvider::new(
            store::open(":memory:".as_ref()).unwrap(),
        )));
        picker.services = vec![source.clone(), source];
        let bindings = toml::from_str("[lyrics]\nswitch_source='z'").unwrap();
        let keys = Keymap::build(&bindings).unwrap();
        let z = input::fixed_key("z");
        picker.key(z, &keys);
        assert!(picker.editing && picker.service == 1);
        picker.key(z, &keys);
        assert_eq!(picker.input.text(), "z");
        assert_eq!(picker.service, 1);
        picker.key(input::fixed_key(config::keys::SOURCE_KEY), &keys);
        assert_eq!(picker.service, 0);
    }

    #[tokio::test]
    async fn picker_fits_hints_and_wide_candidates_then_scrolls_inside_the_page() {
        let store = store::Store::spawn(store::open(":memory:".as_ref()).unwrap()).unwrap();
        let result = lookup::ResultSet { status: Status::Missing, ..Default::default() };
        let config = config::Config::default();
        let view = view(&config, &result);
        let track = TrackRef { provider: "local".into(), id: "1".into() };
        let mut picker =
            Picker::new(track, Chain::new(store.handle(), vec![]), Handle::current(), &view);
        let mut term = Terminal::new(TestBackend::new(200, 50)).unwrap();
        let mut draw = |picker: &mut Picker, area| {
            let mut targets = Targets::default();
            term.draw(|frame| picker.draw(frame, area, &view, Theme::new(4), &mut targets))
                .unwrap();
            targets
        };
        let page = Rect::new(30, 0, 170, 50);
        let initial = draw(&mut picker, page);
        let short = initial.windows()[0];
        let reload = view.config.keymap.keys(Action::LyricsReload)[0];
        assert!((short.x..short.right()).any(|x| {
            initial
                .at((x, short.bottom() - 1).into())
                .is_some_and(|(_, target)| target == Target::Hint(None, reload))
        }));
        let source = Source::Audio(std::sync::Arc::new(library::local::LocalProvider::new(
            store::open(":memory:".as_ref()).unwrap(),
        )));
        let row = || Row {
            label: "歌".repeat(40),
            candidate: LyricCandidate {
                id: "1".into(),
                info: TrackInfo::default(),
                matched: false,
                inline: None,
            },
        };
        picker.groups.push(Group { source, task: None, rows: vec![row()], note: None });
        let wide = draw(&mut picker, page).windows()[0];
        assert!(short.width < wide.width);
        assert_eq!(wide.width, 80 + 2 * (1 + crate::views::theme::CONTENT_INSET));
        assert_eq!(wide.x, page.x + (page.width - wide.width) / 2);
        assert_eq!(wide.y, (page.height - wide.height) / 2);
        assert_eq!(wide.height, short.height + 1);
        picker.groups[0].rows.extend((0..20).map(|_| row()));
        picker.list.select(21);
        let small = Rect::new(30, 0, 64, 16);
        let targets = draw(&mut picker, small);
        let buf = term.backend().buffer();
        assert!((small.y..small.bottom()).any(|y| {
            let row: String = (small.x..small.right()).map(|x| buf[(x, y)].symbol()).collect();
            row.split_whitespace().collect::<String>().contains("候选歌词21")
        }));
        let bounds = small.inner(super::super::OVERLAY_MARGIN);
        assert_eq!(targets.windows(), &[bounds]);
        assert!((bounds.y..bounds.bottom()).any(|y| {
            targets
                .at((bounds.x + 4, y).into())
                .is_some_and(|(_, target)| target == Target::Row(Pane::Lyrics, 21))
        }));
    }
}
