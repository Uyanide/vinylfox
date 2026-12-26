//! The 设置 dialog: categories on the left, the chosen category's settings on the right, and
//! the selected setting's editor in their place while it is edited.

mod account;
mod editor;
use crossterm::event::KeyCode;
use editor::{Editor, stepped};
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
    &[
        Device,
        Mode,
        Preamp,
        Untagged,
        MediaControls,
        DiscordStatus,
        CacheSize,
        // Elsewhere the player ends with its terminal.
        #[cfg(unix)]
        KeepOnClose,
    ],
    &[Roots, Separators],
    &[Accent, Spectrum, SpectrumGain, FrameRate, Translation, Cover, CoverAccent],
    &[Level],
    &[LyricsEnabled, Online, Sources],
    &[Graphics, Background, Colors],
];

struct Category<'a> {
    name: &'static str,
    keys: &'a [Setting],
    provider: Option<&'a provider::Profile>,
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
    account: Option<provider::Profile>,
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

impl Settings {
    pub fn new(
        log_override: Option<&'static str>,
        sources: Vec<String>,
        config: &Config,
        providers: &provider::Profiles,
    ) -> Self {
        let mut services = std::collections::BTreeMap::new();
        for schema in schemas(config) {
            services.insert(
                schema.id,
                Service { name: schema.title, keys: fields(schema).collect(), account: None },
            );
        }
        for p in providers.values().filter(|p| p.supports_auth()) {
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
        Category { name: service.name, keys: &service.keys, provider: service.account.as_ref() }
    }
    fn current(&self) -> Category<'_> {
        self.group(self.category.selected())
    }

    fn selected(&self) -> Option<Setting> {
        self.current().setting(self.row.selected())
    }

    /// Closes the editor once its value is saved; a failed save leaves it open with its draft.
    pub fn saved(&mut self) {
        if matches!(self.focus, Focus::Edit(_)) {
            self.focus = Focus::Rows;
        }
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
            return editor.act(action);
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
        let (hints, close) = self.hints(config);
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

        self.draw_categories(frame, Rect { width: left.min(body.width), ..body }, theme, pointer);
        if right.is_empty() {
            return;
        }
        if let Focus::Edit(editor) = &mut self.focus {
            editor.draw(frame, right, theme, &self.devices, pointer);
            return;
        }
        let y = self.draw_rows(frame, right, config, startup, theme, pointer);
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

    fn draw_categories(
        &mut self,
        frame: &mut Frame,
        categories: Rect,
        theme: Theme,
        pointer: &mut Targets,
    ) {
        let on_categories = matches!(self.focus, Focus::Categories);
        let editing = matches!(self.focus, Focus::Edit(_));

        if !editing {
            pointer.add(categories, Target::Pane(Pane::Categories));
        }
        let padding = " ".repeat(GAP.into());
        for (row, i) in
            self.category.window(self.categories(), usize::from(categories.height)).enumerate()
        {
            let style = if i != self.category.selected() {
                theme.text()
            } else if on_categories {
                theme.selected()
            } else {
                theme.heading()
            };
            let area = Rect { y: categories.y + row as u16, height: 1, ..categories };
            if !editing {
                pointer.add(area, Target::Row(Pane::Categories, i));
            }
            frame.render_widget(
                Line::styled(format!("{padding}{}{padding}", self.group(i).name), style),
                area,
            );
        }
    }

    fn draw_rows(
        &mut self,
        frame: &mut Frame,
        right: Rect,
        config: &Config,
        startup: &[(Setting, Value)],
        theme: Theme,
        pointer: &mut Targets,
    ) -> u16 {
        let in_rows = matches!(self.focus, Focus::Rows);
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
                let state = match group.provider.unwrap().account().unwrap() {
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
        right.y + rows as u16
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
