//! Maps any supported channel layout onto the stereo output by speaker position.
//!
//! The output stays stereo as cpal 0.18 cannot say where a stream's speakers are; hosts would
//! each guess from the channel count.

use std::f32::consts::FRAC_1_SQRT_2;

use symphonia::core::audio::{Channels, Position};

use crate::Error;

// Levels per speaker group (reference: PipeWire `channelmix-ops.c`).
const FRONT_LEVEL: f32 = 1.0;
/// Rear, side and rear center speakers: -3 dB.
const SURROUND_LEVEL: f32 = FRAC_1_SQRT_2;
/// Height speakers: -6 dB.
const TOP_LEVEL: f32 = 0.5;
const LFE_LEVEL: f32 = 0.5;
/// A centered speaker goes to both sides at its group level times this (-3 dB).
const CENTER_SPLIT: f32 = FRAC_1_SQRT_2;

pub struct Downmix {
    layout: Channels,
    /// `(left, right)` gain of each input channel, in input order.
    gains: Vec<[f32; 2]>,
}

impl Downmix {
    pub fn new(layout: &Channels) -> Result<Self, Error> {
        let unsupported = || Error::Unsupported(format!("channel layout {layout:?}"));
        let positions: Vec<Position> = match layout {
            Channels::Positioned(mask) => mask.iter().collect(),
            Channels::Discrete(count) => {
                default_order(usize::from(*count)).ok_or_else(unsupported)?
            }
            _ => return Err(unsupported()),
        };
        let mut gains: Vec<[f32; 2]> = match positions.len() {
            0 => return Err(unsupported()),
            // Mono plays on both sides at full level.
            1 => vec![[1.0, 1.0]],
            _ => positions.into_iter().map(gain).collect(),
        };
        // Normalize so that no output channel can exceed full scale.
        let loudest =
            (0..2).map(|side| gains.iter().map(|g| g[side]).sum::<f32>()).fold(1.0, f32::max);
        for g in &mut gains {
            g[0] /= loudest;
            g[1] /= loudest;
        }
        Ok(Self { layout: layout.clone(), gains })
    }

    pub fn layout(&self) -> &Channels {
        &self.layout
    }

    /// Mixes interleaved input frames into interleaved stereo frames, replacing `out`.
    pub fn apply(&self, input: &[f32], out: &mut Vec<f32>) {
        out.clear();
        let channels = self.gains.len();
        if channels == 2 && self.gains == [[1.0, 0.0], [0.0, 1.0]] {
            out.extend_from_slice(input);
            return;
        }
        for frame in input.chunks_exact(channels) {
            let (mut left, mut right) = (0.0, 0.0);
            for (sample, [l, r]) in frame.iter().zip(&self.gains) {
                left += sample * l;
                right += sample * r;
            }
            out.extend_from_slice(&[left, right]);
        }
    }
}

/// Channel order of an unpositioned layout: the FLAC and WAV default for `count`.
fn default_order(count: usize) -> Option<Vec<Position>> {
    use Position as P;
    let order: &[Position] = match count {
        1 => &[P::FRONT_CENTER],
        2 => &[P::FRONT_LEFT, P::FRONT_RIGHT],
        3 => &[P::FRONT_LEFT, P::FRONT_RIGHT, P::FRONT_CENTER],
        4 => &[P::FRONT_LEFT, P::FRONT_RIGHT, P::REAR_LEFT, P::REAR_RIGHT],
        5 => &[P::FRONT_LEFT, P::FRONT_RIGHT, P::FRONT_CENTER, P::REAR_LEFT, P::REAR_RIGHT],
        6 => {
            &[P::FRONT_LEFT, P::FRONT_RIGHT, P::FRONT_CENTER, P::LFE1, P::REAR_LEFT, P::REAR_RIGHT]
        }
        7 => &[
            P::FRONT_LEFT,
            P::FRONT_RIGHT,
            P::FRONT_CENTER,
            P::LFE1,
            P::REAR_CENTER,
            P::SIDE_LEFT,
            P::SIDE_RIGHT,
        ],
        8 => &[
            P::FRONT_LEFT,
            P::FRONT_RIGHT,
            P::FRONT_CENTER,
            P::LFE1,
            P::REAR_LEFT,
            P::REAR_RIGHT,
            P::SIDE_LEFT,
            P::SIDE_RIGHT,
        ],
        _ => return None,
    };
    Some(order.to_vec())
}

enum Side {
    Left,
    Right,
    Center,
}

/// `(left, right)` gain of one speaker before normalization.
fn gain(position: Position) -> [f32; 2] {
    use Position as P;
    let (level, side) = match position {
        P::FRONT_LEFT | P::FRONT_LEFT_CENTER | P::FRONT_LEFT_WIDE | P::BOTTOM_FRONT_LEFT => {
            (FRONT_LEVEL, Side::Left)
        }
        P::FRONT_RIGHT | P::FRONT_RIGHT_CENTER | P::FRONT_RIGHT_WIDE | P::BOTTOM_FRONT_RIGHT => {
            (FRONT_LEVEL, Side::Right)
        }
        P::FRONT_CENTER | P::BOTTOM_FRONT_CENTER => (FRONT_LEVEL, Side::Center),
        P::REAR_LEFT | P::SIDE_LEFT => (SURROUND_LEVEL, Side::Left),
        P::REAR_RIGHT | P::SIDE_RIGHT => (SURROUND_LEVEL, Side::Right),
        P::REAR_CENTER => (SURROUND_LEVEL, Side::Center),
        P::TOP_FRONT_LEFT | P::TOP_REAR_LEFT | P::TOP_SIDE_LEFT => (TOP_LEVEL, Side::Left),
        P::TOP_FRONT_RIGHT | P::TOP_REAR_RIGHT | P::TOP_SIDE_RIGHT => (TOP_LEVEL, Side::Right),
        P::TOP_CENTER | P::TOP_FRONT_CENTER | P::TOP_REAR_CENTER => (TOP_LEVEL, Side::Center),
        P::LFE1 | P::LFE2 => (LFE_LEVEL, Side::Center),
        // Positions added by a later symphonia: keep them audible, centered.
        _ => (SURROUND_LEVEL, Side::Center),
    };
    match side {
        Side::Left => [level, 0.0],
        Side::Right => [0.0, level],
        Side::Center => [level * CENTER_SPLIT, level * CENTER_SPLIT],
    }
}
