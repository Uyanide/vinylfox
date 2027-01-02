//! A cursor over a list's rows and the window of them shown, for every page's list.
//!
//! Rows are counted, never held: a page tells which of them the cursor may rest on.

use std::ops::Range;

use crate::views::keys::Action;

/// Rows kept in view on either side of the cursor, as far as the list and the height allow.
const SCROLL_MARGIN: usize = 3;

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
    /// The cursor was put on its row by `select`, and has not moved since.
    placed: bool,
}

impl List {
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Puts the cursor on `at`, as a click does; a row in view stays where it is on screen.
    pub fn select(&mut self, at: usize) {
        // Pages put the cursor back on its own row between a move and its draw.
        self.placed |= at != self.selected;
        self.selected = at;
    }

    /// Moves the cursor to `at`, as when it carries its row along.
    pub fn move_to(&mut self, at: usize) {
        self.selected = at;
        self.placed = false;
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
            self.move_to(found);
        }
        true
    }

    /// The rows to draw in `height` rows: the window moves only as far as keeps the cursor
    /// `SCROLL_MARGIN` rows from its edges, and never leaves blank rows below the last while
    /// more fit above.
    pub fn window(&mut self, len: usize, height: usize) -> Range<usize> {
        self.window_with_margin(len, height, SCROLL_MARGIN)
    }

    /// `window` with a margin of its own.
    pub fn window_with_margin(&mut self, len: usize, height: usize, margin: usize) -> Range<usize> {
        self.viewport = height;
        let shown = (self.offset..self.offset + height).contains(&self.selected);
        // Scrolling under a click would put another row under the second click of a double.
        let margin =
            if self.placed && shown { 0 } else { margin.min(height.saturating_sub(1) / 2) };
        if std::mem::take(&mut self.center) {
            self.offset = self.selected.saturating_sub(height / 2);
        } else if self.selected < self.offset + margin {
            self.offset = self.selected.saturating_sub(margin);
        } else if height > 0 && self.selected + margin >= self.offset + height {
            self.offset = self.selected + margin + 1 - height;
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
        assert_eq!(list.window(10, 4), 4..8);
        list.act(Action::PageUp, 10, selectable);
        assert_eq!(list.selected(), 2);
        assert_eq!(list.window(10, 4), 1..5);
        list.select(9);
        assert_eq!(list.window(10, 20), 0..10, "a taller view shows all");
    }

    #[test]
    fn moves_keep_a_margin_up_to_the_ends_of_the_list() {
        for height in 1..12 {
            let mut list = List::default();
            let margin = SCROLL_MARGIN.min((height - 1) / 2);
            for action in [[Action::Down; 30], [Action::Up; 30]].concat() {
                list.act(action, 20, |_| true);
                let (at, shown) = (list.selected(), list.window(20, height));
                assert!(shown.contains(&at) && shown.len() == height);
                assert!(shown.start == 0 || at - shown.start >= margin, "{at}: {shown:?}");
                assert!(shown.end == 20 || shown.end - 1 - at >= margin, "{at}: {shown:?}");
            }
        }
    }

    #[test]
    fn a_click_at_the_edge_scrolls_nothing() {
        let mut list = List::default();
        list.window(20, 8);
        list.select(7);
        assert_eq!(list.window(20, 8), 0..8);
        list.act(Action::Down, 20, |_| true);
        list.select(8);
        assert_eq!(list.window(20, 8), 4..12, "put back on the row it moved to");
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
