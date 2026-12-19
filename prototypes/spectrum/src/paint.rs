use super::{View, spectrum::Spectrum, strings::*, theme::*};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use std::{collections::VecDeque, time::Instant};

const MAX_COLUMN_CENTER_OFFSET: i32 = 30;
const MAX_BODY: i32 = 27;
const INFO_ROWS: i32 = 6;
const MAX_BAR: i32 = 36;
const BANDS: usize = 32;
const MIN_SPEED: f32 = 0.5;
const SPEED_RANGE: f32 = 1.5;
const BASE_TRAVEL_SECONDS: f32 = 0.4;
const BLUR_RADIUS: i32 = 5;
const BLUR_SIGMA: f32 = 1.65;
const MIN_INERTIA_SECONDS: f32 = 1. / 30.;
const INERTIA_RANGE_SECONDS: f32 = 7. / 30.;
const FRONT_WIDTH: f32 = 0.36;
const TEXT_FADE: f32 = 3.;
const DEPTH_SHARE: f32 = 0.44;

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;
struct Sample {
    time: Instant,
    bands: [f32; BANDS],
}
pub struct Canvas {
    fft: Spectrum,
    heard: Vec<[f32; 2]>,
    pcm: Vec<f32>,
    history: VecDeque<Sample>,
}
impl Canvas {
    pub fn new(rate: u32) -> Self {
        let fft = Spectrum::new(rate);
        let len = fft.window_len();
        Self { heard: vec![[0.; 2]; len], pcm: vec![0.; len], fft, history: VecDeque::new() }
    }
    pub fn advance(&mut self, engine: &engine::Engine, now: Instant, v: &View) {
        if v.paused {
            self.pcm.fill(0.)
        } else {
            engine.heard(&mut self.heard);
            for (sample, [left, right]) in self.pcm.iter_mut().zip(&self.heard) {
                *sample = (left + right) * 0.5;
            }
        }
        self.fft.update(Some(&self.pcm), BANDS, now);
        debug_assert_eq!(engine.output_rate(), self.fft.rate());
        let last = self.history.front();
        if self.fft.is_still() && last.is_none() {
            return;
        }
        let tau = MIN_INERTIA_SECONDS + v.tuning[1] as f32 / 100. * INERTIA_RANGE_SECONDS;
        let fall = last.map_or(0., |s| (-(now - s.time).as_secs_f32() / tau).exp());
        let mut bands = [0.; BANDS];
        for (i, (x, p)) in self.fft.levels().zip(self.fft.peaks()).enumerate() {
            bands[i] = (x * 0.9 + p * 0.1) * (1. - fall) + last.map_or(0., |s| s.bands[i]) * fall;
        }
        self.history.push_front(Sample { time: now, bands });
        // Keep one sample beyond the longest delay for interpolation.
        while self.history.len() > 2
            && (now - self.history[self.history.len() - 2].time).as_secs_f32()
                > BASE_TRAVEL_SECONDS / MIN_SPEED
        {
            self.history.pop_back();
        }
    }
    pub fn draw(&self, f: &mut Frame, v: &View) {
        let area = f.area();
        let w = area.width;
        let h = area.height;
        f.buffer_mut().set_style(area, SOFT.bg(INK.fg.unwrap()));
        if w < MIN_WIDTH || h < MIN_HEIGHT {
            f.render_widget(Line::from(SMALL).centered(), area);
            return;
        }
        f.render_widget(Line::styled(EFFECT, ACCENT.bold()), Rect::new(1, 0, w - 2, 1));
        let status = Line::styled(status(v), GOLD);
        let row = u16::from(EFFECT.len() + status.width() + 3 > w as usize);
        f.render_widget(status.right_aligned(), Rect::new(1, row, w - 2, 1));
        let mut rates = Vec::new();
        for (i, fps) in crate::RATES.into_iter().enumerate() {
            let style = if i == v.rate { ACCENT.reversed().bold() } else { SOFT };
            rates.push(Span::styled(rate(i + 1, fps), style));
        }
        rates.push(Span::styled(measured(v.measured), GOLD));
        f.render_widget(Line::from(rates).centered(), Rect::new(0, h - 3, w, 1));
        let mut params = Vec::new();
        for (i, n) in v.tuning.iter().enumerate() {
            let style = if i == v.param { GOLD.reversed() } else { SOFT };
            params.push(Span::styled(format!(" {} {:3} ", PARAMS[i], n), style));
        }
        f.render_widget(Line::from(params).centered(), Rect::new(0, h - 2, w, 1));
        f.render_widget(
            Line::from(if w >= 110 { HINTS } else { SHORT }).centered(),
            Rect::new(0, h - 1, w, 1),
        );
        let mut field = Field::new(f.buffer_mut(), v, w, h - 5, &self.history);
        if v.mock {
            field.mock(v)
        }
        if !self.history.is_empty() {
            field.flow();
        }
    }
}
struct Field<'a> {
    buf: &'a mut Buffer,
    history: &'a VecDeque<Sample>,
    w: i32,
    h: i32,
    gain: f32,
    depth: f32,
    speed: f32,
    glow: f32,
    body: i32,
    foreground: Vec<Rect>,
}
impl<'a> Field<'a> {
    fn new(buf: &'a mut Buffer, v: &View, w: u16, h: u16, history: &'a VecDeque<Sample>) -> Self {
        let [gain, _, depth, speed, glow] = v.tuning.map(|n| n as f32 / 100.);
        let (w, h) = (w as i32, h as i32);
        let offset = (w / 4).min(MAX_COLUMN_CENTER_OFFSET);

        let body = if v.mock {
            let rows = h.min(MAX_BODY).min(offset * 8 / 5 - 4 + INFO_ROWS);
            rows - (rows + 1) % 2
        } else {
            0
        };
        Self { foreground: Vec::new(), buf, history, w, h, gain, depth, speed, glow, body }
    }
    fn put(&mut self, x: i32, y: i32, ch: char, color: Style) {
        if x >= 0
            && x < self.w
            && y >= 0
            && y < self.h
            && !self.foreground.iter().any(|r| r.contains((x as u16, y as u16).into()))
        {
            self.buf[(x as u16, y as u16 + 2)].set_char(ch).set_style(color);
        }
    }
    // Delay the smoothed envelope in seconds so switching rates preserves wave speed.
    fn surface(&self) -> [f32; BANDS] {
        let travel = BASE_TRAVEL_SECONDS / (MIN_SPEED + self.speed * SPEED_RANGE);
        let now = self.history[0].time;
        let mut age = 0;
        std::array::from_fn(|i| {
            let lag = travel * i as f32 / (BANDS - 1) as f32;
            while age + 1 < self.history.len()
                && (now - self.history[age + 1].time).as_secs_f32() <= lag
            {
                age += 1
            }
            let a = &self.history[age];
            let Some(b) = self.history.get(age + 1) else { return a.bands[i] * self.gain };
            let t = (lag - (now - a.time).as_secs_f32()) / (a.time - b.time).as_secs_f32();
            (a.bands[i] + (b.bands[i] - a.bands[i]) * t) * self.gain
        })
    }

