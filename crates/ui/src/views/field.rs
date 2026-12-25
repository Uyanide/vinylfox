//! The visualizer behind the Play page: two glowing crests, one hanging from the top edge and
//! its mirror rising from the bottom, pushed toward the middle by what is heard.
//!
//! Bass sits on the page's vertical axis and treble at its sides, the left channel on the left.
//! Each band lags behind by its frequency, so transients travel outward.
//!
//! The field draws only into cells nothing else drew, and fades out near them.

use std::collections::VecDeque;
use std::time::Instant;

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

use crate::spectrum::Spectrum;
use crate::views::theme::{GROUP_GAP, Glow, LABEL_PADDING};

/// Bands per channel, from the axis outward.
const BANDS: usize = 32;
/// Before the inertia, a band falls from where it last rose along a parabola, reaching 0 after
/// `FALL_SECONDS`, and the result eases in with `EASE_SECONDS`.
///
/// Both are cava's: gravity at its default noise reduction and the integral
/// (`cavacore.c:447-469`).
///
/// Each takes out a jitter the inertia leaves even at its slowest, the crest twitching in
/// place: the fall holds against small dips, the easing makes a second low-pass stage.
const FALL_SECONDS: f32 = 0.336;
const EASE_SECONDS: f32 = 0.058;
/// A band rising by more than `SMALL_RISE` over what shows follows with a shorter inertia, from
/// `LARGE_RISE` on with `FAST_INERTIA_SHARE` of it.
///
/// Hits show sooner, while small changes, among them the jitter, keep the full smoothing. Much
/// shorter, and the crest jumps on hits.
const SMALL_RISE: f32 = 0.08;
const LARGE_RISE: f32 = 0.25;
const FAST_INERTIA_SHARE: f32 = 0.5;
/// The time constant the field follows the bands with: `MIN_INERTIA_SECONDS` at inertia 0,
/// `INERTIA_RANGE_SECONDS` more at 1.
const MIN_INERTIA_SECONDS: f32 = 1.0 / 30.0;
const INERTIA_RANGE_SECONDS: f32 = 7.0 / 30.0;
/// The page the travel and the blur are set for, in columns and rows: a 160x45 terminal's.
const FULL_WIDTH: f32 = 160.0;
const FULL_HEIGHT: f32 = 43.0;
/// At full width the outermost band lags the axis by
/// `BASE_TRAVEL_SECONDS / (MIN_SPEED + speed * SPEED_RANGE)`.
///
/// On a narrow page it lags by no less than `MIN_TRAVEL_SHARE` of that, so the outward motion
/// stays visible.
const BASE_TRAVEL_SECONDS: f32 = 0.4;
const MIN_SPEED: f32 = 0.5;
const SPEED_RANGE: f32 = 1.5;
const MIN_TRAVEL_SHARE: f32 = 0.45;
/// Gaussian blur across bands on a full page, in bands, how much wider it gets at most on a
/// steeper one, and where it is cut off, in sigmas.
const BLUR_SIGMA: f32 = 1.65;
const MAX_BLUR_SCALE: f32 = 2.0;
const BLUR_REACH: f32 = 3.0;
/// The deepest a crest reaches from its edge, as a share of the page height: `MIN_DEPTH` of it
/// at depth 0, all of it at 1.
const DEPTH_SHARE: f32 = 0.44;
const MIN_DEPTH: f32 = 0.25;
/// How steeply energy pushes the crest out and lights it.
const CREST_SLOPE: f32 = 1.65;
const STRENGTH_SLOPE: f32 = 3.0;
/// A crest's light: a bright rim, a Gaussian `FRONT_WIDTH` rows wide (sigma) carrying
/// `RIM_SHARE`, and a haze falling off exponentially over `MIN_GLOW + glow * GLOW_RANGE` rows.
const FRONT_WIDTH: f32 = 0.36;
const RIM_SHARE: f32 = 0.63;
const MIN_GLOW: f32 = 0.55;
const GLOW_RANGE: f32 = 2.6;
/// In the fade toward drawn cells, a column counts this much of a row, as cells are about twice
/// as tall as wide.
const COLUMN_WEIGHT: f32 = 0.5;
/// A blank run this short between drawn cells of a row belongs to them: the gaps between words
/// and between groups of controls, whose labels carry their padding blank.
const GAP: usize = (GROUP_GAP + 2 * LABEL_PADDING) as usize;
/// Bands below this are dark; a history of dark samples ends, and with it the animation.
const DARK: f32 = 1e-3;

