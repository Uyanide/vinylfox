//! The cover square; without a picture, a record drawn in half blocks stands in for one.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::ui::theme::Theme;

/// Radii of the record as shares of its own: the label hole, and the groove-free ring
/// around the label.
const HOLE: f32 = 0.125;
const LABEL_EDGE: (f32, f32) = (0.23, 0.375);

/// Draws the record over `area`, two half-block pixels per cell row so the pixels are
/// about square; scaled to any size, details fade as it shrinks.
pub fn placeholder(frame: &mut Frame, area: Rect, theme: Theme) {
    let (width, height) = (f32::from(area.width), f32::from(area.height) * 2.0);
    let (cx, cy) = ((width - 1.0) / 2.0, (height - 1.0) / 2.0);
    let radius = width.min(height) / 2.0 - 0.4;
    let inked = |x: u16, y: u16| {
        let r = (f32::from(x) - cx).hypot(f32::from(y) - cy) / radius;
        r <= 1.0 && r > HOLE && !(LABEL_EDGE.0 < r && r < LABEL_EDGE.1)
    };
    for row in 0..area.height {
        let text: String = (0..area.width)
            .map(|x| match (inked(x, row * 2), inked(x, row * 2 + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            })
            .collect();
        let cells = Rect { y: area.y + row, height: 1, ..area };
        frame.render_widget(Line::styled(text, theme.placeholder()), cells);
    }
}