    fn visibility(&self, x: i32, y: i32) -> f32 {
        let mut nearest = TEXT_FADE * TEXT_FADE;
        for r in &self.foreground {
            let dx = (x - x.clamp(r.x as i32, r.right() as i32 - 1)) as f32 * 0.5;
            let dy = (y - y.clamp(r.y as i32, r.bottom() as i32 - 1)) as f32;
            nearest = nearest.min(dx * dx + dy * dy);
        }
        let t = nearest.sqrt() / TEXT_FADE;
        t * t * (3. - 2. * t)
    }

    fn flow(&mut self) {
        let levels = self.surface();
        let depth = self.h as f32 * DEPTH_SHARE * (0.25 + 0.75 * self.depth);
        for x in 0..self.w {
            let f = (2 * x + 1 - self.w).abs() as f32 / self.w as f32 * (BANDS - 1) as f32;
            let mut sum = 0.;
            let mut mass = 0.;
            for i in f.round() as i32 - BLUR_RADIUS..=f.round() as i32 + BLUR_RADIUS {
                let weight = (-0.5 * ((i as f32 - f) / BLUR_SIGMA).powi(2)).exp();
                sum += weight * levels[(i.unsigned_abs() as usize).min(BANDS - 1)];
                mass += weight;
            }
            let energy = sum / mass;
            let crest = depth * (energy * 1.65).tanh();
            let strength = (energy * 3.).tanh();
            let glow = 0.55 + self.glow * 2.6;
            // Each half cell integrates light from the same moving crest.
            let light = |y: f32| {
                let d = y - crest;
                let rim = (-0.5 * (d / FRONT_WIDTH).powi(2)).exp();
                let haze = (-d.abs() / glow).exp();
                strength * (0.63 * rim + 0.37 * haze)
            };
            // Sample each half independently, including the shared row on odd heights.
            for y in 0..(self.h + 1) / 2 {
                let outer = light(y as f32 + 0.25);
                let inner = light(y as f32 + 0.75);
                let mirror = self.h - 1 - y;
                let mut draw = |row, a: f32, b: f32| {
                    let alpha = self.visibility(x, row);
                    if alpha > 0.
                        && let Some(style) = water(a * alpha, b * alpha)
                    {
                        self.put(x, row, '▀', style);
                    }
                };
                if mirror == y {
                    draw(y, outer, outer);
                } else {
                    draw(y, outer, inner);
                    draw(mirror, inner, outer);
                }
            }
        }
    }
    fn mock(&mut self, v: &View) {
        let mid = self.h / 2;
        let left = self.w / 2 - (self.w / 4).min(MAX_COLUMN_CENTER_OFFSET);
        let right = self.w - left;
        let top = mid - self.body / 2;
        let cover = self.body - INFO_ROWS;
        let base = top + cover + 1;
        for y in 0..cover {
            for x in -cover..cover {
                let u = x as f32 / cover as f32;
                let t = y as f32 / cover as f32;
                let sun = u * u + (t * 2. - 0.78).powi(2) < 0.135;
                let ridge = t > 0.63 + 0.075 * (u * 5.).sin() + 0.035 * (u * 11.).cos();
                let sea = t > 0.73;
                let color = if sea && u.abs() < 0.22 && y % 2 == 0 {
                    GOLD
                } else if sea {
                    tint(0.18 + (u * 18. + t * 40.).sin() * 0.07)
                } else if ridge {
                    INK
                } else if sun {
                    GOLD
                } else {
                    tint(0.15 + t * 0.76)
                };
                self.put(left + x, top + y, '█', color);
            }
        }
        self.foreground.push(Rect::new(
            (left - cover) as u16,
            top as u16,
            (cover * 2) as u16,
            cover as u16,
        ));
        let mut text = |x: i32, y: i32, s: &str, c: Style| {
            let line = Line::styled(s, c);
            let width = line.width() as i32;
            if width < self.w / 2 && y >= 0 && y < self.h {
                self.foreground.push(Rect::new((x - width / 2) as u16, y as u16, width as u16, 1));
                self.buf.set_line(
                    ((x - width / 2).max(0)) as u16,
                    (y + 2) as u16,
                    &line,
                    width as u16,
                );
            }
        };
        text(left, base, TITLE, ACCENT);
        text(left, base + 1, ARTIST, SOFT);
        let length = (self.w / 4 * 8 / 5 - 4).min(MAX_BAR) as usize;
        let played = (v.at.as_secs_f32() / v.total.unwrap_or_default().as_secs_f32().max(1.)
            * length as f32)
            .min(length as f32) as usize;
        text(
            left,
            base + 3,
            &format!("{}{}", "━".repeat(played), "─".repeat(length - played)),
            ACCENT,
        );
        text(left, base + 4, PLAY, TEXT);
        for (i, s) in WORDS.iter().enumerate() {
            text(
                right,
                mid + (i as i32 - 2) * (self.body / 5),
                s,
                if i == 2 { ACCENT } else { SOFT },
            );
        }
    }
}

