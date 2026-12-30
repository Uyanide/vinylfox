//! What the pointer can act on and where typed text goes: rebuilt by every draw, read in
//! between.

use std::time::{Duration, Instant};

use ratatui::layout::{Position, Rect};

use crate::views::key::Key;
use crate::views::keys::Action;

/// How soon a second click on the same row makes a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// Rows a list's cursor moves per wheel notch.
pub const WHEEL_ROWS: usize = 3;

/// What a click on a drawn element does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Runs the action, as its key would.
    Action(Action),
    /// Seeks the current track to where the click falls along the bar.
    Seek,
    /// The wheel acts on the whole area, a click on the visible text of one phrase.
    Lyrics,
    Phrase(usize),
    /// Sets the volume to where the click falls along the bar.
    Volume,
    /// A list's row, by its index in the list: a click puts the list's cursor there.
    Row(Pane, usize),
    /// A list's whole area, blank rows included: a click focuses the list.
    Pane(Pane),
    /// A key hint: a click focuses the list it acts on, if any, and presses the key.
    Hint(Option<Pane>, Key),
}

/// A list the pointer acts on, on a page or in an overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    NextUp,
    Queue,
    Playlists,
    Entries,
    Local,
    /// A group of Search's overview, by its index; also the one group a source shows alone.
    SearchGroup(usize),
    /// The tracks of a list opened on Search.
    SearchList,
    Directory,
    Preview,
    Picker,
    Relink,
    Lyrics,
    /// The categories of Settings.
    Categories,
    /// The settings of the chosen category, down to the description under them.
    SettingRows,
    /// The choices of a setting's pick editor.
    SettingPick,
    /// The entries of a setting's list editor.
    SettingList,
    Dimensions,
    Values,
    Help,
}

impl Pane {
    /// Whether a click on a row also toggles it, as `list.select` does; such a row takes no
    /// double click.
    pub fn toggles(self) -> bool {
        self == Self::Values
    }

    /// Whether a second click on a row confirms it. Confirming a list editor saves the whole
    /// list, whichever entry the clicks were on.
    pub fn confirms(self) -> bool {
        self != Self::SettingList
    }

    /// Whether the list lies in an overlay.
    pub fn in_overlay(self) -> bool {
        matches!(
            self,
            Self::Picker
                | Self::Lyrics
                | Self::Relink
                | Self::Dimensions
                | Self::Values
                | Self::Help
                | Self::Categories
                | Self::SettingRows
                | Self::SettingPick
                | Self::SettingList
        )
    }
}

impl Target {
    /// Whether it shows the pointer: hovered, or with the cell under it marked. Rows do not,
    /// as a reversed row would read as a second cursor.
    fn shows_pointer(self) -> bool {
        !matches!(self, Self::Row(..) | Self::Pane(_) | Self::Lyrics)
    }

    /// Whether it marks the cell under the pointer, so moving along it redraws.
    fn tracks_pointer(self) -> bool {
        matches!(self, Self::Seek | Self::Volume)
    }
}

/// The last click on a row, which a second one soon after on the same row makes double.
#[derive(Debug, Default)]
pub struct Clicks {
    last: Option<(Target, Instant)>,
}

impl Clicks {
    /// Takes a click on `target`; true when it completes a double click, which the next
    /// click does not continue.
    pub fn click(&mut self, target: Target, now: Instant) -> bool {
        let double = self
            .last
            .take()
            .is_some_and(|(last, at)| last == target && now.duration_since(at) < DOUBLE_CLICK);
        if !double {
            self.last = Some((target, now));
        }
        double
    }

    /// Ends a double click begun: any other input comes between, and may have changed what
    /// the row shows.
    pub fn forget(&mut self) {
        self.last = None;
    }
}

