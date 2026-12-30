//! Bindable actions with their default keys, and the keymap the config makes of them.
//!
//! Each action belongs to one scope, which is also its config table
//! (`[keybindings.<scope>]`); an override replaces all default keys of its action.
//!
//! A binding is one key, never a sequence such as `gg`, which would need a timeout.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use serde::{Deserialize, Deserializer, de};
use toml::Spanned;

use crate::key::Key;

/// Fixed while typing a search query so a custom printable binding can still be typed.
pub const SOURCE_KEY: &str = "ctrl+t";

/// Declares the scopes, their actions and default keys, and the config tables overriding
/// them; one row per action.
macro_rules! table {
    ($($scope:ident: $Scope:ident, $Overrides:ident {
        $($name:ident: $Action:ident [$($key:expr),*],)*
    })*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Scope { $($Scope,)* }

        impl Scope {
            pub const ALL: &[Self] = &[$(Self::$Scope,)*];

            pub fn name(self) -> &'static str {
                match self { $(Self::$Scope => stringify!($scope),)* }
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Action { $($($Action,)*)* }

        impl Action {
            /// In table order, which the help follows.
            pub const ALL: &[Self] = &[$($(Self::$Action,)*)*];

            pub fn scope(self) -> Scope {
                match self { $($(Self::$Action => Scope::$Scope,)*)* }
            }

            /// Its key in the config table of its scope.
            pub fn name(self) -> &'static str {
                match self { $($(Self::$Action => stringify!($name),)*)* }
            }

            fn defaults(self) -> &'static [&'static str] {
                match self { $($(Self::$Action => &[$($key),*],)*)* }
            }
        }

        /// `[keybindings]`: per scope, the actions whose keys the user set.
        #[derive(Debug, Default, Deserialize)]
        #[serde(default)]
        pub struct KeybindingsConfig { $($scope: $Overrides,)* }

        impl KeybindingsConfig {
            fn get(&self, action: Action) -> Option<&Spanned<Keys>> {
                match action { $($(Action::$Action => self.$scope.$name.as_ref(),)*)* }
            }
        }

        $(
            #[derive(Debug, Default, Deserialize)]
            #[serde(default)]
            struct $Overrides { $($name: Option<Spanned<Keys>>,)* }
        )*
    };
}

