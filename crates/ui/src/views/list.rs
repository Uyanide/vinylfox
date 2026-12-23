//! A cursor over a list's rows and the window of them shown, for every page's list.
//!
//! Rows are counted, never held: a page tells which of them the cursor may rest on.

use std::ops::Range;

use crate::views::keys::Action;

#[derive(Debug, Clone, Default)]
pub struct List {
    /// The row under the cursor.
    selected: usize,
    /// First row shown.
    offset: usize,
    /// Rows the last draw had room for; paging moves by it.
    viewport: usize,
    /// Put the window around the cursor at the next `window`, which knows its height.
    center: bool,
}

impl List {
    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn select(&mut self, at: usize) {
        self.selected = at;
    }

    /// Moves the cursor onto a row `selectable` takes, the nearest after it first; for an
    /// empty or headers-only list it stays.
    pub fn settle(&mut self, len: usize, selectable: impl Fn(usize) -> bool) {
        let at = self.selected.min(len.saturating_sub(1));
        if let Some(found) = forward(at, len, &selectable).or_else(|| back(at, len, &selectable)) {
            self.selected = found;
        }
    }

    /// Moves the cursor for a list action over `len` rows; `false` for other actions.
    pub fn act(&mut self, action: Action, len: usize, selectable: impl Fn(usize) -> bool) -> bool {
        let page = self.viewport.max(1);
        let at = self.selected;
        let found = match action {
            Action::Up => at.checked_sub(1).and_then(|from| back(from, len, &selectable)),
            Action::Down => forward(at + 1, len, &selectable),
            Action::First => forward(0, len, &selectable),
            Action::Last => len.checked_sub(1).and_then(|last| back(last, len, &selectable)),
            Action::PageUp => {
                let to = at.saturating_sub(page);
                back(to, len, &selectable).or_else(|| forward(to, len, &selectable))
            }
            Action::PageDown => {
                let to = (at + page).min(len.saturating_sub(1));
                forward(to, len, &selectable).or_else(|| back(to, len, &selectable))
            }
            _ => return false,
        };
        if let Some(found) = found {
            self.selected = found;
        }
        true
    }

    /// The rows to draw in `height` rows: the window moves only as far as keeps the cursor
    /// in view, and never leaves blank rows below the last while more fit above.
    pub fn window(&mut self, len: usize, height: usize) -> Range<usize> {
        self.viewport = height;
        if std::mem::take(&mut self.center) {
            self.offset = self.selected.saturating_sub(height / 2);
        } else if self.selected < self.offset {
            self.offset = self.selected;
        } else if height > 0 && self.selected >= self.offset + height {
            self.offset = self.selected + 1 - height;
        }
        self.offset = self.offset.min(len.saturating_sub(height));
        self.offset..(self.offset + height).min(len)
    }

    /// Puts the cursor on `at` with the window around it, as when a list is opened there.
    pub fn center(&mut self, at: usize) {
        self.selected = at;
        self.center = true;
    }
}

/// The first selectable row from `from` on.
fn forward(from: usize, len: usize, selectable: impl Fn(usize) -> bool) -> Option<usize> {
    (from..len).find(|&at| selectable(at))
}

/// The last selectable row up to `from`; a cursor left past the end of a shrunk list
/// starts from the last row.
fn back(from: usize, len: usize, selectable: impl Fn(usize) -> bool) -> Option<usize> {
    (0..len.min(from + 1)).rev().find(|&at| selectable(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows 0 and 5 are headers.
    fn selectable(at: usize) -> bool {
        at != 0 && at != 5
    }

    #[test]
    fn moves_skip_headers_and_stop_at_the_ends() {
        let mut list = List::default();
        list.settle(10, selectable);
        assert_eq!(list.selected(), 1);
        list.act(Action::Up, 10, selectable);
        assert_eq!(list.selected(), 1, "no row above but a header");
        list.select(4);
        list.act(Action::Down, 10, selectable);
        assert_eq!(list.selected(), 6);
        list.act(Action::Last, 10, selectable);
        list.act(Action::Down, 10, selectable);
        assert_eq!(list.selected(), 9);
    }

    #[test]
    fn window_follows_the_cursor_and_fills_the_view() {
        let mut list = List::default();
        assert_eq!(list.window(10, 4), 0..4);
        list.select(6);
        assert_eq!(list.window(10, 4), 3..7);
        list.act(Action::PageUp, 10, selectable);
        assert_eq!(list.selected(), 2);
        assert_eq!(list.window(10, 4), 2..6);
        list.select(9);
        assert_eq!(list.window(10, 20), 0..10, "a taller view shows all");
    }

    #[test]
    fn centers_before_the_first_draw() {
        let mut list = List::default();
        list.center(10);
        assert_eq!(list.window(20, 6), 7..13);
    }

    #[test]
    fn an_empty_list_asks_about_no_row() {
        let mut list = List::default();
        list.select(3);
        let none = |at| panic!("asked about row {at}");
        list.settle(0, none);
        for action in [Action::Up, Action::Down, Action::PageUp, Action::PageDown] {
            list.act(action, 0, none);
        }
    }
}
