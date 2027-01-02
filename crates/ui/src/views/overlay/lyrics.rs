mod table;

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
use table::Table;

use lyrics::lookup::{Source, Sources, Status};
use lyrics::picker::{self, Matches, Pending};
use provider::{LyricAnswer, LyricCandidate, TrackInfo, TrackRef};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
};
use std::ops::Range;
use store::lyrics::{Choice, Edit, Pin};

/// Cells of content, fixed so that the edges and columns stay put while sources answer one by
/// one; past this, wide gaps make a row hard to follow.
const WIDTH: u16 = 96;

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

/// One selectable row: the switches first, then the track's own lyrics, then the candidates.
enum Entry<'a> {
    Switch(Switch),
    Candidate(&'a Source, &'a Row),
}

struct Row {
    label: String,
    candidate: LyricCandidate,
}

struct Group {
    source: Source,
    /// Holds the lyrics that come with the track, not matches for it.
    own: bool,
    task: Option<Pending<Matches>>,
    rows: Vec<Row>,
    note: Option<&'static str>,
}

impl Group {
    fn new(source: Source, own: bool, task: Pending<Matches>) -> Self {
        Self { source, own, task: Some(task), rows: Vec::new(), note: Some(strings::LOADING) }
    }
    fn answered(&mut self, reply: Result<Matches, provider::Error>) {
        self.task = None;
        self.note = match reply {
            Ok(matches) => {
                self.rows = match matches {
                    Matches::Own(docs) => documents(self.source.name(), docs),
                    Matches::Candidates(list) => list
                        .into_iter()
                        .map(|candidate| Row {
                            label: s::label(self.source.name(), &candidate.info),
                            candidate,
                        })
                        .collect(),
                };
                self.rows.is_empty().then_some(s::NO_MATCH)
            }
            Err(_) => Some(s::FAILED),
        };
    }
}

fn documents(name: &str, docs: Vec<provider::LyricDocument>) -> Vec<Row> {
    let origins: Vec<_> = docs.iter().map(|doc| doc.origin).collect();
    let same = |among: &[_], origin| among.iter().filter(|&&other| other == origin).count();
    docs.into_iter()
        .enumerate()
        .map(|(at, doc)| {
            let number =
                (same(&origins, doc.origin) > 1).then(|| same(&origins[..=at], doc.origin));
            let label = s::own(name, doc.origin, number);
            let candidate = LyricCandidate {
                id: doc.id.clone(),
                info: doc.info.clone(),
                matched: false,
                inline: Some(LyricAnswer::Documents(vec![doc])),
            };
            Row { label, candidate }
        })
        .collect()
}

/// Which entries each part of the list holds.
struct Sections {
    switches: Range<usize>,
    own: Range<usize>,
    candidates: Range<usize>,
    /// Rows below the candidates that say how their lookups went.
    notes: usize,
}

impl Sections {
    fn count(&self) -> usize {
        self.candidates.end
    }

    /// The candidates' heading shows with any of them, and for the notes below it while there
    /// are none.
    fn table_shown(&self, range: &Range<usize>) -> bool {
        range.end > self.candidates.start
            || self.candidates.is_empty() && self.notes > 0 && range.end == self.count()
    }

    /// Rows that the entries in `range` take with their headings, `spacing` between parts, and
    /// the notes once the range reaches the end.
    fn lines(&self, range: &Range<usize>, spacing: u16) -> usize {
        let switches = range.start < self.switches.end;
        let own = range.start < self.own.end && range.end > self.own.start;
        let table = self.table_shown(range);
        let names = table && !self.candidates.is_empty();
        let parts = [switches, own, table].into_iter().filter(|&shown| shown).count();
        let notes = if range.end == self.count() { self.notes } else { 0 };
        range.len()
            + notes
            + [own, table, names].into_iter().filter(|&shown| shown).count()
            + usize::from(spacing) * parts.saturating_sub(1)
    }