table! {
    global: Global, GlobalOverrides {
        page_play: PagePlay ["1"],
        page_queue: PageQueue ["2"],
        page_search: PageSearch ["3"],
        page_playlists: PagePlaylists ["4"],
        page_discover: PageDiscover ["6"],
        page_local: PageLocal ["5"],
        quit: Quit ["q"],
        detach: Detach ["Q"],
        redraw: Redraw ["ctrl+l"],
        help: Help ["?"],
        settings: Settings [","],
        // Not `space`, which selects in lists and dialogs.
        play_pause: PlayPause ["p"],
        reload_audio: ReloadAudio ["ctrl+r"],
        next: Next [">"],
        previous: Previous ["<"],
        seek_backward: SeekBackward ["left"],
        seek_forward: SeekForward ["right"],
        volume_down: VolumeDown ["-"],
        volume_up: VolumeUp ["=", "+"],
        shuffle: Shuffle ["s"],
        repeat: Repeat ["r"],
        like: Like ["l"],
        lyrics: Lyrics ["y"],
        lyrics_previous: LyricsPrevious ["["],
        lyrics_next: LyricsNext ["]"],
        lyrics_earlier: LyricsEarlier ["("],
        lyrics_later: LyricsLater [")"],
    }
    list: List, ListOverrides {
        up: Up ["up", "k"],
        down: Down ["down", "j"],
        first: First ["home", "g"],
        last: Last ["end", "G"],
        page_up: PageUp ["pageup", "ctrl+u"],
        page_down: PageDown ["pagedown", "ctrl+d"],
        select: Select ["space"],
        confirm: Confirm ["enter"],
    }
    queue: Queue, QueueOverrides {
        add_next: AddNext ["a"],
        remove_next: RemoveNext ["d", "delete"],
        switch_pane: SwitchPane ["tab"],
        locate: Locate ["c"],
        add_to_playlist: QueueAddTo ["A"],
        leave_station: LeaveStation ["x"],
        clear: ClearQueue ["C"],
    }
    search: Search, SearchOverrides {
        search: Search ["/"],
        switch_source: SwitchSource [SOURCE_KEY],
        expand: Expand ["v"],
        add_next: SearchNext ["a"],
        add_to_playlist: SearchAddTo ["A"],
    }
    discover: Discover, DiscoverOverrides {
        refresh: DiscoverRefresh ["u"],
        switch_pane: DiscoverSwitch ["tab"],
        switch_source: DiscoverSource [SOURCE_KEY],
        add_next: DiscoverNext ["a"],
        add_to_playlist: DiscoverAddTo ["A"],
    }
    playlists: Playlists, PlaylistsOverrides {
        refresh: RefreshLibrary ["u"],
        switch_pane: PlaylistsSwitch ["tab"],
        create: CreatePlaylist ["n"],
        rename: RenamePlaylist ["e"],
        delete: Delete ["d", "delete"],
        move_down: MoveDown ["J"],
        move_up: MoveUp ["K"],
        add_next: PushEntry ["a"],
        add_to_playlist: EntryAddTo ["A"],
    }
    local: Local, LocalOverrides {
        filter: Filter ["f"],
        save_smart: SaveSmart ["w"],
        add_next: PushTrack ["a"],
        add_to_playlist: LocalAddTo ["A"],
        relink: Relink ["e"],
        reset_lyrics: ResetLyrics ["R"],
        rescan: Rescan ["u"],
    }
    lyrics: LyricsOverlay, LyricsOverrides {
        search: LyricsSearch ["/"],
        switch_source: LyricsSource [SOURCE_KEY],
        reload: LyricsReload ["u"],
        close: LyricsClose ["y"],
    }
    settings: SettingsOverlay, SettingsOverrides {
        switch_pane: SettingsSwitch ["tab"],
        previous: Decrease ["left"],
        next: Increase ["right"],
        close: SettingsClose [","],
        add: SettingsAdd ["a"],
        delete: SettingsDelete ["d","delete"],
    }
    help: HelpOverlay, HelpOverrides {
        search: HelpSearch ["/"],
        close: HelpClose ["?"],
    }
    filter: FilterOverlay, FilterOverrides {
        switch_pane: FilterSwitch ["tab"],
        search: FilterSearch ["/"],
        exclude: FilterExclude ["x"],
        clear: FilterClear ["c"],
        clear_all: FilterClearAll ["C"],
        close: FilterClose ["f"],
    }
}

impl Scope {
    /// Whether one key may act in both scopes, so one of them must not bind it.
    ///
    /// Global and list keys mean one thing everywhere, except that global keys do not act
    /// while an overlay is open.
    fn overlaps(self, other: Self) -> bool {
        let global = |a: Self, b: Self| a == Self::Global && !b.is_overlay();
        self == other
            || self == Self::List
            || other == Self::List
            || global(self, other)
            || global(other, self)
    }

    pub fn is_overlay(self) -> bool {
        matches!(
            self,
            Self::LyricsOverlay | Self::HelpOverlay | Self::FilterOverlay | Self::SettingsOverlay
        )
    }
}
impl Action {
    /// Its config key, e.g. `keybindings.global.next`.
    pub fn config_key(self) -> String {
        format!("keybindings.{}.{}", self.scope().name(), self.name())
    }
}

/// One key or a list of them; `[]` leaves the action unbound.
#[derive(Debug)]
struct Keys(Vec<Key>);

impl Keys {
    fn as_slice(&self) -> &[Key] {
        &self.0
    }
}