#[test]
fn preview_keeps_lyrics_and_cover_group_on_one_axis() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut canvas = Canvas::new(crate::demo::RATE);
    canvas.history.push_back(Sample { time: Instant::now(), bands: [0.8; BANDS] });
    for (w, h) in [(60, 18), (100, 30), (160, 45)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = View { mock: true, tuning: crate::DEFAULTS, ..Default::default() };
        let frame = term.draw(|f| canvas.draw(f, &view)).unwrap();
        let rows: Vec<String> = frame
            .buffer
            .content
            .chunks(w as usize)
            .map(|row| row.iter().map(|c| c.symbol().trim()).collect())
            .collect();
        let find =
            |text: &str| rows.iter().position(|row| row.contains(&text.replace(' ', ""))).unwrap();

        let current = find(WORDS[2]);
        let bottom = find(PLAY);
        let top = rows.iter().position(|row| row.contains("██████")).unwrap();
        assert_eq!(current, (h as usize - 1) / 2);
        assert_eq!(top + bottom, 2 * current);
    }
}

#[test]
fn flow_leaves_foreground_cells_intact() {
    let v = View { mock: true, tuning: crate::DEFAULTS, ..Default::default() };
    let history = VecDeque::from([Sample { time: Instant::now(), bands: [0.7; BANDS] }]);
    for (w, h) in [(60, 18), (80, 24), (160, 45)] {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let mut field = Field::new(&mut buf, &v, w, h - 5, &history);
        field.mock(&v);
        let before = field.buf.clone();
        field.flow();
        assert_ne!(before, *field.buf);
        for r in field.foreground {
            for y in r.y..r.bottom() {
                for x in r.x..r.right() {
                    assert_eq!(before[(x, y + 2)], field.buf[(x, y + 2)]);
                }
            }
        }
    }
}

#[test]
fn propagation_follows_elapsed_time_across_rates() {
    let now = Instant::now();
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    let view = View { tuning: crate::DEFAULTS, ..Default::default() };
    for fps in crate::RATES {
        let history = (0..=fps)
            .map(|i| {
                let age = i as f32 / fps as f32;
                Sample { time: now - std::time::Duration::from_secs_f32(age), bands: [age; BANDS] }
            })
            .collect();
        let field = Field::new(&mut buf, &view, 80, 19, &history);
        let travel = BASE_TRAVEL_SECONDS / (MIN_SPEED + SPEED_RANGE * field.speed);
        for (i, sample) in field.surface().into_iter().enumerate() {
            let expected = travel * i as f32 / (BANDS - 1) as f32;
            assert!((sample - expected).abs() < 1e-5);
        }
    }
}
