//! A draft stays bound to its setting through typing, pointer input and failed saves.

use super::*;

/// What one press of an adjust key adds to or takes from a gain, in dB.
const GAIN_STEP: f32 = 0.5;
const CACHE_STEP_MIB: u32 = 128;

/// An edit of the selected setting, open until its value is saved or the edit is left.
pub(super) struct Editor {
    setting: Setting,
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
        self.focus = Focus::Edit(Editor { setting: Device, draft: pick(items, &current), error });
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
        if let Focus::Edit(editor) = &mut self.focus {
            if let Some(input) = editor.input() {
                match input.key(key) {
                    input::Outcome::Submit => {
                        return editor.submit();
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

    /// Acts on the selected setting: a toggle flips, every other setting opens its editor.
    pub(super) fn open(&mut self, setting: Setting, config: &Config) -> Outcome {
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
        self.focus = Focus::Edit(Editor { setting, draft, error: None });
        Outcome::Redraw
    }

    pub(super) fn hints(&self, config: &Config) -> (Vec<Hint>, &'static str) {
        let selected = self.selected();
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
        (hints, close)
    }
}

impl Editor {
    /// The input keys type into, if any.
    pub(super) fn input(&mut self) -> Option<&mut Input> {
        match &mut self.draft {
            Draft::Scalar { input, .. } | Draft::List { adding: Some(input), .. } => Some(input),
            Draft::Sources { .. } | Draft::Pick { .. } | Draft::List { adding: None, .. } => None,
        }
    }

    pub(super) fn submit(&mut self) -> Outcome {
        let setting = self.setting;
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

    pub(super) fn act(&mut self, action: Action) -> Outcome {
        let setting = self.setting;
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
                        cursor.move_to(at - 1);
                    }
                    Action::Increase if at + 1 < items.len() => {
                        items.swap(at, at + 1);
                        cursor.move_to(at + 1);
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

    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        mut area: Rect,
        theme: Theme,
        devices: &[engine::OutputDevice],
        pointer: &mut Targets,
    ) {
        let key = self.setting;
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
pub(super) fn stepped(setting: Setting, value: Value, up: bool) -> Option<Value> {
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