#[derive(Debug, Default)]
pub struct Targets {
    pub track: Option<provider::TrackRef>,
    pub item: Option<::queue::ItemId>,
    /// Windows drawn over the page this frame, which what is drawn after the frame (the cover
    /// image) has to leave clear.
    windows: Vec<Rect>,
    /// In drawing order; a later one lies on top, and `None` hides what lies under it.
    drawn: Vec<(Rect, Option<Target>)>,
    /// Where the pointer was last seen, if over the terminal.
    pointer: Option<Position>,
    /// The bar a press grabbed, until the release; it follows the pointer wherever it goes.
    grab: Option<Target>,
    /// While drawing beneath an overlay, suppress pointer feedback and caret reporting.
    inert: bool,
    /// The cell under the cursor of the input that takes typed text.
    caret: Option<Position>,
}

impl Targets {
    /// Starts a frame; `inert` while what is drawn until `cover` lies under an overlay.
    pub fn clear(&mut self, inert: bool) {
        self.windows.clear();
        self.drawn.clear();
        self.inert = inert;
        self.caret = None;
    }

    /// Records the cursor of a focused input, unless it lies under an overlay.
    pub fn set_caret(&mut self, at: Position) {
        if !self.inert {
            self.caret = Some(at);
        }
    }

    pub fn caret(&self) -> Option<Position> {
        self.caret
    }

    pub fn add(&mut self, area: Rect, target: Target) {
        self.drawn.push((area, Some(target)));
    }

    /// Hides what was drawn under `area`, as a window over it does: the pointer there acts on
    /// nothing.
    pub fn cover(&mut self, area: Rect) {
        self.drawn.push((area, None));
        self.inert = false;
    }

    /// Records a window drawn over the page: it hides what lies under it, from the pointer
    /// and from the cover image.
    pub fn window(&mut self, area: Rect) {
        self.windows.push(area);
        self.cover(area);
    }

    pub fn windows(&self) -> &[Rect] {
        &self.windows
    }

    /// The topmost target at `at`, with the area it was drawn in.
    pub fn at(&self, at: Position) -> Option<(Rect, Target)> {
        let &(area, target) = self.drawn.iter().rev().find(|(area, _)| area.contains(at))?;
        Some((area, target?))
    }

    /// Whether the pointer rests on `area` and holds no bar; elements drawn there look
    /// pressable.
    pub fn hovered(&self, area: Rect) -> bool {
        !self.inert && self.grab.is_none() && self.pointer.is_some_and(|at| area.contains(at))
    }

    /// The column of `area`, the bar `target` is drawn in, the pointer marks: the one it
    /// rests on, or while it holds the bar, the nearest to it.
    pub fn pointer_x(&self, area: Rect, target: Target) -> Option<u16> {
        let at = self.pointer.filter(|_| !self.inert)?;
        match self.grab {
            Some(grabbed) if grabbed == target => Some(nearest(area, at.x)),
            Some(_) => None,
            None => area.contains(at).then_some(at.x),
        }
    }

    /// Holds the bar `target` until `release`.
    pub fn grab(&mut self, target: Target) {
        self.grab = Some(target);
    }

    pub fn area(&self, target: Target) -> Option<Rect> {
        self.drawn.iter().rev().find(|(_, drawn)| *drawn == Some(target)).map(|&(area, _)| area)
    }

    /// The bar held, with where the last frame drew it: the frame shown is what the pointer
    /// acts on, a resize included. `None` while it holds none, or the frame drew no such bar.
    pub fn held(&self) -> Option<(Rect, Target)> {
        let target = self.grab?;
        Some((self.area(target)?, target))
    }

    /// Lets go of the bar held, giving it as `held` does.
    pub fn release(&mut self) -> Option<(Rect, Target)> {
        let held = self.held();
        self.grab = None;
        held
    }

    /// The column of the held bar the pointer marks.
    fn held_x(&self) -> Option<u16> {
        let (area, _) = self.held()?;
        self.pointer.map(|at| nearest(area, at.x))
    }

    /// The target at `at` that shows the pointer there.
    fn showing(&self, at: Option<Position>) -> Option<(Rect, Target)> {
        at.and_then(|at| self.at(at)).filter(|(_, target)| target.shows_pointer())
    }