/// How the field moves and fades, each `0.0..=1.0` but fade, in rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
    pub inertia: f32,
    pub depth: f32,
    pub speed: f32,
    /// How far the haze reaches beyond the rim; below 0.4 the crest looks cut out.
    pub glow: f32,
    /// Rows within which light fades out toward drawn cells.
    pub fade: f32,
}

/// Set by eye. Inertia is balanced against the fall, the easing and the rise thresholds, and depth
/// overlaps `ui.spectrum_gain`, so neither is a setting.
pub const TUNING: Tuning = Tuning { inertia: 0.5, depth: 0.3, speed: 0.8, glow: 0.55, fade: 4.0 };

impl Default for Tuning {
    fn default() -> Self {
        TUNING
    }
}

/// One band's smoothing over time.
#[derive(Debug, Clone, Copy, Default)]
struct Settling {
    /// Where the band last rose to, and how long it has fallen since.
    top: f32,
    falling: f32,
    eased: f32,
    /// The eased level behind the inertia.
    shown: f32,
}

impl Settling {
    /// Takes `measured` after `elapsed` seconds and returns the level to show; `inertia` is the
    /// time constant for small changes.
    fn follow(&mut self, measured: f32, elapsed: f32, inertia: f32) -> f32 {
        self.falling += elapsed;
        let t = self.falling / FALL_SECONDS;
        let mut fallen = self.top * (1.0 - t * t).max(0.0);
        if measured >= fallen {
            (self.top, self.falling, fallen) = (measured, 0.0, measured);
        }
        let rise = (fallen - self.shown - SMALL_RISE) / (LARGE_RISE - SMALL_RISE);
        let rise = rise.clamp(0.0, 1.0);
        let fast = rise * rise * (3.0 - 2.0 * rise);
        let inertia = inertia * (1.0 - (1.0 - FAST_INERTIA_SHARE) * fast);
        self.eased += (fallen - self.eased) * (1.0 - (-elapsed / EASE_SECONDS).exp());
        self.shown += (self.eased - self.shown) * (1.0 - (-elapsed / inertia).exp());
        self.shown
    }
}

/// The bands of both channels at one moment.
struct Sample {
    time: Instant,
    /// Left, then right.
    bands: [[f32; BANDS]; 2],
}

#[derive(Default)]
pub struct Field {
    /// Left and right, made for the engine's rate on first use.
    analysis: Option<[Spectrum; 2]>,
    heard: Vec<[f32; 2]>,
    channel: Vec<f32>,
    /// Left, then right.
    settling: [[Settling; BANDS]; 2],
    /// Newest first, back to the longest lag.
    history: VecDeque<Sample>,
    pub tuning: Tuning,
    /// Made for the accent of the frame that last drew the field.
    pub glow: Option<Glow>,
    /// Whether the last frame left any of the field visible.
    pub shown: bool,
}

