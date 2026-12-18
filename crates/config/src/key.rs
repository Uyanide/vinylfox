//! One key with its modifiers, as the config spells it and as the terminal reports it.
//!
//! Spelling: modifiers `ctrl`, `alt`, `shift` joined by `+` before the key, e.g. `ctrl+r`,
//! `shift+tab`, `space`, `pageup`, `f5`; an uppercase letter or a symbol is the key itself.

use std::fmt;
use std::str::FromStr;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Deserializer, de};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    code: KeyCode,
    /// Never SHIFT on a `Char`: the character already says it.
    mods: KeyModifiers,
}

const NAMED: &[(&str, KeyCode)] = &[
    ("space", KeyCode::Char(' ')),
    ("enter", KeyCode::Enter),
    ("tab", KeyCode::Tab),
    ("backspace", KeyCode::Backspace),
    ("delete", KeyCode::Delete),
    ("insert", KeyCode::Insert),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pageup", KeyCode::PageUp),
    ("pagedown", KeyCode::PageDown),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
];

/// Highest function key a binding may name.
const MAX_F_KEY: u8 = 12;

impl Key {
    /// The key as a binding sees it; `None` for keys no binding can name.
    pub fn from_event(event: KeyEvent) -> Option<Self> {
        let mut mods =
            event.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        if let KeyCode::Char(c) = event.code
            && mods - KeyModifiers::SHIFT == KeyModifiers::CONTROL | KeyModifiers::ALT
            && !(c.is_ascii_alphanumeric() || c == ' ')
        {
            // Windows reports AltGr as ctrl+alt with the composed character (`@` on a German
            // `Q`); a ctrl+alt chord reports the key's own letter, digit or space.
            mods = KeyModifiers::NONE;
        }
        let code = match event.code {
            // Windows reports `ctrl+shift+a` as `A`; legacy unix encoding cannot tell them apart.
            KeyCode::Char(c) if mods.contains(KeyModifiers::CONTROL) => {
                KeyCode::Char(c.to_ascii_lowercase())
            }
            KeyCode::Char(c) => KeyCode::Char(c),
            KeyCode::BackTab => {
                mods.insert(KeyModifiers::SHIFT);
                KeyCode::Tab
            }
            code @ (KeyCode::Enter
            | KeyCode::Tab
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Insert
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Esc) => code,
            KeyCode::F(n) if n <= MAX_F_KEY => KeyCode::F(n),
            _ => return None,
        };
        if matches!(code, KeyCode::Char(_)) {
            mods.remove(KeyModifiers::SHIFT);
        }
        Some(Self { code, mods })
    }

    pub fn code(self) -> KeyCode {
        self.code
    }

    /// No modifier beyond the character itself.
    pub fn is_plain(self) -> bool {
        self.mods.is_empty()
    }

    /// The character a text input takes as typing.
    pub fn typed(self) -> Option<char> {
        let KeyCode::Char(c) = self.code else { return None };
        self.mods.is_empty().then_some(c)
    }
}

impl FromStr for Key {
    type Err = String;

    fn from_str(spelled: &str) -> Result<Self, String> {
        // A trailing `+` is the plus key itself: `+`, `ctrl++`.
        let (prefix, name) = match spelled.strip_suffix("++") {
            Some(prefix) => (Some(prefix), "+"),
            None if spelled == "+" => (None, "+"),
            None => match spelled.rsplit_once('+') {
                Some((prefix, name)) => (Some(prefix), name),
                None => (None, spelled),
            },
        };
        let mut mods = KeyModifiers::NONE;
        for modifier in prefix.into_iter().flat_map(|prefix| prefix.split('+')) {
            let flag = match modifier {
                "ctrl" => KeyModifiers::CONTROL,
                "alt" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                _ => return Err(format!("`{modifier}` is not a modifier (ctrl, alt, shift)")),
            };
            if mods.contains(flag) {
                return Err(format!("`{modifier}` appears twice"));
            }
            mods.insert(flag);
        }
        let code = parse_code(name)?;
        reachable(code, mods)?;
        Ok(Self { code, mods })
    }
}

fn parse_code(name: &str) -> Result<KeyCode, String> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return if c.is_whitespace() || c.is_control() {
            Err("write a blank key as `space`".to_owned())
        } else {
            Ok(KeyCode::Char(c))
        };
    }
    if name == "esc" {
        return Err("`esc` is fixed: it closes and goes back".to_owned());
    }
    if let Some(&(_, code)) = NAMED.iter().find(|(named, _)| *named == name) {
        return Ok(code);
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
        && (1..=MAX_F_KEY).contains(&n)
    {
        return Ok(KeyCode::F(n));
    }
    Err(format!("`{name}` is not a key"))
}

