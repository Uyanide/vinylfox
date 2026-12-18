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
const HISTORY: usize = 96;
const FLOW: usize = 1;
const BLUR_RADIUS: i32 = 5;
const BLUR_SIGMA: f32 = 1.65;
const INERTIA_FRAMES: f32 = 7.;
const FRONT_WIDTH: f32 = 0.36;
const TEXT_FADE: f32 = 3.;
const DEPTH_SHARE: f32 = 0.44;

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;
const SHADES: [char; 5] = ['░', '▒', '▓', '█', '█'];
const DUST: [char; 4] = ['▖', '▘', '▝', '▗'];
const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

struct Sample {
    bands: Vec<f32>,
}
pub struct Canvas {
    fft: Spectrum,
    pcm: Vec<f32>,
    history: VecDeque<Sample>,
    ticks: usize,
}
impl Canvas {
    pub fn new(rate: u32) -> Self {
        let fft = Spectrum::new(rate);
        Self { pcm: vec![0.; fft.window_len()], fft, history: VecDeque::new(), ticks: 0 }
    }
    pub fn advance(&mut self, engine: &engine::Engine, now: Instant, v: &View) {
        if v.paused {
            self.pcm.fill(0.)
        } else {
            engine.heard(&mut self.pcm)
        }
        self.fft.update(Some(&self.pcm), BANDS, now);
        debug_assert_eq!(engine.output_rate(), self.fft.rate());
        let bands =
            self.fft.levels().zip(self.fft.peaks()).map(|(x, p)| x * 0.9 + p * 0.1).collect();
        if self.fft.is_still() && self.history.is_empty() {
            return;
        }
        self.history.push_front(Sample { bands });
        self.history.truncate(HISTORY);
        self.ticks = self.ticks.wrapping_add(1);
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
        let mut modes = Vec::new();
        for (i, name) in MODES.iter().enumerate() {
            let label = if w >= 112 || i == v.mode { *name } else { "" };
            let style = if i == v.mode { ACCENT.reversed().bold() } else { SOFT };
            modes.push(Span::styled(format!(" {} {label} ", i + 1), style));
        }
        let modes = Line::from(modes);
        let status = Line::styled(status(v), GOLD);
        let row = u16::from(modes.width() + status.width() + 3 > w as usize);
        f.render_widget(modes, Rect::new(1, 0, w - 2, 1));
        f.render_widget(status.right_aligned(), Rect::new(1, row, w - 2, 1));
        let mut params = Vec::new();
        let labels = if v.mode == FLOW { FLOW_PARAMS } else { PARAMS };
        for (i, n) in v.tuning[v.mode].iter().enumerate() {
            let style = if i == v.param { GOLD.reversed() } else { SOFT };
            params.push(Span::styled(format!(" {} {:3} ", labels[i], n), style));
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
            match v.mode {
                0 => field.tunnel(),
                FLOW => field.flow(),
                2 => field.dust(self.ticks),
                _ => field.terrain(),
            }
        }
    }
}
struct Field<'a> {
    buf: &'a mut Buffer,
    history: &'a VecDeque<Sample>,
    w: i32,
    h: i32,
    gain: f32,
    decay: f32,
    trail: f32,
    speed: f32,
    density: f32,
    margin: i32,
    body: i32,
    foreground: Vec<Rect>,
}
impl<'a> Field<'a> {
    fn new(buf: &'a mut Buffer, v: &View, w: u16, h: u16, history: &'a VecDeque<Sample>) -> Self {
        let [gain, decay, trail, speed, density] = v.tuning[v.mode].map(|n| n as f32 / 100.);
        let (w, h) = (w as i32, h as i32);
        // All four previews share the same content rectangle, including terrain.
        let offset = (w / 4).min(MAX_COLUMN_CENTER_OFFSET);
        let margin = if v.mock { w / 2 - offset - offset * 4 / 5 } else { w / 2 };
        let body = if v.mock {
            let rows = h.min(MAX_BODY).min(offset * 8 / 5 - 4 + INFO_ROWS);
            rows - (rows + 1) % 2
        } else {
            0
        };
        Self {
            foreground: Vec::new(),
            buf,
            history,
            w,
            h,
            gain,
            decay,
            trail,
            speed,
            density,
            margin,
            body,
        }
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
    fn band(&self, age: usize, freq: f32) -> f32 {
        let Some(s) = self.history.get(age) else { return 0. };
        let x = freq.clamp(0., 1.) * (BANDS - 1) as f32;
        let i = x as usize;
        (s.bands[i] + (s.bands[(i + 1).min(BANDS - 1)] - s.bands[i]) * x.fract()) * self.gain
    }
    fn fade(&self, d: f32) -> f32 {
        (1. - d).max(0.).powf(2.4 - 2. * self.decay)
    }
    fn tunnel(&mut self) {
        let depth = self.margin as f32;
        for x in 0..self.margin {
            let d = x as f32 / depth;
            let age = d * ((12. + 65. * self.trail) / (0.5 + self.speed)).min((HISTORY - 4) as f32);
            for y in 0..(self.h + 1) / 2 {
                let freq = (1. - (2 * y + 1) as f32 / self.h as f32) / (1. + d * 0.48);
                let sample = |i| self.band(i, freq);
                let energy = sample(age as usize) * (1. - age.fract())
                    + sample(age as usize + 1) * age.fract();
                let edge = (energy - sample(age as usize + 3)).max(0.);
                let value = (energy * 0.95 + edge * 1.35) * self.fade(d);
                if value < 0.24 - 0.21 * self.density {
                    continue;
                }
                let ch = SHADES[((value * 5.) as usize).min(4)];
                for col in [self.margin - 1 - x, self.w - self.margin + x] {
                    self.put(col, y, ch, tint(value));
                    self.put(col, self.h - 1 - y, ch, tint(value));
                }
            }
        }
    }
    fn terrain(&mut self) {
        let height = ((self.h - self.body) / 2).max(2);
        let layers = (2. + self.density * 9.) as usize;
        for layer in (0..layers).rev() {
            let d = layer as f32 / layers as f32;
            let age = (d * self.trail * 50. / (0.5 + self.speed)) as usize;
            for x in 0..self.w {
                let freq = ((2 * x + 1 - self.w).abs() as f32 / self.w as f32 - d * 0.14).abs();
                let energy = (self.band(age, freq) * 2.
                    + self.band(age, freq - 0.04)
                    + self.band(age, freq + 0.04))
                    / 4.;
                if energy < 0.025 {
                    continue;
                }
                let level = (energy * 0.8 + d * 0.35).min(0.99) * height as f32;
                let color = tint((0.55 + energy * 0.45) * self.fade(d));
                let row = level as i32;
                let ch = BLOCKS[(level.fract() * 8.) as usize];
                self.put(x, self.h - 1 - row, ch, color);
                self.put(x, row, if level.fract() > 0.5 { '▀' } else { '▔' }, color);
            }
        }
    }
    fn dust(&mut self, ticks: usize) {
        let lifetime = (8. + self.trail * 84.) as usize;
        for age in (0..lifetime.min(self.history.len())).rev() {
            let mut rng = fastrand::Rng::with_seed(ticks.wrapping_sub(age) as u64);
            let d = age as f32 / lifetime as f32;
            for _ in 0..(self.density * self.h as f32 * 2.) as usize + 1 {
                let freq = rng.f32();
                let power = self.band(age, freq);
                let threshold = rng.f32();
                let velocity = 0.25 + rng.f32();
                let drift = rng.f32() - 0.5;
                let side = rng.bool();
                let ch = DUST[rng.usize(..4)];
                if power < threshold + 0.05 {
                    continue;
                }
                let dist = d * (0.6 + self.speed * 2.) * velocity * (0.6 + power);
                if dist >= 1. {
                    continue;
                }
                let x = self.margin - 1 - (dist * self.margin as f32) as i32;
                let pos = (freq * 0.75 + 0.125 + drift * dist) * self.h as f32;
                let y = if side { pos as i32 } else { self.h - 1 - pos as i32 };
                let color = tint((power + 0.25) * self.fade(d));
                self.put(x, y, ch, color);
                self.put(self.w - 1 - x, y, ch, color);
            }
        }
    }
    // Each frequency samples a delayed envelope. Increasing delay away from
    // the bass lets transients travel outward without drawing past contours.
    fn surface(&self) -> [f32; BANDS] {
        let tau = 1. + self.decay * INERTIA_FRAMES;
        let fall = (-1. / tau).exp();
        let travel = 12. / (0.5 + self.speed * 1.5);
        std::array::from_fn(|i| {
            let lag = travel * i as f32 / (BANDS - 1) as f32;
            let mut weight = 1. - fall;
            let mut level = 0.;
            for age in lag as usize..self.history.len() {
                let a = self.history[age].bands[i];
                let b = self.history.get(age + 1).map_or(0., |s| s.bands[i]);
                level += (a + (b - a) * lag.fract()) * weight;
                weight *= fall;
            }
            level * self.gain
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
        let depth = self.h as f32 * DEPTH_SHARE * (0.25 + 0.75 * self.trail);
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
            let glow = 0.55 + self.density * 2.6;
            // Each half cell integrates light from the same moving crest.
            let light = |y: f32| {
                let d = y - crest;
                let rim = (-0.5 * (d / FRONT_WIDTH).powi(2)).exp();
                let haze = (-d.abs() / glow).exp();
                strength * (0.63 * rim + 0.37 * haze)
            };
            for y in 0..self.h / 2 {
                let outer = light(y as f32 + 0.25);
                let inner = light(y as f32 + 0.75);
                if outer.max(inner) < 0.005 {
                    continue;
                }
                for (row, a, b) in [(y, outer, inner), (self.h - 1 - y, inner, outer)] {
                    let alpha = self.visibility(x, row);
                    if alpha > 0. {
                        self.put(x, row, '▀', water(a * alpha, b * alpha));
                    }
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
    canvas.history.push_back(Sample { bands: vec![0.8; BANDS] });
    for (w, h) in [(60, 18), (100, 30), (160, 45)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut previous = None;
        for mode in 0..MODES.len() {
            let view =
                View { mode, mock: true, tuning: [crate::DEFAULTS; 4], ..Default::default() };
            let frame = term.draw(|f| canvas.draw(f, &view)).unwrap();
            let rows: Vec<String> = frame
                .buffer
                .content
                .chunks(w as usize)
                .map(|row| row.iter().map(|c| c.symbol().trim()).collect())
                .collect();
            let find = |text: &str| {
                rows.iter().position(|row| row.contains(&text.replace(' ', ""))).unwrap()
            };
            let title = find(TITLE);
            let current = find(WORDS[2]);
            let bottom = find(PLAY);
            let top = rows.iter().position(|row| row.contains("██████")).unwrap_or(title);
            assert_eq!(current, (h as usize - 1) / 2);
            if let Some(y) = previous {
                assert_eq!(title, y);
            }
            previous = Some(title);
            if mode == 1 {
                assert_eq!(top + bottom, 2 * current);
            }
        }
    }
}

#[test]
fn flow_leaves_foreground_cells_intact() {
    let v = View { mode: FLOW, mock: true, tuning: [crate::DEFAULTS; 4], ..Default::default() };
    let history = VecDeque::from_iter((0..HISTORY).map(|_| Sample { bands: vec![0.7; BANDS] }));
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
