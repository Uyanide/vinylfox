//! Spectrum bars: one per band, eighth-block tops.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::views::theme::Theme;

/// Cells of one bar, and of the gap between two.
const BAR_WIDTH: u16 = 2;
const BAR_GAP: u16 = 1;
/// A bar's top cell by eighths filled, from one to seven.
const PARTIAL: [char; 7] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇'];
/// A cell filled to the top.
const FULL: char = '█';
/// A peak marker: bottom (`▁`), middle (`─`) or top (`▔`) of its cell.
const PEAK_LOW: char = '▁';
const PEAK_MID: char = '─';
const PEAK_HIGH: char = '▔';
/// The bottom cell of a band with nothing to show.
const FLOOR: char = '▁';

/// Bars that fit `width`.
pub fn count(width: u16) -> usize {
    usize::from((width + BAR_GAP) / (BAR_WIDTH + BAR_GAP))
}

/// Draws `levels` (`0.0..=1.0`) as bars standing on `area`'s bottom, centered across it,
/// each with a 3-tier marker at its `peaks` level in any empty cell above the bar.
///
/// A band with nothing to show keeps a floor cell, so the bars always span their width.
pub fn draw(frame: &mut Frame, area: Rect, levels: &[f32], peaks: &[f32], theme: Theme) {
    let bars = u16::try_from(levels.len()).unwrap_or(u16::MAX);
    let used = (bars * (BAR_WIDTH + BAR_GAP)).saturating_sub(BAR_GAP);
    let left = area.x + area.width.saturating_sub(used) / 2;
    let to_eighths =
        |level: f32| (level.clamp(0.0, 1.0) * f32::from(area.height) * 8.0).round() as u32;
    let eighths: Vec<u32> = levels.iter().copied().map(to_eighths).collect();
    // Placed in the peak's true cell, hidden when the bar reaches into that cell.
    let marks: Vec<Option<(u32, char)>> = eighths
        .iter()
        .zip(peaks.iter().copied().chain(std::iter::repeat(0.0)))
        .map(|(&bar, peak)| {
            let e = to_eighths(peak);
            let cell = e.checked_sub(1)? / 8;
            if cell < bar.div_ceil(8) {
                return None;
            }
            let glyph = match (e - 1) % 8 {
                0..=2 => PEAK_LOW,
                3..=5 => PEAK_MID,
                _ => PEAK_HIGH,
            };
            Some((cell, glyph))
        })
        .collect();
    if eighths.iter().all(|&level| level == 0) && marks.iter().all(Option::is_none) {
        return;
    }
    let gap = " ".repeat(usize::from(BAR_GAP));
    for row in 0..area.height {
        // Eighths below this row, counted from the bottom.
        let below = u32::from(area.height - 1 - row) * 8;
        let mut spans = Vec::with_capacity(eighths.len() * 2);
        for (i, (&filled, mark)) in eighths.iter().zip(&marks).enumerate() {
            if i > 0 {
                spans.push(Span::raw(gap.clone()));
            }
            let (cell, style) = match (*mark, filled.saturating_sub(below)) {
                (Some((cell, glyph)), _) if cell == below / 8 => (glyph, theme.meter_peak()),
                (_, 0) if below == 0 => (FLOOR, theme.meter_track()),
                (_, 0) => (' ', theme.meter()),
                (_, part @ 1..8) => (PARTIAL[part as usize - 1], theme.meter()),
                _ => (FULL, theme.meter()),
            };
            spans.push(Span::styled(cell.to_string().repeat(usize::from(BAR_WIDTH)), style));
        }
        let cells = Rect::new(left, area.y + row, used.min(area.width), 1);
        frame.render_widget(Line::from(spans), cells);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    /// The bars as text, top row first.
    fn render(levels: &[f32], peaks: &[f32]) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(5, 3)).unwrap();
        terminal.draw(|frame| draw(frame, frame.area(), levels, peaks, Theme::new(4))).unwrap();
        let buffer = terminal.backend().buffer();
        (0..3).map(|y| (0..5).map(|x| buffer[(x, y)].symbol()).collect::<String>()).collect()
    }

    #[test]
    fn idle_spectrum_is_blank() {
        assert_eq!(render(&[0.0, 0.0], &[]), ["     "; 3]);
    }

    #[test]
    fn markers_sit_in_their_true_cell_and_hide_when_sharing_a_cell_with_the_bar() {
        assert_eq!(render(&[1.0, 0.0], &[1.0, 0.0]), ["██   ", "██   ", "██ ▁▁"]);
        assert_eq!(render(&[1.0 / 3.0, 0.0], &[10.0 / 24.0, 0.0]), ["     ", "▁▁   ", "██ ▁▁"]);
        assert_eq!(render(&[0.25, 0.0], &[1.0, 0.0]), ["▔▔   ", "     ", "▆▆ ▁▁"]);
        assert_eq!(render(&[0.25, 0.0], &[0.875, 0.0]), ["──   ", "     ", "▆▆ ▁▁"]);
    }
}