    /// Moves the pointer; true when what is drawn under it changes:
    /// - it rests on a different target, or on another cell of one that marks it;
    /// - while it holds a bar, it marks another cell of that one, the only thing that shows
    ///   the pointer then.
    pub fn point(&mut self, at: Option<Position>) -> bool {
        if self.grab.is_some() {
            let before = self.held_x();
            self.pointer = at;
            return self.held_x() != before;
        }
        let before = self.showing(self.pointer);
        let moved = self.pointer != at;
        self.pointer = at;
        let after = self.showing(at);
        before != after || (moved && after.is_some_and(|(_, target)| target.tracks_pointer()))
    }
}

/// The column of `area` nearest to `x`.
fn nearest(area: Rect, x: u16) -> u16 {
    x.clamp(area.x, area.right().saturating_sub(1))
}

/// Where `x` falls along `area`, from 0.0 on its first cell to 1.0 on its last.
pub fn share(area: Rect, x: u16) -> f64 {
    let along = f64::from(x.saturating_sub(area.x));
    (along / f64::from(area.width.saturating_sub(1).max(1))).clamp(0.0, 1.0)
}

/// Where a click `share` along the progress bar seeks a track of `duration` to.
pub fn seek_to(duration: Duration, share: f64) -> Duration {
    Duration::from_secs_f64(duration.as_secs_f64() * share)
}

/// The volume percent a click `share` along the volume bar sets.
pub fn volume_percent(share: f64) -> u8 {
    (share * 100.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_topmost_drawn_wins_and_a_cover_hides_what_is_under_it() {
        let mut targets = Targets::default();
        targets.add(Rect::new(0, 0, 10, 1), Target::Seek);
        targets.add(Rect::new(2, 0, 2, 1), Target::Volume);
        targets.cover(Rect::new(6, 0, 4, 1));
        assert_eq!(targets.at(Position::new(0, 0)).map(|(_, t)| t), Some(Target::Seek));
        assert_eq!(targets.at(Position::new(3, 0)).map(|(_, t)| t), Some(Target::Volume));
        assert_eq!(targets.at(Position::new(7, 0)), None);
    }

    #[test]
    fn a_second_click_on_the_same_row_soon_after_is_double_once() {
        let mut clicks = Clicks::default();
        let row = |at| Target::Row(Pane::Local, at);
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        assert!(!clicks.click(row(1), start));
        assert!(!clicks.click(row(2), later(100)), "another row");
        assert!(clicks.click(row(2), later(200)));
        assert!(!clicks.click(row(2), later(300)), "a third click starts afresh");
        assert!(!clicks.click(row(2), later(300) + DOUBLE_CLICK), "too late");
    }

    #[test]
    fn a_held_bar_marks_the_cell_nearest_the_pointer_wherever_it_goes() {
        let mut targets = Targets::default();
        let (seek, volume) = (Rect::new(2, 0, 5, 1), Rect::new(0, 1, 10, 1));
        targets.add(seek, Target::Seek);
        targets.add(volume, Target::Volume);
        targets.grab(Target::Seek);
        targets.point(Some(Position::new(9, 3)));
        assert_eq!(targets.pointer_x(seek, Target::Seek), Some(6));
        assert_eq!(targets.pointer_x(volume, Target::Volume), None, "only the held bar");
        assert!(!targets.point(Some(Position::new(8, 0))), "the marked cell stays at the end");
        assert!(targets.point(Some(Position::new(0, 3))));
        assert_eq!(targets.pointer_x(seek, Target::Seek), Some(2));
    }

    #[test]
    fn moving_along_a_bar_redraws_but_along_a_control_does_not() {
        let mut targets = Targets::default();
        targets.add(Rect::new(0, 0, 10, 1), Target::Seek);
        targets.add(Rect::new(0, 1, 10, 1), Target::Action(Action::Next));
        targets.point(Some(Position::new(1, 0)));
        assert!(targets.point(Some(Position::new(2, 0))));
        targets.point(Some(Position::new(1, 1)));
        assert!(!targets.point(Some(Position::new(2, 1))));
    }
}