impl Field {
    /// Follows what `engine` heard, or lets the field decay when it is `None`.
    ///
    /// Never reads ahead of what is heard: that would hide the lag rather than shorten it.
    pub fn advance(&mut self, engine: Option<&engine::Engine>, now: Instant) {
        if let Some(engine) = engine
            && self.analysis.as_ref().is_none_or(|[left, _]| left.rate() != engine.output_rate())
        {
            let rate = engine.output_rate();
            self.analysis = Some([Spectrum::new(rate), Spectrum::new(rate)]);
        }
        let Some(analysis) = &mut self.analysis else { return };
        if let Some(engine) = engine {
            self.heard.resize(analysis[0].window_len(), [0.0; 2]);
            engine.heard(&mut self.heard);
        }
        for (side, spectrum) in analysis.iter_mut().enumerate() {
            let heard = engine.map(|_| {
                self.channel.clear();
                self.channel.extend(self.heard.iter().map(|frame| frame[side]));
                self.channel.as_slice()
            });
            spectrum.update(heard, BANDS);
        }
        let still = analysis.iter().all(Spectrum::is_still);
        let Some(last) = self.history.front() else {
            // Light starts from a dark sample, so the crests rise from their edges with the
            // inertia and the outer bands follow by their lag.
            if !still {
                self.history.push_front(Sample { time: now, bands: [[0.0; BANDS]; 2] });
            }
            return;
        };
        let elapsed = now.duration_since(last.time).as_secs_f32();
        let inertia = MIN_INERTIA_SECONDS + self.tuning.inertia * INERTIA_RANGE_SECONDS;
        let mut bands = [[0.0; BANDS]; 2];
        for (side, spectrum) in analysis.iter().enumerate() {
            for (i, measured) in spectrum.levels().enumerate() {
                bands[side][i] = self.settling[side][i].follow(measured, elapsed, inertia);
            }
        }
        self.history.push_front(Sample { time: now, bands });
        // One sample beyond the longest lag stays, to interpolate within.
        let longest = BASE_TRAVEL_SECONDS / MIN_SPEED;
        while self.history.len() > 2
            && now.duration_since(self.history[self.history.len() - 2].time).as_secs_f32() > longest
        {
            self.history.pop_back();
        }
        let dark = |s: &Sample| s.bands.as_flattened().iter().all(|&band| band < DARK);
        if still && self.history.iter().all(dark) {
            self.history.clear();
            self.settling = Default::default();
        }
    }

    /// Nothing is lit, and nothing will be until something is heard.
    pub fn is_still(&self) -> bool {
        self.history.is_empty()
    }

    /// Draws the field over `area` into the cells nothing drew yet, outside `keep`, which hides
    /// what was drawn there (the cover image, windows); records whether any of it shows.
    ///
    /// `gain` scales the energy, and with it the crests' height and light.
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, keep: &[Rect], gain: f32) {
        let mask = Mask::new(buf, area, keep);
        self.shown = mask.is_some();
        let (Some(mask), Some(glow)) = (mask, &self.glow) else { return };
        if self.history.is_empty() {
            return;
        }
        let (w, h) = (i32::from(area.width), i32::from(area.height));
        let surfaces = [self.surface(0, w), self.surface(1, w)];
        let Tuning { depth, glow: reach, fade, .. } = self.tuning;
        let depth = h as f32 * DEPTH_SHARE * (MIN_DEPTH + (1.0 - MIN_DEPTH) * depth);
        let haze = MIN_GLOW + reach * GLOW_RANGE;
        let sigma = blur_sigma(w, h);
        for x in 0..w {
            let energy = gain * energy(&surfaces, x, w, sigma);
            let crest = depth * (energy * CREST_SLOPE).tanh();
            let strength = (energy * STRENGTH_SLOPE).tanh();
            // Each half cell takes the light of the same moving crest at its own middle.
            let light = |y: f32| {
                let d = y - crest;
                let rim = (-0.5 * (d / FRONT_WIDTH).powi(2)).exp();
                strength * (RIM_SHARE * rim + (1.0 - RIM_SHARE) * (-d.abs() / haze).exp())
            };
            for y in 0..(h + 1) / 2 {
                let (outer, inner) = (light(y as f32 + 0.25), light(y as f32 + 0.75));
                let mirror = h - 1 - y;
                let mut put = |row: i32, upper: f32, lower: f32| {
                    if mask.drawn(x, row) {
                        return;
                    }
                    let top = row as f32;
                    let (upper, lower) = (
                        glow.color(upper, mask.visibility(x, top + 0.25, fade)),
                        glow.color(lower, mask.visibility(x, top + 0.75, fade)),
                    );
                    if upper != glow.none() || lower != glow.none() {
                        let at = (area.x + x as u16, area.y + row as u16);
                        buf[at].set_char('▀').set_fg(upper).set_bg(lower);
                    }
                };
                if mirror == y {
                    put(y, outer, outer);
                } else {
                    put(y, outer, inner);
                    put(mirror, inner, outer);
                }
            }
        }
    }

    /// Each band of `side` as it was its lag ago on a page `w` columns wide, interpolated between
    /// samples, so the speed follows elapsed time whatever the frame rate.
    fn surface(&self, side: usize, w: i32) -> [f32; BANDS] {
        let travel = travel(self.tuning.speed, w);
        let now = self.history[0].time;
        let mut age = 0;
        std::array::from_fn(|i| {
            let lag = travel * i as f32 / (BANDS - 1) as f32;
            while age + 1 < self.history.len()
                && now.duration_since(self.history[age + 1].time).as_secs_f32() <= lag
            {
                age += 1;
            }
            let a = &self.history[age];
            let Some(b) = self.history.get(age + 1) else {
                return a.bands[side][i];
            };
            let t = (lag - now.duration_since(a.time).as_secs_f32())
                / a.time.duration_since(b.time).as_secs_f32();
            a.bands[side][i] + (b.bands[side][i] - a.bands[side][i]) * t
        })
    }
}

