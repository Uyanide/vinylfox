//! The 设置 dialog: categories on the left, the chosen category's settings on the right, and
//! the selected setting's editor in their place while it is edited.

mod account;
use crossterm::event::KeyCode;
use provider::{Account, AuthAction};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::chrome::Hint;
use super::input::{self, Input};
use super::key::Key;
use super::keys::{Action, Scope};
use super::list::List;
use super::mouse::{Pane, Target, Targets};
use super::overlay::{self, Outcome};
use super::strings::{self, settings as s};
use super::text;
use super::theme::{GAP, Theme};
use Setting::*;
use config::{self, Config, REPLAYGAIN_DB_RANGE, Setting, Value};
use provider::settings::{Schema, Section};

/// Settings by category, in `s::CATEGORIES` order.
const GROUPS: &[&[Setting]] = &[
    &[Device, Mode, Preamp, Untagged, MediaControls, DiscordStatus, CacheSize],
    &[Roots, Separators],
    &[Accent, Spectrum, SpectrumGain, FrameRate, Translation, Cover, CoverAccent],
    &[Level],
    &[LyricsEnabled, Online, Sources],
    &[Graphics, Background, Colors],
];

struct Category<'a> {
    name: &'static str,
    keys: &'a [Setting],
    provider: Option<&'a dyn provider::Provider>,
}

impl Category<'_> {
    fn len(&self) -> usize {
        self.keys.len() + usize::from(self.provider.is_some())
    }

    fn setting(&self, row: usize) -> Option<Setting> {
        let index = row.checked_sub(usize::from(self.provider.is_some()))?;
        self.keys.get(index).copied()
    }
}

/// What one press of an adjust key adds to or takes from a gain, in dB.
const GAIN_STEP: f32 = 0.5;
const CACHE_STEP_MIB: u32 = 128;

/// The values the session started with of the settings that apply only after a restart.
pub fn startup(config: &Config) -> Vec<(Setting, Value)> {
    Setting::ALL
        .iter()
        .copied()
        .chain(schemas(config).flat_map(fields))
        .filter(|k| k.restart())
        .map(|k| (k, k.read(config)))
        .collect()
}

fn schemas(config: &Config) -> impl Iterator<Item = &'static Schema> + '_ {
    config.sections.iter().filter_map(|s| match s {
        Section::Active(schema) if !schema.fields.is_empty() => Some(*schema),
        _ => None,
    })
}

fn fields(schema: &'static Schema) -> impl Iterator<Item = Setting> {
    schema.fields.iter().map(|f| Setting::Provider(schema.section, f))
}

struct Service {
    name: &'static str,
    keys: Vec<Setting>,
    account: Option<std::sync::Arc<dyn provider::Provider>>,
}

#[derive(Default)]
pub struct Settings {
    services: Vec<Service>,
    last: Option<Account>,
    pub(super) request: Option<(&'static str, AuthAction)>,
    log_override: Option<&'static str>,
    sources: Vec<String>,
    category: List,
    /// The cursor among the chosen category's settings; edits keep it.
    row: List,
    focus: Focus,
    /// The last listing of output devices, which names the ids the config holds.
    devices: Vec<engine::OutputDevice>,
    pub(super) waiting: bool,
}

#[derive(Default)]
enum Focus {
    #[default]
    Categories,
    Rows,
    /// The selected setting's editor replaces the rows.
    Edit(Editor),
}

/// An edit of the selected setting, open until its value is saved or the edit is left.
struct Editor {
    draft: Draft,
    /// Why the last entry was refused, or that the devices could not be listed.
    error: Option<String>,
}

enum Draft {
    /// One of `items`, saved on confirmation.
    Sources {
        items: Vec<(String, bool)>,
        cursor: List,
    },
    Pick {
        items: Vec<Value>,
        cursor: List,
    },
    /// A scalar typed in, saved on submission.
    Scalar {
        input: Input,
        kind: Scalar,
    },
    /// The whole list, saved on confirmation so that an edit rebuilds once; `adding` holds
    /// an entry while it is typed.
    List {
        items: Vec<String>,
        cursor: List,
        adding: Option<Input>,
    },
}

#[derive(Clone, Copy)]
enum Scalar {
    Gain,
    Ip,
    Mib,
    Index,
}

impl Settings {
    pub fn new(
        log_override: Option<&'static str>,
        sources: Vec<String>,
        config: &Config,
        providers: &provider::Providers,
    ) -> Self {
        let mut services = std::collections::BTreeMap::new();
        for schema in schemas(config) {
            services.insert(
                schema.id,
                Service { name: schema.title, keys: fields(schema).collect(), account: None },
            );
        }
        for p in providers.values().filter(|p| p.auth().is_some()) {
            services
                .entry(p.id())
                .or_insert_with(|| Service { name: p.name(), keys: vec![], account: None })
                .account = Some(p.clone());
        }
        Self {
            services: services.into_values().collect(),
            log_override,
            sources,
            ..Default::default()
        }
    }
    fn displayed(&self, key: Setting, config: &Config) -> Value {
        match key.read(config) {
            Value::AllSources => Value::List(self.sources.clone()),
            value => value,
        }
    }