    /// The most entries around the cursor that fit `height` rows with their headings, and the
    /// spacing between parts.
    ///
    /// A list that scrolls gives the spacing up where headings and spacing would take over
    /// half the rows.
    fn window(&self, list: &mut List, height: usize) -> (Range<usize>, u16) {
        let full = self.lines(&(0..self.count()), SPACING);
        let spaced = full <= height || 2 * (full - self.count() - self.notes) <= height;
        let spacing = if spaced { SPACING } else { 0 };
        let fit = |list: &mut List| {
            for entries in (1..=height).rev() {
                let mut tried = list.clone();
                // A margin that grows with the entries can bring a heading back that then
                // does not fit, leaving rows blank.
                let range = tried.window_with_margin(self.count(), entries, 0);
                if self.lines(&range, spacing) <= height || entries == 1 {
                    *list = tried;
                    return range;
                }
            }
            0..0
        };
        // Following the cursor can scroll a heading out, whose rows then take more entries.
        fit(list);
        (fit(list), spacing)
    }
}

pub struct Picker {
    track: TrackRef,
    sources: Sources,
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
    fetching: Option<Pending<Option<Pin>>>,
    switches: &'static [Switch],
}

impl Picker {
    pub fn new(track: TrackRef, sources: Sources, view: &View) -> Self {
        let services = sources
            .list
            .iter()
            .filter(|s| s.can_search(view.config.lyrics.online))
            .cloned()
            .collect();
        Self {
            track,
            sources,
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
        for step in self.sources.steps(&self.track, info) {
            if !step.access.allowed(self.online) {
                continue;
            }
            let task = picker::automatic(step, &self.track.id, info);
            self.groups.push(Group::new(step.source.clone(), step.own, task));
        }
        self.groups.sort_by_key(|group| !group.own);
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
        let task = picker::search(source.clone(), query);
        self.groups = vec![Group::new(source, false, task)];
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
                self.fetching = Some(picker::fetch(source, candidate, label));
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

    pub fn requests(&mut self) -> impl Iterator<Item = picker::Request> {
        self.groups
            .iter_mut()
            .filter_map(|g| g.task.as_mut()?.take_request())
            .chain(self.fetching.as_mut().and_then(Pending::take_request))
    }

    fn answered(&mut self, at: usize, reply: Result<Matches, provider::Error>) {
        let selected = self.list.selected();
        let first =
            self.switches.len() + self.groups[..at].iter().map(|g| g.rows.len()).sum::<usize>();
        let on_entry = (first..self.entries().count()).contains(&selected);
        let group = &mut self.groups[at];
        group.answered(reply);
        if on_entry {
            self.list.select(selected + group.rows.len());
        }
    }

    pub fn poll(&mut self, view: &View) -> Outcome {
        if view.current_track() != Some(&self.track) || self.online != view.config.lyrics.online {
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
        for at in 0..self.groups.len() {
            if let Some(reply) = self.groups[at].task.as_mut().and_then(Pending::poll) {
                self.answered(at, reply);
                dirty = true;
            }
        }
        if let Some(reply) = self.fetching.as_mut().and_then(Pending::poll) {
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

    fn hints(&self, keys: &Keymap) -> Vec<Hint> {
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
        hints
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
        let hints = self.hints(keys);
        let fallback = TrackInfo::default();
        let prepared = state.prepared.map(|p| &p.info);
        let info = view.details.and_then(|d| d.info.as_ref()).or(prepared).unwrap_or(&fallback);
        let duration = table::length(info).or_else(|| prepared.and_then(table::length));
        let name = self
            .sources
            .list
            .iter()
            .find(|s| Some(s.id()) == result.source.as_deref())
            .map(Source::name);
        let status = s::status(state, name);
        let notes = self.notes(result.status);
        let sections = self.sections(notes.len());
        let rows = if self.editing {
            2
        } else if self.fetching.is_some() {
            1
        } else {
            sections.lines(&(0..sections.count()), SPACING) + usize::from(self.note.is_some())
        };
        let leave = if self.editing { strings::CANCEL } else { strings::CLOSE };
        let rect = super::content_window(
            area,
            WIDTH.into(),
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
        // A long title is cut before the length, which the candidates are judged by.
        let length = duration
            .map(|d| format!("{}{}", strings::SEPARATOR, strings::clock(d)))
            .unwrap_or_default();
        let room = width.saturating_sub(text::width(&length) as u16);
        line(Line::styled(text::fit(&s::track(info), room) + &length, theme.title()));
        let last = status.len() - 1;
        for (at, (label, value)) in status.into_iter().enumerate() {
            let mut spans = vec![
                Span::styled(label, theme.text()),
                Span::raw(" ".repeat(GAP.into())),
                Span::styled(value, theme.setting_value()),
            ];
            if at == last && state.offset != 0 {
                spans.push(Span::styled(s::OFFSET_CLEARS, theme.detail()));
            }
            line(Line::from(text::fit_spans(spans, width)));
        }
        for _ in 0..SPACING {
            line(Line::default());
        }
        if self.editing {
            let search = s::search(self.services[self.service].name());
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
        self.draw_choices(frame, inner, theme, targets, duration, (sections, notes));
    }

    fn draw_choices(
        &mut self,
        frame: &mut Frame,
        inner: Rect,
        theme: Theme,
        targets: &mut Targets,
        duration: Option<std::time::Duration>,
        (sections, notes): (Sections, Vec<String>),
    ) {
        let width = inner.width;
        targets.add(inner, Target::Pane(Pane::Lyrics));
        let height = usize::from(inner.height);
        let (range, spacing) = sections.window(&mut self.list, height);
        let entries: Vec<Entry> = self.entries().collect();
        let selected = self.list.selected();
        // Every source a search may switch to, so that switching leaves the columns in place.
        let sources = self.sources.list.iter().filter(|s| s.can_search(true)).map(Source::name);
        let table = Table::new(inner, sources, duration);
        let mut y = inner.y;
        let shown =
            |section: &Range<usize>| range.start.max(section.start)..range.end.min(section.end);
        let mut plain = |frame: &mut Frame, y: u16, at: usize, label: &str| {
            let area = Rect { y, height: 1, ..inner };
            targets.add(area, Target::Row(Pane::Lyrics, at));
            let style = if at == selected { theme.selected() } else { theme.text() };
            frame.render_widget(Line::styled(text::fit(label, width), style), area);
        };
        for at in shown(&sections.switches) {
            let label = match entries[at] {
                Entry::Switch(Switch::Restore) => s::RESTORE,
                _ => s::HIDE,
            };
            plain(frame, y, at, label);
            y += 1;
        }
        let own = shown(&sections.own);
        if !own.is_empty() {
            if y > inner.y {
                y += spacing;
            }
            let heading = Line::styled(s::OWN, theme.heading());
            frame.render_widget(heading, Rect { y, height: 1, ..inner });
            y += 1;
            for at in own {
                if let Entry::Candidate(_, row) = entries[at] {
                    plain(frame, y, at, &row.label);
                }
                y += 1;
            }
        }
        if !sections.table_shown(&range) {
            return;
        }
        if y > inner.y {
            y += spacing;
        }
        if y >= inner.bottom() {
            return;
        }
        let heading = match &self.query {
            Some(query) => vec![Span::styled(s::query(query), theme.heading())],
            None => vec![
                Span::styled(s::LOOKUP, theme.heading()),
                Span::raw(" ".repeat(GAP.into())),
                Span::styled(sections.candidates.len().to_string(), theme.detail()),
            ],
        };
        let heading = Line::from(text::fit_spans(heading, width));
        frame.render_widget(heading, Rect { y, height: 1, ..inner });
        y += 1;
        let candidates = shown(&sections.candidates);
        if !candidates.is_empty() {
            table.header(frame, y, theme);
            y += 1;
        }
        for at in candidates {
            if let Entry::Candidate(source, row) = entries[at] {
                targets.add(Rect { y, height: 1, ..inner }, Target::Row(Pane::Lyrics, at));
                table.row(frame, y, source.name(), &row.candidate.info, at == selected, theme);
            }
            y += 1;
        }
        for (y, note) in (y..inner.bottom()).zip(notes) {
            frame.render_widget(
                Line::styled(text::fit(&note, width), theme.detail()),
                Rect { y, height: 1, ..inner },
            );
        }
    }

    fn sections(&self, notes: usize) -> Sections {
        let rows = |own| -> usize {
            self.groups.iter().filter(|g| g.own == own).map(|g| g.rows.len()).sum()
        };
        let switches = self.switches.len();
        let table = switches + rows(true);
        Sections {
            switches: 0..switches,
            own: switches..table,
            candidates: table..table + rows(false),
            notes,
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
        // Lacking lyrics of its own is usual for a track; only a lookup's outcome is worth a row.
        let matching = self.groups.iter().any(|g| !g.own);
        let notes = self
            .groups
            .iter()
            .filter(|g| !(matching && g.own && g.note == Some(s::NO_MATCH)))
            .filter_map(|g| g.note.map(|n| s::service(g.source.name(), n)));
        let empty = (self.started && self.groups.is_empty()).then(|| s::NO_SOURCES.to_owned());
        notes.chain(empty).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyrics::lookup;
    use ratatui::{Terminal, backend::TestBackend};

    fn view<'a>(config: &'a config::Config, result: &'a lookup::ResultSet) -> View<'a> {
        View {
            config,
            config_file: "".as_ref(),
            playback: None,
            details: None,
            clock: Default::default(),
            lyrics: None,
            lyric_state: Some(lookup::State { result, prepared: None, offset: 0 }),
            rows: None,
            total: None,
            cover: Default::default(),
        }
    }

    #[test]
    fn printable_source_binding_only_switches_outside_the_query() {
        let config = config::Config::default();
        let result = lookup::ResultSet::default();
        let view = view(&config, &result);
        let track = TrackRef { provider: "local".into(), id: "1".into() };
        let mut picker = Picker::new(track, Sources::new(vec![]), &view);
        let source = Source::audio(std::sync::Arc::new(library::local::LocalProvider::new(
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

    fn track(title: &str, artist: &str, album: &str, ms: u64) -> TrackInfo {
        TrackInfo {
            title: Some(title.into()),
            artists: vec![artist.into()],
            album: Some(album.into()),
            duration: Some(std::time::Duration::from_millis(ms)),
        }
    }

    fn row(info: TrackInfo) -> Row {
        let candidate = LyricCandidate { id: "1".into(), info, matched: false, inline: None };
        Row { label: String::new(), candidate }
    }

    #[test]
    fn candidates_line_up_and_keep_the_cursor_shown_on_any_page() {
        let result = lookup::ResultSet { status: Status::Found, ..Default::default() };
        let config = config::Config::default();
        let playing = track("Hello", "Adele", "25", 295_900);
        let prepared = lookup::Prepared { info: playing, settings: Default::default() };
        let mut view = view(&config, &result);
        let state = lookup::State { result: &result, prepared: Some(&prepared), offset: 300 };
        view.lyric_state = Some(state);
        let id = TrackRef { provider: "local".into(), id: "1".into() };
        let mut picker = Picker::new(id, Sources::new(vec![]), &view);
        let source = Source::audio(std::sync::Arc::new(library::local::LocalProvider::new(
            store::open(":memory:".as_ref()).unwrap(),
        )));
        let document = |origin| provider::LyricDocument {
            origin: Some(origin),
            original: "[0:00]line".into(),
            ..Default::default()
        };
        use provider::LyricOrigin::{Embedded, Sidecar};
        let docs = vec![document(Sidecar), document(Embedded), document(Embedded)];
        let own = documents(source.name(), docs);
        let group = |own, rows| Group { source: source.clone(), own, task: None, rows, note: None };
        picker.groups = vec![group(true, own), group(false, vec![])];
        let mut term = Terminal::new(TestBackend::new(200, 50)).unwrap();
        let mut draw = |picker: &mut Picker, area: Rect| {
            let mut targets = Targets::default();
            let frame = term
                .draw(|frame| picker.draw(frame, area, &view, Theme::new(4), &mut targets))
                .unwrap();
            let lines: Vec<String> = (area.y..area.bottom())
                .map(|y| {
                    let cells = (area.x..area.right()).map(|x| frame.buffer[(x, y)].symbol());
                    cells.collect::<String>()
                })
                .collect();
            (targets, lines)
        };
        let page = Rect::new(30, 0, 170, 50);
        let before = draw(&mut picker, page).0.windows()[0];
        let long = "一个长到无论如何都放不进标题列里的歌名".repeat(3);
        picker.groups[1].rows = vec![
            row(track("Hello", "Adele", "25", 296_100)),
            row(track(&long, "Adele", "Hello", 322_000)),
            row(TrackInfo { duration: None, ..track("Hello", "Adele", "Live", 0) }),
        ];
        let (targets, lines) = draw(&mut picker, page);
        let playing = lines.iter().find(|line| line.contains("Adele · 25")).unwrap();
        assert!(playing.contains("4:55"));
        let compact = lines.concat().replace(' ', "");
        assert!(compact.contains("同名.lrc文件│") && compact.contains("内嵌标签#2"));
        let rows: Vec<&String> = lines.iter().filter(|line| line.contains("│Adele")).collect();
        let dividers = |line: &str| -> Vec<usize> {
            line.chars().enumerate().filter(|(_, c)| *c == '│').map(|(at, _)| at).collect()
        };
        assert!(rows[0].contains(" 0s│") && rows[1].contains("+26s│"));
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| dividers(row) == dividers(rows[0])));
        let after = targets.windows()[0];
        assert_eq!((before.x, before.width), (after.x, after.width));
        picker.groups[1].rows.extend((0..20).map(|_| row(track("Hello", "Adele", "25", 290_000))));
        // The shortest page still shows the row under the cursor below its column names.
        let last = picker.sections(0).count() - 1;
        for (height, at) in [(12, 0), (12, 4), (12, last), (30, last)] {
            picker.list.select(at);
            let (targets, lines) = draw(&mut picker, Rect::new(0, 0, 60, height));
            let row = (0..height).find(|&y| {
                targets.at((10, y).into()).is_some_and(|(_, t)| t == Target::Row(Pane::Lyrics, at))
            });
            let row = usize::from(row.unwrap());
            assert!(row + 1 < usize::from(height) - 1, "above the border");
            let names = lines.iter().position(|line| line.contains("│ 时"));
            assert_eq!(names.is_some_and(|names| names < row), at >= 4);
        }
    }

    fn sections(switches: usize, own: usize, candidates: usize, notes: usize) -> Sections {
        let table = switches + own;
        Sections {
            switches: 0..switches,
            own: switches..table,
            candidates: table..table + candidates,
            notes,
        }
    }

    #[test]
    fn notes_have_rows_at_the_end_of_the_list_and_a_heading_only_with_them() {
        let silent = sections(1, 1, 0, 0);
        assert!(!silent.table_shown(&(0..2)), "no heading over nothing");
        let mut list = List::default();
        for (sections, height) in [(sections(1, 1, 20, 2), 20), (sections(2, 1, 0, 1), 5)] {
            list.select(sections.count() - 1);
            let (range, spacing) = sections.window(&mut list, height);
            assert_eq!(range.end, sections.count());
            assert_eq!(sections.lines(&range, spacing), height, "the notes take the last rows");
        }
    }

    #[test]
    fn scrolling_a_heading_out_leaves_no_blank_rows() {
        let sections = sections(2, 2, 20, 0);
        let mut list = List::default();
        for at in 0..sections.count() {
            list.select(at);
            let (range, spacing) = sections.window(&mut list, 12);
            assert!(range.contains(&at));
            let more = range.start..range.end + 1;
            let full = range.end == sections.count() || sections.lines(&more, spacing) > 12;
            assert!(full, "{at}: {range:?}");
        }
    }

    #[test]
    fn an_answer_moves_the_cursor_only_with_its_entry() {
        let config = config::Config::default();
        let result = lookup::ResultSet { status: Status::Preparing, ..Default::default() };
        let id = TrackRef { provider: "local".into(), id: "1".into() };
        let sources = Sources::new(vec![]);
        let mut picker = Picker::new(id, sources, &view(&config, &result));
        let source = Source::audio(std::sync::Arc::new(library::local::LocalProvider::new(
            store::open(":memory:".as_ref()).unwrap(),
        )));
        let group =
            || Group { source: source.clone(), own: false, task: None, rows: vec![], note: None };
        let answer = |n| {
            Ok(Matches::Candidates((0..n).map(|_| row(TrackInfo::default()).candidate).collect()))
        };
        picker.groups = vec![group()];
        picker.answered(0, answer(3));
        assert_eq!(picker.list.selected(), 0, "nothing was under the cursor");
        picker.groups.insert(0, group());
        picker.answered(0, answer(2));
        assert_eq!(picker.list.selected(), 2);
    }
}
