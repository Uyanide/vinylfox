use super::overlay::Outcome;
use super::{
    input::{self, Input},
    key::Key,
    keys::{Action, Scope},
    list::List,
    overlay,
    strings::{self, settings as s},
    text,
    theme::{GAP, Theme},
};
use crate::config::{self, Config, REPLAYGAIN_DB_RANGE, SYSTEM, Setting, Value};
use Setting::*;
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

const GROUPS: &[&[Setting]] =
    &[&[Device, Mode, Preamp, Untagged], &[Roots, Separators], &[Accent, Spectrum], &[Level]];

const GAIN_STEP: f32 = 0.5;

pub fn startup(config: &Config) -> Vec<(Setting, Value)> {
    GROUPS
        .iter()
        .flat_map(|group| group.iter())
        .filter(|k| k.restart())
        .map(|&k| (k, k.read(config)))
        .collect()
}

#[derive(Default)]
pub struct Settings {
    category: List,
    row: List,
    in_rows: bool,
    editor: Option<Editor>,
    devices: Vec<engine::OutputDevice>,
}

#[derive(Default)]
struct Editor {
    cursor: List,
    items: Vec<String>,
    input: Option<Input>,
    error: Option<String>,
}

impl Settings {
    fn selected(&self) -> Setting {
        GROUPS[self.category.selected()][self.row.selected()]
    }

    pub fn devices(&mut self, config: &Config, devices: Option<Vec<engine::OutputDevice>>) {
        let current = config.playback.device().unwrap_or(SYSTEM);
        let mut editor = Editor::default();
        if devices.is_none() {
            editor.error = Some(s::DEVICES_FAILED.into());
        }
        self.devices = devices.unwrap_or_default();
        editor.items.push(SYSTEM.into());
        editor.items.extend(self.devices.iter().map(|d| d.id.clone()));
        let selected = editor.items.iter().position(|id| id == current).unwrap_or_else(|| {
            editor.items.push(current.into());
            editor.items.len() - 1
        });
        editor.cursor.select(selected);
        self.editor = Some(editor);
    }

    pub fn saved(&mut self) {
        self.editor = None;
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if let Some(editor) = &mut self.editor
            && let Some(input) = &mut editor.input
        {
            input.paste(text);
            editor.error = None;
            return true;
        }
        false
    }