    fn categories(&self) -> usize {
        GROUPS.len() + self.services.len()
    }

    fn group(&self, index: usize) -> Category<'_> {
        if let Some(keys) = GROUPS.get(index) {
            return Category { name: s::CATEGORIES[index], keys, provider: None };
        }
        let service = &self.services[index - GROUPS.len()];
        Category { name: service.name, keys: &service.keys, provider: service.account.as_deref() }
    }
    fn current(&self) -> Category<'_> {
        self.group(self.category.selected())
    }

    fn selected(&self) -> Option<Setting> {
        self.current().setting(self.row.selected())
    }

    /// Opens the device picker; `devices` is `None` when they could not be listed. A pinned
    /// device missing from them stays in the picker.
    pub fn devices(&mut self, config: &Config, devices: Option<Vec<engine::OutputDevice>>) {
        if !std::mem::take(&mut self.waiting) {
            return;
        }
        let error = devices.is_none().then(|| s::DEVICES_FAILED.to_owned());
        self.devices = devices.unwrap_or_default();
        let mut items = vec![Value::Device(None)];
        items.extend(self.devices.iter().map(|device| Value::Device(Some(device.id.clone()))));
        let current = Device.read(config);
        if !items.contains(&current) {
            items.push(current.clone());
        }
        self.focus = Focus::Edit(Editor { draft: pick(items, &current), error });
    }

    /// Closes the editor once its value is saved; a failed save leaves it open with its draft.
    pub fn saved(&mut self) {
        if matches!(self.focus, Focus::Edit(_)) {
            self.focus = Focus::Rows;
        }
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if let Some(Account::SigningIn(
            provider::Prompt::Paste | provider::Prompt::Qr { paste: true, .. },
        )) = self.account()
        {
            if !text.trim().is_empty() {
                self.auth(AuthAction::Paste(text.trim().to_owned()));
            }
            return true;
        }
        let Focus::Edit(editor) = &mut self.focus else { return false };
        let Some(input) = editor.input() else { return false };
        input.paste(text);
        editor.error = None;
        true
    }

    pub fn key(&mut self, key: Key, config: &Config) -> Outcome {
        if matches!(self.account(), Some(Account::SigningIn(_))) {
            if key.code() == KeyCode::Esc {
                self.auth(AuthAction::Cancel);
            }
            return Outcome::Redraw;
        }
        let setting = self.selected();
        if let Focus::Edit(editor) = &mut self.focus {
            if let Some(input) = editor.input() {
                match input.key(key) {
                    input::Outcome::Submit => {
                        return editor.submit(setting.expect("editor setting"));
                    }
                    input::Outcome::Leave => match &mut editor.draft {
                        Draft::List { adding, .. } => {
                            *adding = None;
                            editor.error = None;
                        }
                        _ => self.focus = Focus::Rows,
                    },
                    input::Outcome::Changed => editor.error = None,
                    input::Outcome::Moved => {}
                }
                return Outcome::Redraw;
            }
            if key.code() == KeyCode::Esc {
                self.focus = Focus::Rows;
                return Outcome::Redraw;
            }
        }
        if key.code() == KeyCode::Esc {
            return if matches!(self.focus, Focus::Rows) {
                self.act(Action::SettingsSwitch, config)
            } else {
                Outcome::Close
            };
        }
        let action = config
            .keymap
            .action(Scope::SettingsOverlay, key)
            .or_else(|| config.keymap.action(Scope::List, key));
        match action {
            Some(action) => self.act(action, config),
            None if matches!(self.focus, Focus::Edit(_)) => Outcome::Redraw,
            None => Outcome::Ignored,
        }
    }

    pub fn point(&mut self, pane: Pane, at: Option<usize>) {
        let old = self.category.selected();
        let cursor = match (&mut self.focus, pane) {
            (Focus::Edit(editor), pane) => match (&mut editor.draft, pane) {
                (Draft::Pick { cursor, .. }, Pane::SettingPick)
                | (Draft::Sources { cursor, .. }, Pane::SettingList)
                | (Draft::List { cursor, adding: None, .. }, Pane::SettingList) => cursor,
                _ => return,
            },
            (focus, Pane::Categories) => {
                *focus = Focus::Categories;
                &mut self.category
            }
            (focus, Pane::SettingRows) => {
                *focus = Focus::Rows;
                &mut self.row
            }
            _ => return,
        };
        if let Some(at) = at {
            cursor.select(at);
        }
        self.moved(old);
    }

    fn moved(&mut self, old_category: usize) {
        if old_category != self.category.selected() {
            self.row = List::default();
        }
        self.waiting &= matches!(self.focus, Focus::Rows) && self.selected() == Some(Device);
    }

    pub fn act(&mut self, action: Action, config: &Config) -> Outcome {
        if matches!(self.account(), Some(Account::SigningIn(_))) {
            return Outcome::Ignored;
        }
        let setting = self.selected();
        if action == Action::SettingsClose {
            return Outcome::Close;
        }
        if let Focus::Edit(editor) = &mut self.focus {
            return editor.act(action, setting.expect("editor setting"));
        }
        let old = self.category.selected();
        let in_rows = matches!(self.focus, Focus::Rows);
        match action {
            Action::SettingsSwitch if in_rows => self.focus = Focus::Categories,
            Action::SettingsSwitch | Action::Confirm if !in_rows => self.focus = Focus::Rows,
            _ if !in_rows => {
                if !self.category.act(action, self.categories(), |_| true) {
                    return Outcome::Ignored;
                }
            }
            Action::Confirm => {
                if let Some(setting) = setting {
                    return self.open(setting, config);
                }
                let action = if matches!(self.account(), Some(Account::SignedIn(_))) {
                    AuthAction::SignOut
                } else {
                    AuthAction::Start
                };
                self.auth(action);
            }
            Action::Decrease | Action::Increase => {
                let Some(setting) = setting else { return Outcome::Ignored };
                let up = action == Action::Increase;
                return match stepped(setting, setting.read(config), up) {
                    Some(value) => Outcome::Save(setting, value),
                    None => Outcome::Ignored,
                };
            }
            _ => {
                if !self.row.act(action, self.current().len(), |_| true) {
                    return Outcome::Ignored;
                }
            }
        }
        self.moved(old);
        Outcome::Redraw
    }

    /// Acts on the selected setting: a toggle flips, every other setting opens its editor.
    fn open(&mut self, setting: Setting, config: &Config) -> Outcome {
        let draft = match setting.read(config) {
            Value::Toggle(on) => return Outcome::Save(setting, Value::Toggle(!on)),
            // The application lists the devices, then hands them to `devices`.
            Value::Device(_) => {
                self.waiting = true;
                return Outcome::ListDevices;
            }
            Value::AllSources | Value::List(_) if setting == Sources => {
                let enabled = config.lyrics.sources.as_ref().unwrap_or(&self.sources);
                let items = enabled
                    .iter()
                    .map(|id| (id.clone(), true))
                    .chain(
                        self.sources
                            .iter()
                            .filter(|id| !enabled.contains(id))
                            .map(|id| (id.clone(), false)),
                    )
                    .collect();
                Draft::Sources { items, cursor: List::default() }
            }
            Value::AllSources => unreachable!(),
            Value::List(items) => Draft::List { items, cursor: List::default(), adding: None },
            Value::Gain(db) => scalar(Scalar::Gain, &db.to_string()),
            Value::Ip(ip) => scalar(Scalar::Ip, &ip.map(|ip| ip.to_string()).unwrap_or_default()),
            Value::Mib(n) => scalar(Scalar::Mib, &n.to_string()),
            Value::Index(index) => {
                scalar(Scalar::Index, &index.map_or(config::AUTO_ACCENT.into(), |n| n.to_string()))
            }
            current @ (Value::Choice(_)
            | Value::Mode(_)
            | Value::Rate(_)
            | Value::Factor(_)
            | Value::Level(_)
            | Value::Graphics(_)
            | Value::Background(_)
            | Value::Colors(_)) => pick(setting.choices(), &current),
        };
        self.focus = Focus::Edit(Editor { draft, error: None });
        Outcome::Redraw
    }

    /// Size every category at the same width so moving the cursor keeps both panes in place.
    fn descriptions(&self, room: usize, theme: Theme) -> (usize, usize, Vec<Line<'static>>) {
        let defaults = Config::default();
        let mut width = 0;
        let mut height = self.categories();
        let mut details = Vec::new();
        let selected = self.selected();
        for i in 0..self.categories() {
            let group = self.group(i);
            for &key in group.keys {
                let range = s::range(key, self.log_override);
                let default = s::default_value(key, &self.displayed(key, &defaults));
                let name = key.name();
                let lines = [
                    (name.as_str(), theme.detail()),
                    (s::info(key).1, theme.text()),
                    (range.as_str(), theme.detail()),
                    (default.as_str(), theme.detail()),
                ];
                let mut rows = group.len() + 1;
                for (line, style) in lines {
                    if line.is_empty() {
                        continue;
                    }
                    let cells = text::width(line);
                    width = width.max(cells);
                    if cells <= room && Some(key) != selected {
                        rows += 1;
                        continue;
                    }
                    let wrapped = text::wrap(line, room);
                    rows += wrapped.len();
                    if Some(key) == selected {
                        details.extend(
                            wrapped.into_iter().map(|part| Line::styled(part.to_owned(), style)),
                        );
                    }
                }
                height = height.max(rows);
            }
        }
        (width, height, details)
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        config: &Config,
        startup: &[(Setting, Value)],
        theme: Theme,
        pointer: &mut Targets,
    ) {
        if let Some(Account::SigningIn(prompt)) = self.account() {
            account::draw_prompt(
                frame,
                area,
                self.current().provider.expect("account prompt").name(),
                prompt,
                theme,
                pointer,
            );
            return;
        }
        let selected = self.selected();
        let in_rows = matches!(self.focus, Focus::Rows);
        let mut hints = Vec::new();
        let submit = |label| Hint::new(input::fixed_key(input::SUBMIT_KEY), label);
        let mut add = |action, label| hints.extend(Hint::of(&config.keymap, action, label));
        match &self.focus {
            Focus::Edit(editor) => match &editor.draft {
                Draft::Sources { .. } => {
                    add(Action::SettingsAdd, s::ENABLE);
                    add(Action::SettingsDelete, s::DISABLE);
                    add(Action::Confirm, strings::SAVE);
                    add(Action::Decrease, s::EARLIER);
                    add(Action::Increase, s::LATER);
                }
                Draft::Scalar { .. } => hints.push(submit(strings::SAVE)),
                Draft::List { adding: Some(_), .. } => {
                    hints.push(submit(strings::action(Action::SettingsAdd)));
                }
                Draft::List { .. } => {
                    add(Action::SettingsAdd, strings::action(Action::SettingsAdd));
                    add(Action::SettingsDelete, strings::action(Action::SettingsDelete));
                    add(Action::Confirm, strings::SAVE);
                }
                Draft::Pick { .. } => add(Action::Confirm, strings::SAVE),
            },
            Focus::Rows => {
                let label = match self.account() {
                    Some(Account::SignedIn(_)) => s::SIGN_OUT,
                    Some(_) => s::SIGN_IN,
                    None => s::EDIT,
                };
                add(Action::Confirm, label);
                add(Action::SettingsSwitch, s::SWITCH);
                if selected.is_some_and(|key| stepped(key, key.read(config), true).is_some()) {
                    let keys: Vec<_> = [Action::Decrease, Action::Increase]
                        .into_iter()
                        .filter_map(|a| config.keymap.keys(a).first().copied())
                        .collect();
                    if !keys.is_empty() {
                        hints.push(Hint { keys, label: s::ADJUST });
                    }
                }
            }
            Focus::Categories => add(Action::SettingsSwitch, s::SWITCH),
        }
        let close = match self.focus {
            Focus::Edit(_) => s::CANCEL,
            Focus::Rows => strings::BACK,
            Focus::Categories => strings::CLOSE,
        };
        let title = strings::action(Action::Settings);
        let left = (0..self.categories())
            .map(|i| text::width(self.group(i).name))
            .max()
            .unwrap_or_default() as u16
            + 2 * GAP;
        let sidebar = left + overlay::PANE_GAP;
        let room = usize::from(overlay::body_limit(area).saturating_sub(sidebar));
        let (width, height, details) = self.descriptions(room, theme);
        let rect =
            overlay::content_window(area, usize::from(sidebar) + width, height, &hints, close);
        let body =
            overlay::hinted_window(frame, rect, title, hints.into_iter(), close, theme, pointer);
        if body.is_empty() {
            return;
        }
        let right = overlay::right_pane(frame, body, left, theme);

        let on_categories = matches!(self.focus, Focus::Categories);
        let editing = matches!(self.focus, Focus::Edit(_));
        let categories = Rect { width: left.min(body.width), ..body };
        if !editing {
            pointer.add(categories, Target::Pane(Pane::Categories));
        }
        let padding = " ".repeat(GAP.into());
        for (row, i) in
            self.category.window(self.categories(), usize::from(body.height)).enumerate()
        {
            let style = if i != self.category.selected() {
                theme.text()
            } else if on_categories {
                theme.selected()
            } else {
                theme.heading()
            };
            let area = Rect { y: body.y + row as u16, height: 1, ..categories };
            if !editing {
                pointer.add(area, Target::Row(Pane::Categories, i));
            }
            frame.render_widget(
                Line::styled(format!("{padding}{}{padding}", self.group(i).name), style),
                area,
            );
        }
        if right.is_empty() {
            return;
        }
        if let Focus::Edit(editor) = &mut self.focus {
            editor.draw(
                frame,
                right,
                selected.expect("editor setting"),
                theme,
                &self.devices,
                pointer,
            );
            return;
        }
        pointer.add(right, Target::Pane(Pane::SettingRows));
        let count = self.current().len();
        let rows = count.min(usize::from(right.height));
        let window = self.row.window(count, rows);
        let group = self.current();
        let label_for = |i| group.setting(i).map_or(s::ACCOUNT, |key| s::info(key).0);
        let label =
            (0..count).map(|i| text::width(label_for(i))).max().unwrap_or_default() as u16 + GAP;
        for (row, i) in window.enumerate() {
            let key = group.setting(i);
            let name = label_for(i);
            let (shown, pending) = if let Some(key) = key {
                let v = self.displayed(key, config);
                let pending = startup.iter().any(|(k, old)| *k == key && *old != v);
                let shown = match &v {
                    Value::Device(Some(id)) => self
                        .devices
                        .iter()
                        .find(|device| device.id == *id && !device.name.is_empty())
                        .map_or_else(|| s::value(key, &v), |device| device.name.clone()),
                    _ => s::value(key, &v),
                };
                (shown, pending)
            } else {
                let state = match group.provider.unwrap().auth().unwrap().account() {
                    Account::SignedOut => s::SIGNED_OUT.to_owned(),
                    Account::SigningIn(_) => s::SIGNING_IN.to_owned(),
                    Account::SignedIn(name) => name,
                };
                (state, false)
            };
            let on_cursor = i == self.row.selected() && in_rows;
            let style = if on_cursor { theme.selected() } else { theme.text() };
            let y = right.y + row as u16;
            let mark = if pending { text::width(s::PENDING) as u16 + GAP } else { 0 };
            let width = right.width.saturating_sub(label + mark);
            let mut spans = vec![
                Span::raw(name),
                Span::raw(" ".repeat(usize::from(label) - text::width(name))),
                Span::styled(
                    text::fit_middle(&shown, width),
                    if on_cursor { style } else { theme.setting_value() },
                ),
            ];
            if pending {
                spans.push(Span::raw(" ".repeat(GAP.into())));
                // The cursor row stays in one color.
                spans.push(Span::styled(
                    s::PENDING,
                    if on_cursor { style } else { theme.attention() },
                ));
            }
            let area = Rect::new(right.x, y, right.width, 1);
            pointer.add(area, Target::Row(Pane::SettingRows, i));
            frame.render_widget(Line::from(spans).style(style), area);
        }
        let y = right.y + rows as u16;
        if y >= right.bottom() || details.is_empty() {
            return;
        }
        frame.render_widget(
            Line::styled(
                ratatui::symbols::line::HORIZONTAL.repeat(right.width.into()),
                theme.divider(),
            ),
            Rect::new(right.x, y, right.width, 1),
        );
        frame.render_widget(
            Paragraph::new(details),
            Rect::new(right.x, y + 1, right.width, right.bottom() - y - 1),
        );
    }
}