/// Refuses keys a terminal in its legacy encoding cannot send apart from others
/// [code: crossterm-0.29.0/src/event/sys/unix/parse.rs:92-133].
fn reachable(code: KeyCode, mods: KeyModifiers) -> Result<(), String> {
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let shift = mods.contains(KeyModifiers::SHIFT);
    match code {
        // Typed characters already carry shift.
        KeyCode::Char(' ') if shift => Err("`shift+space` arrives as `space`".to_owned()),
        KeyCode::Char(_) if shift => {
            Err("write the shifted character itself, e.g. `G` or `?`".to_owned())
        }
        // Control turns a letter into one of 26 bytes; `\t` and `\r` are Tab and Enter.
        KeyCode::Char('i' | 'm') if ctrl => {
            Err("`ctrl+i` and `ctrl+m` arrive as `tab` and `enter`".to_owned())
        }
        KeyCode::Char(c) if ctrl && c.is_ascii_uppercase() => {
            Err("`ctrl` with an uppercase letter arrives as the lowercase one".to_owned())
        }
        KeyCode::Char(c) if ctrl && !(c.is_ascii_lowercase() || c == ' ') => {
            Err("`ctrl` combines only with a lowercase letter or `space`".to_owned())
        }
        KeyCode::Tab if mods - KeyModifiers::SHIFT != KeyModifiers::NONE => {
            Err("`tab` takes only `shift`".to_owned())
        }
        KeyCode::Enter | KeyCode::Backspace if mods - KeyModifiers::ALT != KeyModifiers::NONE => {
            Err("`enter` and `backspace` take only `alt`".to_owned())
        }
        _ => Ok(()),
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (flag, name) in [
            (KeyModifiers::CONTROL, "ctrl+"),
            (KeyModifiers::ALT, "alt+"),
            (KeyModifiers::SHIFT, "shift+"),
        ] {
            if self.mods.contains(flag) {
                f.write_str(name)?;
            }
        }
        match self.code {
            KeyCode::Char(c) if c != ' ' => write!(f, "{c}"),
            KeyCode::F(n) => write!(f, "f{n}"),
            KeyCode::Esc => f.write_str("esc"),
            code => {
                let name = NAMED.iter().find(|(_, named)| *named == code).map(|(name, _)| *name);
                f.write_str(name.unwrap_or("?"))
            }
        }
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let spelled = String::deserialize(deserializer)?;
        spelled.parse().map_err(|err| de::Error::custom(format!("key `{spelled}`: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn event(code: KeyCode, mods: KeyModifiers) -> Key {
        Key::from_event(KeyEvent::new(code, mods)).unwrap()
    }

    #[test]
    fn altgr_compositions_type_and_chords_do_not() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        for c in ['@', '{', '[', ']', '}', '\\', '|', '~'] {
            assert_eq!(event(KeyCode::Char(c), altgr).typed(), Some(c));
        }
        assert_eq!(event(KeyCode::Char('€'), altgr).typed(), Some('€'));
        assert_eq!(event(KeyCode::Char('a'), altgr).typed(), None);
        assert_eq!(event(KeyCode::Char(' '), altgr).typed(), None);
        assert_eq!(event(KeyCode::Char('['), altgr), "[".parse().unwrap());
        assert_eq!(event(KeyCode::Char('@'), KeyModifiers::CONTROL).typed(), None);
        assert_eq!(event(KeyCode::Char('A'), KeyModifiers::SHIFT).typed(), Some('A'));
    }

    #[test]
    fn spellings_round_trip() {
        for spelled in [
            "q",
            "G",
            "?",
            "+",
            "space",
            "ctrl+r",
            "alt+X",
            "ctrl+alt+space",
            "shift+tab",
            "ctrl+shift+left",
            "pageup",
            "f5",
            "alt+enter",
        ] {
            assert_eq!(spelled.parse::<Key>().unwrap().to_string(), spelled);
        }
    }

    #[test]
    fn unreachable_or_misspelled_keys_are_refused() {
        for spelled in [
            "ctrl+i",
            "ctrl+m",
            "ctrl+[",
            "ctrl++",
            "ctrl+R",
            "ctrl+1",
            "shift+g",
            "shift+?",
            "shift+space",
            "ctrl+tab",
            "ctrl+enter",
            "esc",
            "f13",
            "hyper+a",
            "ctrl+ctrl+a",
            "",
            " ",
        ] {
            assert!(spelled.parse::<Key>().is_err(), "{spelled}");
        }
    }

    #[test]
    fn events_meet_their_spelling() {
        let cases = [
            // Legacy unix encoding.
            (event(KeyCode::Char('G'), KeyModifiers::SHIFT), "G"),
            (event(KeyCode::Char('?'), KeyModifiers::NONE), "?"),
            (event(KeyCode::BackTab, KeyModifiers::SHIFT), "shift+tab"),
            (event(KeyCode::Char('r'), KeyModifiers::CONTROL), "ctrl+r"),
            // Windows.
            (event(KeyCode::Char('?'), KeyModifiers::SHIFT), "?"),
            (event(KeyCode::Char('R'), KeyModifiers::CONTROL | KeyModifiers::SHIFT), "ctrl+r"),
        ];
        for (key, spelled) in cases {
            assert_eq!(key, spelled.parse().unwrap(), "{spelled}");
        }
    }
}