    pub fn key(&mut self, key: Key, config: &Config) -> Outcome {
        let setting = self.selected();
        let list = matches!(setting, Roots | Separators);
        let action = config
            .keymap
            .action(Scope::SettingsOverlay, key)
            .or_else(|| config.keymap.action(Scope::List, key));
        if action == Some(Action::SettingsClose)
            && !self.editor.as_ref().is_some_and(|e| e.input.is_some())
        {
            return Outcome::Close;
        }
        if let Some(editor) = &mut self.editor {
            if let Some(input) = &mut editor.input {
                match input.key(key) {
                    input::Outcome::Leave if list => {
                        editor.input = None;
                        editor.error = None;
                    }
                    input::Outcome::Leave => self.editor = None,
                    input::Outcome::Submit if list => {
                        let value = input.text();
                        if setting == Roots && config::expand_root(value).is_err() {
                            editor.error = Some(s::INVALID_ROOT.into());
                        } else if value.is_empty() {
                            editor.error = Some(s::INVALID_SEPARATOR.into());
                        } else {
                            editor.cursor.select(editor.items.len());
                            editor.items.push(value.to_owned());
                            editor.input = None;
                            editor.error = None;
                        }
                    }
                    input::Outcome::Submit => {
                        let value = if setting == Accent {
                            input.text().parse().ok().map(Value::Index)
                        } else {
                            input
                                .text()
                                .parse()
                                .ok()
                                .filter(|v| REPLAYGAIN_DB_RANGE.contains(v))
                                .map(Value::Gain)
                        };
                        if let Some(value) = value {
                            return Outcome::Save(setting, value);
                        }
                        editor.error = Some(s::range(setting));
                    }
                    input::Outcome::Changed => editor.error = None,
                    input::Outcome::Moved => {}
                }
            } else if key.code() == KeyCode::Esc {
                self.editor = None;
            } else if let Some(action) = action {
                let at = editor.cursor.selected();
                match action {
                    Action::Confirm if list => {
                        return Outcome::Save(setting, Value::List(editor.items.clone()));
                    }
                    Action::Confirm => {
                        return Outcome::Save(setting, Value::Choice(editor.items[at].clone()));
                    }
                    Action::SettingsAdd if list => editor.input = Some(Input::default()),
                    Action::SettingsDelete if list && !editor.items.is_empty() => {
                        editor.items.remove(at);
                        editor.cursor.select(at.min(editor.items.len().saturating_sub(1)));
                    }
                    _ => {
                        editor.cursor.act(action, editor.items.len(), |_| true);
                    }
                }
            }
            return Outcome::Redraw;
        }
        if key.code() == KeyCode::Esc {
            return Outcome::Close;
        }
        let Some(action) = action else { return Outcome::Ignored };
        if action == Action::SettingsSwitch {
            self.in_rows = !self.in_rows;
        } else if !self.in_rows {
            if action == Action::Confirm {
                self.in_rows = true;
            } else {
                let old = self.category.selected();
                if !self.category.act(action, GROUPS.len(), |_| true) {
                    return Outcome::Ignored;
                }
                if old != self.category.selected() {
                    self.row = List::default();
                }
            }
        } else if action == Action::Confirm {
            let mut editor = Editor::default();
            match setting.read(config) {
                Value::Toggle(v) => return Outcome::Save(setting, Value::Toggle(!v)),
                Value::List(items) => editor.items = items,
                Value::Choice(current) => {
                    if setting == Device {
                        return Outcome::ListDevices;
                    } else {
                        editor.items = setting.choices().iter().map(|s| s.to_string()).collect();
                    }
                    editor.cursor.select(
                        editor.items.iter().position(|s| *s == current).unwrap_or_default(),
                    );
                }
                number => {
                    let mut input = Input::default();
                    if let Value::Gain(v) = number {
                        input.paste(&v.to_string());
                    }
                    if let Value::Index(v) = number {
                        input.paste(&v.to_string());
                    }
                    editor.input = Some(input);
                }
            }
            self.editor = Some(editor);
        } else if matches!(action, Action::Decrease | Action::Increase) {
            let up = action == Action::Increase;
            let value = match setting.read(config) {
                Value::Toggle(v) => Value::Toggle(!v),
                Value::Index(n) => {
                    Value::Index(if up { n.saturating_add(1) } else { n.saturating_sub(1) })
                }
                Value::Gain(db) => Value::Gain(
                    (db + if up { GAIN_STEP } else { -GAIN_STEP })
                        .clamp(*REPLAYGAIN_DB_RANGE.start(), *REPLAYGAIN_DB_RANGE.end()),
                ),
                Value::Choice(current) if setting != Device => {
                    let options = setting.choices();
                    let at = options.iter().position(|&s| s == current).unwrap_or_default();
                    Value::Choice(
                        options[if up {
                            (at + 1) % options.len()
                        } else {
                            (at + options.len() - 1) % options.len()
                        }]
                        .into(),
                    )
                }
                _ => return Outcome::Ignored,
            };
            return Outcome::Save(setting, value);
        } else if !self.row.act(action, GROUPS[self.category.selected()].len(), |_| true) {
            return Outcome::Ignored;
        }
        Outcome::Redraw
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        config: &Config,
        startup: &[(Setting, Value)],
        theme: Theme,
    ) {
        let selected = self.selected();
        let mut hints = Vec::new();
        let mut add = |action, label| {
            if let Some(key) = config.keymap.keys(action).first() {
                hints.push((key.to_string(), label))
            }
        };
        if let Some(editor) = &self.editor {
            if editor.input.is_some() {
                hints.push((
                    input::SUBMIT_KEY.into(),
                    if matches!(selected, Roots | Separators) {
                        strings::action(Action::SettingsAdd)
                    } else {
                        strings::SAVE
                    },
                ));
            } else {
                if matches!(selected, Roots | Separators) {
                    add(Action::SettingsAdd, strings::action(Action::SettingsAdd));
                    add(Action::SettingsDelete, strings::action(Action::SettingsDelete));
                }
                add(Action::Confirm, strings::SAVE);
            }
        } else {
            if self.in_rows {
                add(Action::Confirm, s::EDIT);
            }
            add(Action::SettingsSwitch, s::SWITCH);
            if self.in_rows && !matches!(selected, Roots | Separators | Device) {
                let keys = [Action::Decrease, Action::Increase]
                    .into_iter()
                    .filter_map(|a| config.keymap.keys(a).first())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("/");
                if !keys.is_empty() {
                    hints.push((keys, s::ADJUST));
                }
            }
        }
        let close = config.keymap.keys(Action::SettingsClose).first().map(ToString::to_string);
        hints.push(if self.editor.is_some() {
            (input::LEAVE_KEY.into(), s::CANCEL)
        } else {
            (close.unwrap_or_else(|| input::LEAVE_KEY.into()), strings::CLOSE)
        });
        let body = overlay::hinted_window(
            frame,
            area,
            strings::action(Action::Settings),
            hints.into_iter(),
            theme,
        );
        if body.is_empty() {
            return;
        }
        let left = s::CATEGORIES.iter().map(|s| text::width(s)).max().unwrap_or_default() as u16;
        let right = overlay::right_pane(frame, body, left, theme);
        let group = GROUPS[self.category.selected()];

        for (row, i) in self.category.window(GROUPS.len(), usize::from(body.height)).enumerate() {
            let style = if i == self.category.selected() {
                if self.in_rows { theme.heading() } else { theme.selected() }
            } else {
                theme.text()
            };
            frame.render_widget(
                Line::styled(s::CATEGORIES[i], style),
                Rect::new(body.x, body.y + row as u16, left, 1),
            );
        }
        if right.is_empty() {
            return;
        }
        if let Some(editor) = &mut self.editor {
            editor.draw(frame, right, selected, theme, &self.devices);
            return;
        }
        let label = group.iter().map(|&key| text::width(s::info(key).0)).max().unwrap_or_default()
            as u16
            + GAP;
        let rows = group.len().min(usize::from(right.height));
        for (row, i) in self.row.window(group.len(), rows).enumerate() {
            let key = group[i];
            let v = key.read(config);
            let pending = startup.iter().any(|(k, old)| *k == key && *old != v);
            let style =
                if key == selected && self.in_rows { theme.selected() } else { theme.text() };
            let y = right.y + row as u16;
            let mark = if pending { text::width(s::PENDING) as u16 + GAP } else { 0 };
            let width = right.width.saturating_sub(label + mark);
            let name = s::info(key).0;
            let shown = if let Value::Choice(id) = &v
                && key == Device
                && let Some(device) =
                    self.devices.iter().find(|d| d.id == *id && !d.name.is_empty())
            {
                device.name.clone()
            } else {
                s::value(key, &v)
            };
            let mut spans = vec![
                Span::raw(name),
                Span::raw(" ".repeat(usize::from(label) - text::width(name))),
                Span::raw(text::fit_middle(&shown, width)),
            ];
            if pending {
                spans.push(Span::raw(" ".repeat(GAP.into())));
                spans.push(Span::styled(
                    s::PENDING,
                    if key == selected && self.in_rows { style } else { theme.attention() },
                ));
            }
            frame.render_widget(
                Line::from(spans).style(style),
                Rect::new(right.x, y, right.width, 1),
            );
        }
        let y = right.y + rows as u16;
        if y >= right.bottom() {
            return;
        }
        frame.render_widget(
            Line::styled(
                ratatui::symbols::line::HORIZONTAL.repeat(right.width.into()),
                theme.divider(),
            ),
            Rect::new(right.x, y, right.width, 1),
        );
        let mut lines = vec![
            Line::styled(selected.name(), theme.detail()),
            Line::styled(s::info(selected).1, theme.text()),
        ];
        let range = s::range(selected);
        if !range.is_empty() {
            lines.push(Line::styled(range, theme.detail()));
        }
        lines.push(Line::styled(
            s::default_value(selected, &selected.read(&Config::default())),
            theme.detail(),
        ));
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }),
            Rect::new(right.x, y + 1, right.width, right.bottom() - y - 1),
        );
    }
}

