//! Spectrum bars: one per band, eighth-block tops.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::ui::theme::Theme;

/// Cells of one bar, and of the gap between two.
const BAR_WIDTH: u16 = 2;
const BAR_GAP: u16 = 1;
/// A bar's top cell by eighths filled, from one to seven.
const PARTIAL: [char; 7] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇'];
/// A cell filled to the top.
const FULL: char = '█';
/// A peak marker: a lid on the cell boundary just above the peak.
const PEAK: char = '▁';
/// The bottom cell of a band with nothing to show.
const FLOOR: char = '▁';

/// Bars that fit `width`.
pub fn count(width: u16) -> usize {
    usize::from((width + BAR_GAP) / (BAR_WIDTH + BAR_GAP))
}

/// Draws `levels` (`0.0..=1.0`) as bars standing on `area`'s bottom, centered across it,
/// each with a marker at its `peaks` level above it.
///
/// A band with nothing to show keeps a floor cell, so the bars always span their width.
pub fn draw(frame: &mut Frame, area: Rect, levels: &[f32], peaks: &[f32], theme: Theme) {
    let bars = u16::try_from(levels.len()).unwrap_or(u16::MAX);
    let used = (bars * (BAR_WIDTH + BAR_GAP)).saturating_sub(BAR_GAP);
    let left = area.x + area.width.saturating_sub(used) / 2;
    // The top row is kept for markers, so a full bar still shows its marker.
    let bar_rows = area.height.saturating_sub(1);
    let to_eighths =
        |level: f32| (level.clamp(0.0, 1.0) * f32::from(bar_rows) * 8.0).round() as u32;
    let eighths: Vec<u32> = levels.iter().copied().map(to_eighths).collect();
    // The marker's cell, counted from the bottom: the one above the cell the peak reaches
    // into, which no bar below the peak can reach, so the marker never hides.
    let marks: Vec<Option<u32>> = peaks
        .iter()
        .copied()
        .map(|peak| Some(to_eighths(peak)).filter(|&eighths| eighths > 0).map(|e| e.div_ceil(8)))
        .chain(std::iter::repeat(None))
        .take(eighths.len())
        .collect();
    let gap = " ".repeat(usize::from(BAR_GAP));
    for row in 0..area.height {
        // Eighths below this row, counted from the bottom.
        let below = u32::from(area.height - 1 - row) * 8;
        let mut spans = Vec::with_capacity(eighths.len() * 2);
        for (i, (&filled, mark)) in eighths.iter().zip(&marks).enumerate() {
            if i > 0 {
                spans.push(Span::raw(gap.clone()));
            }
            let (cell, style) = match filled.saturating_sub(below) {
                _ if *mark == Some(below / 8) => (PEAK, theme.meter_peak()),
                0 if below == 0 => (FLOOR, theme.meter_track()),
                0 => (' ', theme.meter()),
                part @ 1..8 => (PARTIAL[part as usize - 1], theme.meter()),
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
    fn a_marker_shows_above_its_bar_even_when_the_bar_is_full() {
        assert_eq!(render(&[1.0, 0.0], &[1.0, 0.0]), ["▁▁   ", "██   ", "██ ▁▁"]);
        assert_eq!(render(&[0.25, 0.0], &[0.5, 0.0]), ["     ", "▁▁   ", "▄▄ ▁▁"]);
    }
}
