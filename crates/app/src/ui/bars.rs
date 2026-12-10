//! Spectrum bars: one per band, eighth-block tops.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::ui::theme::Theme;

/// Cells of one bar, and of the gap between two.
const BAR_WIDTH: u16 = 2;
const BAR_GAP: u16 = 1;
/// A bar's top cell by eighths filled, from one to seven.
const PARTIAL: [char; 7] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇'];

/// Bars that fit `width`.
pub fn count(width: u16) -> usize {
    usize::from((width + BAR_GAP) / (BAR_WIDTH + BAR_GAP))
}

/// Draws `levels` (`0.0..=1.0`) as bars standing on `area`'s bottom, centered across it.
pub fn draw(frame: &mut Frame, area: Rect, levels: &[f32], theme: Theme) {
    let bars = u16::try_from(levels.len()).unwrap_or(u16::MAX);
    let used = (bars * (BAR_WIDTH + BAR_GAP)).saturating_sub(BAR_GAP);
    let left = area.x + area.width.saturating_sub(used) / 2;
    let eighths: Vec<u32> = levels
        .iter()
        .map(|level| (level.clamp(0.0, 1.0) * f32::from(area.height) * 8.0).round() as u32)
        .collect();
    for row in 0..area.height {
        // Eighths below this row, counted from the bottom.
        let below = u32::from(area.height - 1 - row) * 8;
        let mut text = String::new();
        for (i, &filled) in eighths.iter().enumerate() {
            if i > 0 {
                text.extend(std::iter::repeat_n(' ', usize::from(BAR_GAP)));
            }
            let cell = match filled.saturating_sub(below) {
                0 => ' ',
                part @ 1..8 => PARTIAL[part as usize - 1],
                _ => '█',
            };
            text.extend(std::iter::repeat_n(cell, usize::from(BAR_WIDTH)));
        }
        let cells = Rect::new(left, area.y + row, used.min(area.width), 1);
        frame.render_widget(Line::styled(text, theme.meter()), cells);
    }
}