impl Editor {
    fn draw(
        &mut self,
        frame: &mut Frame,
        mut area: Rect,
        key: Setting,
        theme: Theme,
        devices: &[engine::OutputDevice],
    ) {
        let mut line = |content: Line| {
            if area.height > 0 {
                frame.render_widget(content, Rect { height: 1, ..area });
                area.y += 1;
                area.height -= 1;
            }
        };
        let width = area.width;
        line(Line::styled(s::info(key).0, theme.heading()));
        if let Some(input) = &self.input {
            line(input.line(s::PROMPT, true, width, theme));
        }
        if let Some(error) = &self.error {
            line(Line::styled(error.as_str(), theme.attention()));
        }
        if self.items.is_empty() && self.input.is_none() {
            line(Line::styled(s::EMPTY, theme.detail()));
        }
        for (row, i) in self.cursor.window(self.items.len(), usize::from(area.height)).enumerate() {
            let item = &self.items[i];
            let value = if key == Device && item != SYSTEM {
                devices
                    .iter()
                    .find(|d| d.id == *item)
                    .map_or_else(|| s::missing(item), |d| s::device(&d.name, item))
            } else {
                s::item(key, item)
            };
            let style = if self.input.is_none() && i == self.cursor.selected() {
                theme.selected()
            } else {
                theme.text()
            };
            frame.render_widget(
                Line::styled(text::fit_middle(&value, width), style),
                Rect::new(area.x, area.y + row as u16, width, 1),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Outcome, Ui, View};
    use crossterm::event::{KeyCode::*, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};
    use std::time::Instant;

    fn fixture(file: &std::path::Path) -> Ui {
        let local: std::sync::Arc<dyn provider::Provider> =
            std::sync::Arc::new(crate::library::local::LocalProvider::new(
                rusqlite::Connection::open_in_memory().unwrap(),
            ));
        let providers = crate::player::Providers::from([(local.id(), local)]);
        Ui::new(Config::default(), file, &providers)
    }

    fn key(ui: &mut Ui, code: crossterm::event::KeyCode) -> Outcome {
        ui.key(KeyEvent::new(code, KeyModifiers::NONE), &View::default(), Instant::now())
    }

    #[test]
    fn moving_into_the_right_pane_and_toggling_settings() {
        let mut ui = fixture(std::path::Path::new(""));
        for code in [Char(','), Right, Down, Down, Down, Enter] {
            key(&mut ui, code);
        }
        assert_eq!(key(&mut ui, Right), Outcome::Save(Level, Value::Choice("debug".into())));
        ui.config.log.level = Some(config::LogLevel::Debug);
        let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
        term.draw(|f| ui.draw(f, &View::default(), Instant::now())).unwrap();
        let buf = term.backend().buffer();
        let (x, y) = (0..16)
            .find_map(|y| (0..60).find(|&x| buf[(x, y)].symbol() == "重").map(|x| (x, y)))
            .unwrap();
        for at in [x - 1, x] {
            assert_eq!(buf[(at, y)].style().fg, ui.theme.selected().fg);
        }
        key(&mut ui, Char(','));
        assert!(ui.overlay.is_none());
    }

    #[test]
    fn settings_keep_the_draft_on_failure_and_apply_only_on_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut ui = fixture(&file);
        for code in [Char(','), Tab, Down] {
            key(&mut ui, code);
        }
        let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
        term.draw(|f| ui.draw(f, &View::default(), Instant::now())).unwrap();
        let buf = term.backend().buffer();
        let screen: String =
            (0..16).flat_map(|y| (0..60).map(move |x| buf[(x, y)].symbol())).collect();
        assert!(screen.replace(' ', "").contains("即时生效"), "{screen}");
        for code in [Tab, Down, Tab, Down, Enter, Char('a')] {
            key(&mut ui, code);
        }
        ui.paste(" with ");
        key(&mut ui, Char(','));
        key(&mut ui, Enter);
        assert!(!file.exists());
        std::fs::write(&file, "[invalid").unwrap();
        let Outcome::Save(setting, value) = key(&mut ui, Enter) else { panic!("expected save") };
        assert!(setting.save(&mut ui.config, &file, value).is_err());
        assert!(!ui.config.library.artist_separators.contains(&" with ,".to_owned()));
        std::fs::remove_file(&file).unwrap();
        let Outcome::Save(setting, value) = key(&mut ui, Enter) else { panic!("expected retry") };
        setting.save(&mut ui.config, &file, value).unwrap();
        ui.setting_saved(setting);
        assert_eq!(ui.config.library.artist_separators.last().unwrap(), " with ,");
    }
}
