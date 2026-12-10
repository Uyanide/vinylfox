//! What the pointer can act on: rebuilt by every draw, read by mouse events in between.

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

#[derive(Debug, Default)]
pub struct Targets {
    /// In drawing order; a later one lies on top.
    drawn: Vec<(Rect, Target)>,
    /// Where the pointer was last seen, if over the terminal.
    pointer: Option<Position>,
}

impl Targets {
    pub fn clear(&mut self) {
        self.drawn.clear();
    }

    pub fn add(&mut self, area: Rect, target: Target) {
        self.drawn.push((area, target));
    }

    /// The topmost target at `at`, with the area it was drawn in.
    pub fn at(&self, at: Position) -> Option<(Rect, Target)> {
        self.drawn.iter().rev().find(|(area, _)| area.contains(at)).copied()
    }

    /// Whether the pointer rests on `area`; elements drawn there look pressable.
    pub fn hovered(&self, area: Rect) -> bool {
        self.pointer.is_some_and(|at| area.contains(at))
    }

    /// Moves the pointer; true when it now rests on a different target.
    pub fn point(&mut self, at: Option<Position>) -> bool {
        let before = self.pointer.and_then(|at| self.at(at));
        self.pointer = at;
        let after = at.and_then(|at| self.at(at));
        before != after
    }
}

/// Where `x` falls along `area`, from 0.0 on its first cell to 1.0 on its last.
pub fn share(area: Rect, x: u16) -> f64 {
    let along = f64::from(x.saturating_sub(area.x));
    (along / f64::from(area.width.saturating_sub(1).max(1))).clamp(0.0, 1.0)
}