/// By hand: an untagged enum would hide why a key name is wrong.
impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Keys;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a key or a list of keys")
            }

            fn visit_str<E: de::Error>(self, spelled: &str) -> Result<Keys, E> {
                Key::deserialize(de::value::StrDeserializer::new(spelled))
                    .map(|key| Keys(vec![key]))
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Keys, A::Error> {
                let mut keys = Vec::new();
                while let Some(key) = seq.next_element()? {
                    keys.push(key);
                }
                Ok(Keys(keys))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// Two actions whose scopes overlap share a key.
#[derive(Debug)]
pub struct Conflict {
    pub key: Key,
    pub actions: [Action; 2],
    /// Where the config sets the keys of one of them.
    pub span: Range<usize>,
}

/// The effective bindings.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap {
    keys: HashMap<Action, Vec<Key>>,
    actions: HashMap<(Scope, Key), Action>,
}

impl Keymap {
    /// Applies `config` over the defaults; fails on the first two actions sharing a key.
    pub fn build(config: &KeybindingsConfig) -> Result<Self, Conflict> {
        let mut keys = HashMap::new();
        for &action in Action::ALL {
            let mut bound: Vec<Key> = match config.get(action) {
                Some(keys) => keys.get_ref().as_slice().to_vec(),
                None => action.defaults().iter().map(|key| default_key(key)).collect(),
            };
            let mut seen = Vec::new();
            bound.retain(|key| {
                !seen.contains(key) && {
                    seen.push(*key);
                    true
                }
            });
            keys.insert(action, bound);
        }
        // Checked in table order, so the reported pair is stable.
        let mut actions = HashMap::new();
        for (i, &action) in Action::ALL.iter().enumerate() {
            for &other in &Action::ALL[..i] {
                if !action.scope().overlaps(other.scope()) {
                    continue;
                }
                if let Some(&key) = keys[&action].iter().find(|key| keys[&other].contains(key)) {
                    let span = [action, other]
                        .iter()
                        .find_map(|&each| config.get(each).map(Spanned::span))
                        .unwrap_or(0..0);
                    return Err(Conflict { key, actions: [other, action], span });
                }
            }
            for &key in &keys[&action] {
                actions.insert((action.scope(), key), action);
            }
        }
        Ok(Self { keys, actions })
    }

    /// The action `key` triggers in `scope`.
    pub fn action(&self, scope: Scope, key: Key) -> Option<Action> {
        self.actions.get(&(scope, key)).copied()
    }

    /// The keys bound to `action`, first the one hints show.
    pub fn keys(&self, action: Action) -> &[Key] {
        self.keys.get(&action).map_or(&[], Vec::as_slice)
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Self::build(&KeybindingsConfig::default()).expect("the default keys do not conflict")
    }
}

fn default_key(spelled: &str) -> Key {
    spelled.parse().unwrap_or_else(|err| panic!("default key `{spelled}`: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keymap(src: &str) -> Result<Keymap, Conflict> {
        #[derive(Deserialize)]
        struct File {
            keybindings: KeybindingsConfig,
        }
        Keymap::build(&toml::from_str::<File>(src).unwrap().keybindings)
    }

    #[test]
    fn defaults_parse_and_do_not_conflict() {
        let keymap = Keymap::default();
        assert_eq!(keymap.action(Scope::Global, default_key("p")), Some(Action::PlayPause));
        assert_eq!(keymap.action(Scope::Global, default_key("<")), Some(Action::Previous));
        assert_eq!(keymap.action(Scope::Global, default_key(">")), Some(Action::Next));
        assert_eq!(keymap.action(Scope::List, default_key("space")), Some(Action::Select));
        assert_eq!(keymap.action(Scope::HelpOverlay, default_key("?")), Some(Action::HelpClose));
    }

    #[test]
    fn overrides_replace_and_unbind() {
        let keymap =
            keymap("[keybindings.global]\nnext = [\"N\", \"N\"]\nquit = []\n").ok().unwrap();
        assert_eq!(keymap.keys(Action::Next), [default_key("N")]);
        assert_eq!(keymap.action(Scope::Global, default_key(">")), None);
        assert!(keymap.keys(Action::Quit).is_empty());
    }

    #[test]
    fn overlapping_scopes_conflict() {
        let conflict = keymap("[keybindings.local]\nrescan = \">\"\n").unwrap_err();
        assert_eq!(conflict.actions, [Action::Next, Action::Rescan]);
        assert_eq!(conflict.span.len(), 3);
        assert!(
            keymap("[keybindings.help]\nsearch = \"j\"\n").is_err(),
            "list keys act in overlays"
        );
        assert!(keymap("[keybindings.help]\nsearch = \">\"\n").is_ok(), "global keys do not");
    }
}