/// Seconds the outermost band lags the axis on a page `w` columns wide: below `FULL_WIDTH` in
/// proportion to it, so transients cross as many columns a second, down to `MIN_TRAVEL_SHARE`.
fn travel(speed: f32, w: i32) -> f32 {
    let share = (w as f32 / FULL_WIDTH).clamp(MIN_TRAVEL_SHARE, 1.0);
    BASE_TRAVEL_SECONDS / (MIN_SPEED + speed * SPEED_RANGE) * share
}

/// The blur's sigma in bands on a page of `w` columns and `h` rows.
///
/// The bands always span the page and the crest's depth follows its height, so slopes steepen
/// with height over width.
///
/// The blur grows with the square root of that: growing in proportion would keep the slopes but
/// merge the crest into a single hump.
fn blur_sigma(w: i32, h: i32) -> f32 {
    let steepening = (h as f32 / FULL_HEIGHT) / (w as f32 / FULL_WIDTH);
    BLUR_SIGMA * steepening.sqrt().clamp(1.0, MAX_BLUR_SCALE)
}

/// The blurred energy at column `x` of `w`, on a band axis from the left channel's treble
/// through both basses to the right channel's treble.
///
/// The blur crosses the vertical axis into the other channel, so the axis shows no seam where
/// the channels differ.
fn energy(surfaces: &[[f32; BANDS]; 2], x: i32, w: i32, sigma: f32) -> f32 {
    // Negative toward the left edge.
    let at = (2 * x + 1 - w) as f32 / w as f32 * (BANDS - 1) as f32;
    let band = |k: i32| {
        let i = (k.unsigned_abs() as usize).min(BANDS - 1);
        match k.signum() {
            -1 => surfaces[0][i],
            1 => surfaces[1][i],
            _ => (surfaces[0][0] + surfaces[1][0]) / 2.0,
        }
    };
    let (mut sum, mut mass) = (0.0, 0.0);
    let nearest = at.round() as i32;
    let radius = (BLUR_REACH * sigma).ceil() as i32;
    for k in nearest - radius..=nearest + radius {
        let weight = (-0.5 * ((k as f32 - at) / sigma).powi(2)).exp();
        sum += weight * band(k);
        mass += weight;
    }
    sum / mass
}

/// How far each cell of the area lies from what was drawn.
struct Mask {
    width: usize,
    height: usize,
    /// Per cell, the columns to the nearest drawn cell of its row; `None` for a row without one.
    columns: Vec<Option<usize>>,
}

impl Mask {
    /// `None` when every cell is drawn or kept.
    fn new(buf: &Buffer, area: Rect, keep: &[Rect]) -> Option<Self> {
        let (width, height) = (usize::from(area.width), usize::from(area.height));
        let mut drawn: Vec<bool> = area.positions().map(|at| !blank(&buf[at])).collect();
        // A wide character's right half is a blank cell in the buffer.
        for (i, at) in area.positions().enumerate() {
            if buf[at].symbol().width() > 1 && (i + 1) % width != 0 {
                drawn[i + 1] = true;
            }
        }
        for rect in keep {
            let rect = rect.intersection(area);
            for at in rect.positions() {
                drawn[usize::from(at.y - area.y) * width + usize::from(at.x - area.x)] = true;
            }
        }
        if drawn.iter().all(|&cell| cell) {
            return None;
        }
        let mut columns = vec![None; width * height];
        for (row, columns) in drawn.chunks_mut(width.max(1)).zip(columns.chunks_mut(width.max(1))) {
            close_gaps(row);
            let mut last = None;
            for x in 0..width {
                if row[x] {
                    last = Some(x);
                }
                columns[x] = last.map(|at| x - at);
            }
            let mut next = None;
            for x in (0..width).rev() {
                if row[x] {
                    next = Some(x);
                }
                if let Some(at) = next {
                    columns[x] = Some(columns[x].map_or(at - x, |d| d.min(at - x)));
                }
            }
        }
        Some(Self { width, height, columns })
    }

