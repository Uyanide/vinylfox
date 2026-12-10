//! What the pointer can act on: rebuilt by every draw, read by mouse events in between.

use std::time::Duration;

use ratatui::layout::{Position, Rect};

use crate::ui::keys::Action;

/// What a click on a drawn element does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Runs the action, as its key would.
    Action(Action),
    /// Seeks the current track to where the click falls along the bar.
    Seek,
    /// Sets the volume to where the click falls along the bar.
    Volume,
}

impl Target {
    /// Whether it marks the cell under the pointer, so moving along it redraws.
    fn tracks_pointer(self) -> bool {
        matches!(self, Self::Seek | Self::Volume)
    }
}

#[derive(Debug, Default)]
pub struct Targets {
    /// In drawing order; a later one lies on top, and `None` hides what lies under it.
    drawn: Vec<(Rect, Option<Target>)>,
    /// Where the pointer was last seen, if over the terminal.
    pointer: Option<Position>,
}

impl Targets {
    pub fn clear(&mut self) {
        self.drawn.clear();
    }

    pub fn add(&mut self, area: Rect, target: Target) {
        self.drawn.push((area, Some(target)));
    }

    /// Hides what was drawn under `area`, as a window over it does: the pointer there acts on
    /// nothing.
    pub fn cover(&mut self, area: Rect) {
        self.drawn.push((area, None));
    }

    /// The topmost target at `at`, with the area it was drawn in.
    pub fn at(&self, at: Position) -> Option<(Rect, Target)> {
        let &(area, target) = self.drawn.iter().rev().find(|(area, _)| area.contains(at))?;
        Some((area, target?))
    }

    /// Whether the pointer rests on `area`; elements drawn there look pressable.
    pub fn hovered(&self, area: Rect) -> bool {
        self.pointer_x(area).is_some()
    }

    /// The pointer's column when it rests on `area`.
    pub fn pointer_x(&self, area: Rect) -> Option<u16> {
        self.pointer.filter(|&at| area.contains(at)).map(|at| at.x)
    }

    /// Moves the pointer; true when what is drawn under it changes: it rests on a different
    /// target, or on another cell of one that marks it.
    pub fn point(&mut self, at: Option<Position>) -> bool {
        let before = self.pointer.and_then(|at| self.at(at));
        let moved = self.pointer != at;
        self.pointer = at;
        let after = at.and_then(|at| self.at(at));
        before != after || (moved && after.is_some_and(|(_, target)| target.tracks_pointer()))
    }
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
