//! Actions shared by track lists.

use provider::{TrackInfo, TrackRef};

use super::Done;
use super::chrome::Hint;
use super::keys::{Action, Keymap};
use super::overlay::{AddTo, Overlay};
use super::{Outcome, strings};
use crate::action::{Command, Snapshot};
use crate::library::index::Mark;
use crate::rows::TrackRow;

pub fn can_relink(row: Option<&TrackRow>) -> bool {
    matches!(row.and_then(|r| r.mark), Some(Mark::Missing | Mark::Broken | Mark::Outside))
}

pub fn can_push(row: Option<&TrackRow>) -> bool {
    !matches!(row.and_then(|r| r.mark), Some(Mark::Missing | Mark::Broken | Mark::Unsupported))
}

pub fn push(row: Option<&TrackRow>, track: TrackRef, info: Option<TrackInfo>) -> Done {
    if can_push(row) {
        Done::Page(Outcome::Run(Command::PushTrack(track, info.map(Snapshot))))
    } else {
        Done::Refuse(strings::NOT_PUSHABLE)
    }
}

/// Even a missing track keeps its playlist references through relinking.
pub fn add(picker: AddTo) -> Done {
    Done::Open(Box::new(Overlay::AddTo(picker)))
}

pub fn hints(
    row: Option<&TrackRow>,
    keys: &Keymap,
    push: Action,
    add: Option<Action>,
) -> [Option<Hint>; 2] {
    [
        Hint::of(keys, push, strings::action(push)).filter(|_| can_push(row)),
        add.and_then(|action| Hint::of(keys, action, strings::ADD_TO_PLAYLIST)),
    ]
}