impl Editor {
    /// The input keys type into, if any.
    fn input(&mut self) -> Option<&mut Input> {
        match &mut self.draft {
            Draft::Scalar { input, .. } | Draft::List { adding: Some(input), .. } => Some(input),
            Draft::Sources { .. } | Draft::Pick { .. } | Draft::List { adding: None, .. } => None,
        }
    }

    fn submit(&mut self, setting: Setting) -> Outcome {
        match &mut self.draft {
            Draft::Scalar { input, kind } => match kind.parse(input.text()) {
                Some(value) => return Outcome::Save(setting, value),
                None => self.error = Some(s::range(setting, None)),
            },
            Draft::List { items, cursor, adding } => {
                let Some(input) = adding else { return Outcome::Ignored };
                match entry(setting, input.text()) {
                    Ok(entry) => {
                        cursor.select(items.len());
                        items.push(entry);
                        *adding = None;
                        self.error = None;
                    }
                    Err(refused) => self.error = Some(refused.to_owned()),
                }
            }
            Draft::Sources { .. } | Draft::Pick { .. } => return Outcome::Ignored,
        }
        Outcome::Redraw
    }

    fn act(&mut self, action: Action, setting: Setting) -> Outcome {
        match &mut self.draft {
            Draft::Sources { items, cursor } => {
                let at = cursor.selected();
                match action {
                    Action::Confirm => {
                        return Outcome::Save(
                            setting,
                            Value::List(
                                items
                                    .iter()
                                    .filter(|(_, on)| *on)
                                    .map(|(id, _)| id.clone())
                                    .collect(),
                            ),
                        );
                    }
                    Action::SettingsAdd | Action::SettingsDelete if at < items.len() => {
                        items[at].1 = action == Action::SettingsAdd
                    }
                    Action::Decrease if at > 0 => {
                        items.swap(at, at - 1);
                        cursor.select(at - 1);
                    }
                    Action::Increase if at + 1 < items.len() => {
                        items.swap(at, at + 1);
                        cursor.select(at + 1);
                    }
                    _ => {
                        cursor.act(action, items.len(), |_| true);
                    }
                }
            }
            Draft::List { items, cursor, adding } if adding.is_none() => match action {
                Action::Confirm => return Outcome::Save(setting, Value::List(items.clone())),
                Action::SettingsAdd => *adding = Some(Input::default()),
                Action::SettingsDelete if !items.is_empty() => {
                    let at = cursor.selected();
                    items.remove(at);
                    cursor.select(at.min(items.len().saturating_sub(1)));
                }
                _ => {
                    cursor.act(action, items.len(), |_| true);
                }
            },
            Draft::Pick { items, cursor } => {
                if action == Action::Confirm {
                    return Outcome::Save(setting, items[cursor.selected()].clone());
                }
                cursor.act(action, items.len(), |_| true);
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Redraw
    }

    fn draw(
        &mut self,
        frame: &mut Frame,
        mut area: Rect,
        key: Setting,
        theme: Theme,
        devices: &[engine::OutputDevice],
        pointer: &mut Targets,
    ) {
        let pane = match self.draft {
            Draft::Pick { .. } => Some(Pane::SettingPick),
            Draft::Sources { .. } | Draft::List { adding: None, .. } => Some(Pane::SettingList),
            _ => None,
        };
        if let Some(pane) = pane {
            pointer.add(area, Target::Pane(pane));
        }
        let line = |frame: &mut Frame, area: &mut Rect, content: Line| {
            if area.height > 0 {
                frame.render_widget(content, Rect { height: 1, ..*area });
                area.y += 1;
                area.height -= 1;
            }
        };
        let width = area.width;
        line(frame, &mut area, Line::styled(s::info(key).0, theme.heading()));
        let typing = match self.input() {
            Some(input) => {
                input.draw(frame, area, s::PROMPT, true, theme, pointer);
                let taken = area.height.min(1);
                area.y += taken;
                area.height -= taken;
                true
            }
            None => false,
        };
        if let Some(error) = &self.error {
            line(frame, &mut area, Line::styled(error.as_str(), theme.attention()));
        }
        let (labels, cursor): (Vec<String>, &mut List) = match &mut self.draft {
            Draft::Sources { items, cursor } => {
                (items.iter().map(|(id, on)| s::source(id, *on)).collect(), cursor)
            }
            Draft::Pick { items, cursor } => {
                (items.iter().map(|value| choice(key, value, devices)).collect(), cursor)
            }
            Draft::List { items, cursor, .. } => {
                (items.iter().map(|item| s::entry(key, item)).collect(), cursor)
            }
            Draft::Scalar { .. } => return,
        };
        if labels.is_empty() && !typing {
            line(frame, &mut area, Line::styled(s::EMPTY, theme.detail()));
        }
        for (row, i) in cursor.window(labels.len(), usize::from(area.height)).enumerate() {
            let style =
                if !typing && i == cursor.selected() { theme.selected() } else { theme.text() };
            let rect = Rect::new(area.x, area.y + row as u16, width, 1);
            if let Some(pane) = pane {
                pointer.add(rect, Target::Row(pane, i));
            }
            frame.render_widget(Line::styled(text::fit_middle(&labels[i], width), style), rect);
        }
    }
}

impl Scalar {
    /// The typed value, if the setting accepts it.
    fn parse(self, text: &str) -> Option<Value> {
        match self {
            Self::Gain => {
                text.parse().ok().filter(|db| REPLAYGAIN_DB_RANGE.contains(db)).map(Value::Gain)
            }
            Self::Ip if text.is_empty() => Some(Value::Ip(None)),
            Self::Ip => text.parse().ok().map(|ip| Value::Ip(Some(ip))),
            Self::Mib => text.parse().ok().map(Value::Mib),
            Self::Index if text == config::AUTO_ACCENT => Some(Value::Index(None)),
            Self::Index => text.parse().ok().map(|n| Value::Index(Some(n))),
        }
    }
}

fn pick(items: Vec<Value>, current: &Value) -> Draft {
    let mut cursor = List::default();
    cursor.select(items.iter().position(|item| item == current).unwrap_or_default());
    Draft::Pick { items, cursor }
}

fn scalar(kind: Scalar, text: &str) -> Draft {
    let mut input = Input::default();
    input.paste(text);
    Draft::Scalar { input, kind }
}

/// The value one adjust step from `value`, choices wrapping and gains held in range; `None`
/// for a setting that needs its editor.
fn stepped(setting: Setting, value: Value, up: bool) -> Option<Value> {
    Some(match value {
        Value::Toggle(on) => Value::Toggle(!on),
        // `auto` sits below 0, where the range shows it.
        Value::Index(n) => Value::Index(match (n, up) {
            (None, true) => Some(0),
            (Some(0) | None, false) => None,
            (Some(n), up) => Some(if up { n.saturating_add(1) } else { n - 1 }),
        }),
        Value::Mib(n) => Value::Mib(if up {
            n.saturating_add(CACHE_STEP_MIB)
        } else {
            n.saturating_sub(CACHE_STEP_MIB)
        }),
        Value::Gain(db) => Value::Gain(
            (db + if up { GAIN_STEP } else { -GAIN_STEP })
                .clamp(*REPLAYGAIN_DB_RANGE.start(), *REPLAYGAIN_DB_RANGE.end()),
        ),
        Value::Choice(_)
        | Value::Mode(_)
        | Value::Rate(_)
        | Value::Factor(_)
        | Value::Level(_)
        | Value::Graphics(_)
        | Value::Background(_)
        | Value::Colors(_) => {
            let choices = setting.choices();
            let at = choices.iter().position(|choice| *choice == value).unwrap_or_default();
            let next = if up { at + 1 } else { at + choices.len() - 1 };
            choices[next % choices.len()].clone()
        }
        // Devices need a listing, lists their draft.
        Value::Ip(_) | Value::AllSources | Value::Device(_) | Value::List(_) => return None,
    })
}

/// A typed list entry as the list keeps it, or why it is refused.
fn entry(setting: Setting, text: &str) -> Result<String, &'static str> {
    if setting == Roots && config::expand_root(text).is_err() {
        return Err(s::INVALID_ROOT);
    }
    if text.is_empty() {
        return Err(s::INVALID_SEPARATOR);
    }
    Ok(text.to_owned())
}

/// A picker row; a device reads by its name and id, or as missing.
fn choice(key: Setting, value: &Value, devices: &[engine::OutputDevice]) -> String {
    match value {
        Value::Device(Some(id)) => devices
            .iter()
            .find(|device| device.id == *id)
            .map_or_else(|| s::missing(id), |device| s::device(&device.name, id)),
        _ => s::value(key, value),
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode::{self, *};
    use crossterm::event::{KeyEvent, KeyModifiers};

    use super::*;
    use config::LogLevel;

    /// The dialog with the cursor on `setting`.
    fn at(setting: Setting) -> Settings {
        let mut settings = Settings::default();
        let (category, row) = GROUPS
            .iter()
            .enumerate()
            .find_map(|(c, group)| group.iter().position(|&s| s == setting).map(|r| (c, r)))
            .unwrap();
        settings.category.select(category);
        settings.row.select(row);
        settings.focus = Focus::Rows;
        settings
    }

    fn press(settings: &mut Settings, config: &Config, code: KeyCode) -> Outcome {
        let key = Key::from_event(KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
        settings.key(key, config)
    }

    fn draw(settings: &mut Settings, config: &Config) -> Targets {
        draw_at(settings, config, 80, 24)
    }

    fn draw_at(settings: &mut Settings, config: &Config, width: u16, height: u16) -> Targets {
        let mut targets = Targets::default();
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        term.draw(|frame| {
            settings.draw(
                frame,
                frame.area(),
                config,
                &startup(config),
                Theme::new(config.ui.accent(true)),
                &mut targets,
            )
        })
        .unwrap();
        targets
    }

    #[test]
    fn settings_stay_centered_across_categories_and_grow_for_wrapped_descriptions() {
        let config = Config::default();
        let wide = draw_at(&mut at(Level), &config, 200, 50).windows()[0];
        let bounds = Rect::new(0, 0, 200, 50).inner(overlay::OVERLAY_MARGIN);
        assert!(wide.width < bounds.width && wide.height < bounds.height);
        assert_eq!(wide.x, (200 - wide.width) / 2);
        assert_eq!(wide.y, (50 - wide.height) / 2);
        assert_eq!(draw_at(&mut at(Accent), &config, 200, 50).windows(), &[wide]);
        let narrow = draw_at(&mut at(Accent), &config, 64, 20).windows()[0];
        assert_eq!(narrow.width, 64 - 2 * overlay::OVERLAY_MARGIN.horizontal);
        assert!(narrow.height > wide.height);
        assert_eq!(draw_at(&mut at(Level), &config, 64, 20).windows(), &[narrow]);
    }

    #[test]
    fn source_edit_keeps_enabled_ids_in_priority_order() {
        let mut settings = at(Sources);
        settings.sources = vec!["a".into(), "c".into(), "new".into()];
        let mut config = Config::default();
        config.lyrics.sources = Some(vec!["a".into(), "b".into(), "c".into()]);
        for action in [Action::Confirm, Action::Increase, Action::Down, Action::SettingsDelete] {
            settings.act(action, &config);
        }
        assert_eq!(
            settings.act(Action::Confirm, &config),
            Outcome::Save(Sources, Value::List(vec!["b".into(), "a".into()]))
        );
    }

    #[test]
    fn typing_exposes_only_hints() {
        use ratatui::layout::Position;
        let config = Config::default();
        for setting in [Preamp, Separators] {
            let mut settings = at(setting);
            settings.act(Action::Confirm, &config);
            if setting == Separators {
                settings.act(Action::SettingsAdd, &config);
            }
            let targets = draw(&mut settings, &config);
            let mut hint = false;
            for y in 0..24 {
                for x in 0..80 {
                    if let Some((_, target)) = targets.at(Position::new(x, y)) {
                        assert!(matches!(target, Target::Hint(..)));
                        hint = true;
                    }
                }
            }
            assert!(hint);
        }
    }

    #[test]
    fn device_listing_survives_redraw() {
        let config = Config::default();
        let mut settings = at(Device);
        assert_eq!(press(&mut settings, &config, Enter), Outcome::ListDevices);
        draw(&mut settings, &config);
        settings.devices(&config, Some(vec![]));
        assert!(matches!(settings.focus, Focus::Edit(_)));
    }

    #[test]
    fn leaving_device_row_discards_listing() {
        let config = Config::default();
        let mut settings = at(Device);
        assert_eq!(press(&mut settings, &config, Enter), Outcome::ListDevices);
        press(&mut settings, &config, Down);
        settings.devices(&config, Some(vec![]));
        assert!(matches!(settings.focus, Focus::Rows));
    }

    #[test]
    fn pointing_away_discards_devices_and_changing_category_resets_the_row() {
        let config = Config::default();
        let mut settings = at(Device);
        assert_eq!(settings.act(Action::Confirm, &config), Outcome::ListDevices);
        settings.point(Pane::SettingRows, Some(3));
        settings.devices(&config, Some(vec![]));
        assert!(matches!(settings.focus, Focus::Rows));
        settings.point(Pane::Categories, Some(1));
        assert_eq!(settings.selected(), Some(Roots));
    }

    #[test]
    fn adjusting_wraps_choices_and_holds_gains_in_range() {
        let top = *REPLAYGAIN_DB_RANGE.end();
        assert_eq!(stepped(Preamp, Value::Gain(top), true), Some(Value::Gain(top)));
        let last = Value::Level(LogLevel::Trace);
        assert_eq!(stepped(Level, last, true), Some(Value::Level(LogLevel::Error)));
        assert_eq!(stepped(Roots, Value::List(Vec::new()), true), None);
    }

    #[test]
    fn a_list_edit_is_one_draft_kept_until_saved() {
        let config = Config::default();
        let mut settings = at(Separators);
        let mut expected = config.library.artist_separators.clone();
        expected.remove(0);
        for code in [Enter, Char('d'), Char('a'), Enter] {
            press(&mut settings, &config, code);
        }
        assert!(settings.paste(" with "), "an empty entry is refused and stays typed");
        press(&mut settings, &config, Char(','));
        press(&mut settings, &config, Enter);
        expected.push(" with ,".into());
        let save = Outcome::Save(Separators, Value::List(expected));
        assert_eq!(press(&mut settings, &config, Enter), save);
        assert_eq!(press(&mut settings, &config, Enter), save, "a failed save keeps the draft");
        settings.saved();
        assert!(matches!(settings.focus, Focus::Rows) && settings.selected() == Some(Separators));
    }
}