    fn drawn(&self, x: i32, row: i32) -> bool {
        self.columns[row as usize * self.width + x as usize] == Some(0)
    }

    /// How much of its light the point `y` rows down column `x` shows, from the drawn cells'
    /// middles: all from `fade` rows away.
    ///
    /// Each half cell asks at its own middle: one value per cell steps at every cell edge, and
    /// against the light's slope the steps show as stripes.
    ///
    /// The ease is slow next to the drawn cell and steepens away from it, so light never ends at
    /// an edge of its own.
    fn visibility(&self, x: i32, y: f32, fade: f32) -> f32 {
        let fade = fade.max(1.0);
        let first = ((y - fade).floor() as i32).max(0);
        let last = ((y + fade).ceil() as i32).min(self.height as i32 - 1);
        let mut nearest = fade * fade;
        for row in first..=last {
            if let Some(dx) = self.columns[row as usize * self.width + x as usize] {
                let (dx, dy) = (dx as f32 * COLUMN_WEIGHT, row as f32 + 0.5 - y);
                nearest = nearest.min(dx * dx + dy * dy);
            }
        }
        let t = nearest.sqrt() / fade;
        t * t
    }
}

/// A cell nothing drew into: a space in the terminal's own colors without attributes.
fn blank(cell: &Cell) -> bool {
    cell.symbol() == " " && cell.style() == Cell::EMPTY.style()
}

/// Marks blank runs of at most `GAP` cells between two drawn cells of `row` as drawn.
fn close_gaps(row: &mut [bool]) {
    let mut last = None;
    for x in 0..row.len() {
        if !row[x] {
            continue;
        }
        if let Some(at) = last
            && x - at - 1 <= GAP
        {
            row[at..x].fill(true);
        }
        last = Some(x);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::theme::{Canvas, Theme};
    use std::time::Duration;

    fn field(left: f32, right: f32) -> Field {
        let mut bands = [[0.0; BANDS]; 2];
        bands[0].fill(left);
        bands[1].fill(right);
        let mut field =
            Field { glow: Some(Theme::new(12).glow(Canvas::default(), true)), ..Field::default() };
        field.history.push_back(Sample { time: Instant::now(), bands });
        field
    }

    #[test]
    fn the_field_leaves_drawn_and_kept_cells_alone() {
        let area = Rect::new(0, 1, 80, 22);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        buf.set_string(30, 1, "a lyric line at the top edge", ratatui::style::Style::new());
        buf.set_string(30, 22, "上一首    播放    下一首", ratatui::style::Style::new());
        let (cover, window) = (Rect::new(4, 2, 20, 10), Rect::new(50, 15, 20, 7));
        let before = buf.clone();
        let mut lit = field(0.7, 0.7);
        lit.draw(&mut buf, area, &[cover, window], 1.0);
        assert!(lit.shown);
        assert_ne!(before, buf, "the field draws");
        for at in buf.area.positions() {
            let kept = cover.contains(at) || window.contains(at) || !area.contains(at);
            if kept || !blank(&before[at]) {
                assert_eq!(before[at], buf[at], "untouched at {at:?}");
            }
        }
        // A word gap within the controls stays clear, as part of them, and so does the right
        // half of the last character.
        assert_eq!(buf[(36, 22)], before[(36, 22)]);
        assert_eq!(buf[(53, 22)], before[(53, 22)]);
    }

    #[test]
    fn a_page_wide_window_hides_the_field() {
        let area = Rect::new(0, 1, 80, 22);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let mut lit = field(0.7, 0.7);
        lit.draw(&mut buf, area, &[area], 1.0);
        assert!(!lit.shown);
    }

    #[test]
    fn each_channel_lights_its_own_half() {
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        field(0.7, 0.0).draw(&mut buf, area, &[], 1.0);
        let lit = |columns: std::ops::Range<u16>| {
            columns.flat_map(|x| (0..24).map(move |y| (x, y))).any(|at| buf[at].symbol() != " ")
        };
        assert!(lit(0..20), "the left edge shows the left channel");
        assert!(!lit(60..80), "the right edge stays dark");
    }

    #[test]
    fn propagation_follows_elapsed_time_across_rates() {
        let now = Instant::now();
        for fps in [15, 20, 24, 30, 60] {
            let history = (0..=fps)
                .map(|i| {
                    let age = i as f32 / fps as f32;
                    let time = now - Duration::from_secs_f32(age);
                    Sample { time, bands: [[age; BANDS]; 2] }
                })
                .collect();
            let field = Field { history, ..Field::default() };
            let full = BASE_TRAVEL_SECONDS / (MIN_SPEED + SPEED_RANGE * field.tuning.speed);
            for (w, travel) in
                [(240, full), (160, full), (80, full / 2.0), (40, full * MIN_TRAVEL_SHARE)]
            {
                for (i, sample) in field.surface(0, w).into_iter().enumerate() {
                    let expected = travel * i as f32 / (BANDS - 1) as f32;
                    assert!((sample - expected).abs() < 1e-5, "{fps} fps, {w}, band {i}: {sample}");
                }
            }
        }
    }

    #[test]
    fn narrow_and_tall_pages_steepen_the_crest_less_than_they_squeeze_it() {
        let bumps = std::array::from_fn(|i| if i / 4 % 2 == 0 { 0.8 } else { 0.2 });
        // Rows between adjacent columns, up to the depth's constant share of the height.
        let steepest = |w: i32, h: i32| {
            let at = |x| energy(&[bumps; 2], x, w, blur_sigma(w, h)) * h as f32;
            (1..w).map(|x| (at(x) - at(x - 1)).abs()).fold(0.0, f32::max)
        };
        let full = steepest(160, 43);
        // Squeezed 2.7 and 1.9 times.
        for (w, h) in [(60, 43), (160, 80)] {
            let ratio = steepest(w, h) / full;
            assert!(ratio < 1.5, "{w}x{h}: {ratio}");
        }
        // A small page of the same shape is as steep as a full one and keeps its detail.
        assert!(blur_sigma(80, 22) < 1.05 * BLUR_SIGMA);
    }

    #[test]
    fn the_fade_rises_by_half_cells() {
        let area = Rect::new(0, 0, 1, 10);
        let mut buf = Buffer::empty(area);
        buf[(0, 9)].set_char('x');
        let mask = Mask::new(&buf, area, &[]).unwrap();
        // Half cell midpoints from the one next to the drawn bottom row upward.
        let seen: Vec<f32> =
            (0..18).rev().map(|half| mask.visibility(0, half as f32 / 2.0 + 0.25, 6.0)).collect();
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1] || pair[1] == 1.0), "{seen:?}");
    }

    #[test]
    fn the_fall_holds_against_a_short_dip() {
        let mut band = Settling::default();
        for _ in 0..30 {
            band.follow(0.8, 1.0 / 30.0, 0.15);
        }
        assert!(band.follow(0.2, 1.0 / 30.0, 0.15) > 0.75);
    }

    #[test]
    fn a_hit_shows_sooner_than_a_small_rise() {
        // The share of a rise from rest that shows after 100 ms.
        let share = |level: f32| {
            let mut band = Settling::default();
            (0..3).map(|_| band.follow(level, 1.0 / 30.0, 0.15)).last().unwrap() / level
        };
        assert!(share(0.8) > 1.3 * share(0.05), "{} {}", share(0.8), share(0.05));
    }

    #[test]
    fn silence_comes_to_rest() {
        let mut field = field(0.7, 0.7);
        field.analysis = Some([Spectrum::new(48_000), Spectrum::new(48_000)]);
        let mut at = Instant::now();
        for _ in 0..120 {
            at += Duration::from_millis(33);
            field.advance(None, at);
        }
        assert!(field.is_still());
    }
}
