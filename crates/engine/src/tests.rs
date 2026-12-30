use std::f32::consts::FRAC_1_SQRT_2;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use provider::{AudioQuality, Codec, Gain, Input, ReplayGain, Segment, Source};

use super::*;
use crate::gain::GAIN_RAMP;

const RATE: u32 = 48_000;
/// Rise of the ramp fixtures per second; they last 0.5 s.
const SLOPE: f32 = 0.9;
const RAMP_FRAMES: usize = RATE as usize / 2;
/// Frames at both ends where the resampler filter bends the ramp.
const EDGE: usize = 1000;
const TIMEOUT: Duration = Duration::from_secs(5);
/// Largest share container framing adds to a measured bitrate; Matroska block headers are
/// the most, 2.6% for Opus [measured].
const PAYLOAD_FRAMING: f64 = 0.04;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

pub(super) fn source(name: &str) -> Source {
    Source { input: Input::File(fixture(name)), segment: None, gain: ReplayGain::default() }
}

fn part(name: &str, start: Duration, end: Option<Duration>) -> Source {
    Source { segment: Some(Segment { start, end }), ..source(name) }
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

pub(super) fn engine() -> (Engine, TestOutput, Receiver<Event>) {
    engine_at(RATE)
}

fn engine_at(rate: u32) -> (Engine, TestOutput, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let (engine, output) = Engine::with_test_output(rate, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    (engine, output, rx)
}

fn left(data: &[f32]) -> Vec<f32> {
    data.iter().step_by(2).copied().collect()
}

/// Asserts that output frames `range` carry the ramp value of track time `start + frame`.
fn assert_ramp(frames: &[f32], range: std::ops::Range<usize>, start: Duration, what: &str) {
    for i in range {
        let expected = SLOPE * (start.as_secs_f32() + i as f32 / RATE as f32);
        let got = frames[i];
        assert!((got - expected).abs() < 2e-4, "{what}: frame {i} is {got}, expected {expected}");
    }
}

#[test]
fn plays_every_rate_in_time() {
    for rate in [44_100, 48_000, 96_000, 192_000] {
        let (mut engine, mut output, events) = engine();
        let token = engine.load(source(&format!("ramp-{rate}.flac")));
        let data = output.render_to_end();

        let Ok(Event::Started { token: started, info }) = events.recv_timeout(TIMEOUT) else {
            panic!("{rate} Hz: expected a start");
        };
        assert_eq!(started, token);
        let flac = AudioQuality::Lossless { codec: Codec::Flac, bits: Some(16), sample_rate: rate };
        assert_eq!(info.quality, Some(flac));
        assert_eq!(info.channels, Some(2));
        assert!(
            matches!(events.recv_timeout(TIMEOUT), Ok(Event::Ended { token: t }) if t == token)
        );

        let frames = left(&data);
        assert_eq!(frames.len(), RAMP_FRAMES, "{rate} Hz: output length");
        assert!(data.as_chunks::<2>().0.iter().all(|[l, r]| l == r), "{rate} Hz: channels differ");
        let what = format!("{rate} Hz");
        assert_ramp(&frames, EDGE..RAMP_FRAMES - EDGE, Duration::ZERO, &what);
        assert_eq!(engine.position(), None);
    }
}

#[test]
fn seeks_land_on_target() {
    let (mut engine, mut output, events) = engine();
    let token = engine.load(source("ramp-44100.flac"));
    output.render(4800);
    let target = Duration::from_millis(300);
    let before = engine.position().unwrap();
    let locked = engine.shared.consumer.lock().unwrap();
    engine.seek(target);
    let pending = engine.position().unwrap();
    assert!(pending.seeking);
    assert_eq!((pending.at, pending.seeks), (before.at, before.seeks));
    drop(locked);
    let frames = left(&output.render(4800));
    assert_ramp(&frames, EDGE..4000, target, "after seek");
    let position = engine.position().unwrap();
    assert_eq!(position.token, token);
    assert!(!position.seeking);
    assert_eq!(position.seeks, before.seeks + 1);
    let expected = target + Duration::from_millis(100);
    assert!(position.at.abs_diff(expected) < Duration::from_millis(1), "at {:?}", position.at);

    engine.seek(Duration::from_secs(5));
    output.render_to_end();
    assert_eq!(engine.shared.timeline().pending_seeks, 0);
    let events: Vec<_> = events.try_iter().collect();
    assert!(matches!(events[..], [Event::Started { .. }, Event::Ended { token: t }] if t == token));
}

/// Source frames from the start to `time`, rounded as the engine rounds them.
fn frames_at(time: Duration, rate: u32) -> usize {
    ((time.as_nanos() * u128::from(rate) + 500_000_000) / 1_000_000_000) as usize
}

#[test]
fn seeks_land_on_the_exact_sample() {
    // Opus decoding never converges exactly, however long the preroll.
    let cases = [("flac", 1e-6), ("mp3", 1e-6), ("ogg", 1e-6), ("m4a", 1e-6), ("opus", 1e-3)];
    let target = Duration::from_micros(271_300);
    for (ext, tolerance) in cases {
        // Played at the source rate, so no resampler edge hides an offset.
        let rate = if ext == "opus" { 48_000 } else { 44_100 };
        let (mut engine, mut output, _) = engine_at(rate);
        engine.load(source(&format!("sine.{ext}")));
        let whole = output.render_to_end();

        let (mut engine, mut output, _) = engine_at(rate);
        engine.load(source(&format!("sine.{ext}")));
        engine.seek(target);
        let part = output.render_to_end();
        let rest = &whole[frames_at(target, rate) * 2..];
        assert_eq!(part.len(), rest.len(), "{ext}: length");
        let worst = part.iter().zip(rest).map(|(p, w)| (p - w).abs()).fold(0.0, f32::max);
        assert!(worst < tolerance, "{ext}: off the unseeked decode by {worst}");
    }
}

#[test]
fn a_lossy_track_opens_with_its_measured_bitrate() {
    let (mut engine, mut output, events) = engine();
    engine.load(source("cover.mp3"));
    output.render(RATE as usize / 20);
    let Ok(Event::Started { info, .. }) = events.recv_timeout(TIMEOUT) else {
        panic!("expected a start");
    };
    assert_eq!(info, measure(&fixture("cover.mp3")).unwrap());
}

/// Bytes and length of the default audio track's packets, length untrimmed.
fn packets(name: &str) -> (u64, Duration) {
    let mut format = source::open_format(&fixture(name)).unwrap();
    let track = format.default_track(symphonia::core::formats::TrackType::Audio).unwrap();
    let (id, base) = (track.id, track.time_base.unwrap());
    let (mut bytes, mut units) = (0, 0);
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id == id {
            bytes += packet.data.len() as u64;
            units += packet.dur.get();
        }
    }
    let time = base.calc_duration(units.into()).unwrap();
    (bytes, source::std_duration(time).unwrap())
}

#[test]
fn lossy_bitrate_counts_the_audio_alone() {
    let kbps = |name| match measure(&fixture(name)).unwrap().quality {
        Some(AudioQuality::Lossy { bitrate_kbps: Some(kbps), .. }) => f64::from(kbps),
        other => panic!("{name}: {other:?}"),
    };
    assert_eq!(kbps("cover.mp3"), kbps("sine.mp3"), "the cover counts");
    // Container framing (Ogg pages, Matroska blocks) is counted with the audio.
    for name in ["sine.mp3", "cover.mp3", "sine.m4a", "sine.ogg", "sine.opus", "cover.mka"] {
        let (bytes, _) = packets(name);
        let duration = measure(&fixture(name)).unwrap().duration.unwrap();
        let exact = bytes as f64 * 8.0 / 1000.0 / duration.as_secs_f64();
        let off = (kbps(name) - exact) / exact;
        assert!((0.0..PAYLOAD_FRAMING).contains(&off.abs()), "{name}: {off:+.4}");
    }
}

#[test]
fn an_mpeg_stream_without_a_frame_count_takes_its_packets_length() {
    let path = fixture("noxing.mp3");
    let estimated = source::AudioTrack::of(source::open_format(&path).unwrap().as_ref())
        .unwrap()
        .info
        .duration
        .unwrap();
    let (bytes, length) = packets("noxing.mp3");
    assert!(estimated.abs_diff(length) > ms(20), "the estimate is exact: {estimated:?}");
    let info = measure(&path).unwrap();
    assert_eq!(info.duration, Some(length));
    let kbps = (bytes as f64 * 8.0 / 1000.0 / length.as_secs_f64()).round() as u32;
    assert!(
        matches!(info.quality, Some(AudioQuality::Lossy { bitrate_kbps: Some(k), .. }) if k == kbps)
    );
}

#[test]
fn an_mpeg_stream_without_a_frame_count_plays_and_seeks_to_its_end() {
    let (_, length) = packets("noxing.mp3");
    let frames = |time: Duration| frames_at(time, RATE) * OUTPUT_CHANNELS;
    let (mut engine, mut output, _) = engine();
    engine.load(source("noxing.mp3"));
    assert_eq!(output.render_to_end().len(), frames(length));
    let tail = ms(30);
    engine.load(source("noxing.mp3"));
    output.render(1);
    engine.seek(length - tail);
    assert_eq!(output.render_to_end().len(), frames(tail));
}

#[test]
fn live_bitrate_follows_what_is_heard() {
    let (mut engine, mut output, _events) = engine();
    engine.load(source("pcm768k.wav"));
    output.render(RATE as usize / 20);
    assert_eq!(engine.position().unwrap().bitrate_kbps, None, "too little heard");
    output.render(RATE as usize * 3 / 5);
    let kbps = engine.position().unwrap().bitrate_kbps.unwrap();
    // The last packet heard may be counted only partly.
    assert!(kbps.abs_diff(768) <= 768 / 16, "{kbps} kbps");
}

#[test]
fn downmixes_by_speaker_position() {
    let c = FRAC_1_SQRT_2;
    // One side: front + center + rear + LFE, each centered speaker split at -3 dB.
    let loudest = 1.0 + c + c + 0.5 * c;
    let surround = [
        (0.1 + 0.3 * c + 0.05 * 0.5 * c + 0.15 * c) / loudest,
        (0.2 + 0.3 * c + 0.05 * 0.5 * c + 0.25 * c) / loudest,
    ];
    for (name, expected) in [("surround51.flac", surround), ("mono.flac", [0.4, 0.4])] {
        let (mut engine, mut output, _events) = engine();
        engine.load(source(name));
        let data = output.render_to_end();
        let middle = data.len() / 4 * 2;
        let got = [data[middle], data[middle + 1]];
        for side in 0..2 {
            assert!(
                (got[side] - expected[side]).abs() < 1e-3,
                "{name}: {got:?}, expected {expected:?}"
            );
        }
    }
}

/// Renders `source` whole after setting `settings`.
fn render_with(name: &str, settings: ReplayGainSettings, gain: ReplayGain) -> Vec<f32> {
    let (mut engine, mut output, _) = engine();
    engine.set_replaygain(settings);
    engine.load(Source { gain, ..source(name) });
    output.render_to_end()
}

/// Asserts that `scaled` is `reference` times `factor`, sample by sample.
fn assert_scaled(scaled: &[f32], reference: &[f32], factor: f32, what: &str) {
    assert_eq!(scaled.len(), reference.len(), "{what}: length");
    let worst =
        scaled.iter().zip(reference).map(|(s, r)| (s - r * factor).abs()).fold(0.0, f32::max);
    assert!(worst < 1e-6, "{what}: off by {worst}");
}

#[test]
fn applies_replaygain_before_the_output() {
    let off = ReplayGainSettings { mode: ReplayGainMode::Off, ..Default::default() };
    let reference = render_with("ramp-48000.flac", off, ReplayGain::default());
    let album = ReplayGainSettings { mode: ReplayGainMode::Album, ..Default::default() };
    let gain = ReplayGain { track: None, album: Some(Gain { db: 9.0, peak: Some(0.5) }) };
    // +9 dB would raise the 0.5 peak past full scale, so the peak caps it at x2.
    assert_scaled(&render_with("ramp-48000.flac", album, gain), &reference, 2.0, "album");
}

#[test]
fn applies_the_opus_header_gain_in_every_mode() {
    let off = ReplayGainSettings { mode: ReplayGainMode::Off, ..Default::default() };
    let plain = render_with("sine.opus", off, ReplayGain::default());
    let header = render_with("gain.opus", off, ReplayGain::default());
    // The fixture states -1536 / 256 = -6 dB.
    assert_scaled(&header, &plain, gain::linear(-6.0), "off");
    let tagged = ReplayGain { track: Some(Gain { db: -3.0, peak: None }), album: None };
    let both = render_with("gain.opus", ReplayGainSettings::default(), tagged);
    assert_scaled(&both, &plain, gain::linear(-9.0), "track");
}

#[test]
fn replaygain_changes_ramp_the_decoded_track_and_retune_the_next() {
    let rate = 44_100;
    let tagged = ReplayGain { track: Some(Gain { db: -6.0, peak: None }), album: None };
    let off = ReplayGainSettings { mode: ReplayGainMode::Off, ..Default::default() };
    let play = |change: bool| {
        let (mut engine, mut output, _) = engine_at(rate);
        engine.set_replaygain(if change { ReplayGainSettings::default() } else { off });
        engine.load(Source { gain: tagged, ..source("sine.flac") });
        engine.set_next(Source { gain: tagged, ..source("sine.flac") });
        let mut data = output.render(1000);
        // The 0.6 s track outlasts the ring, so its decoding is still underway.
        if change {
            engine.set_replaygain(off);
        }
        data.extend(output.render_to_end());
        data
    };
    let (reference, changed) = (play(false), play(true));
    assert_eq!(changed.len(), reference.len(), "length");
    let old = gain::linear(-6.0);
    let at = |i: usize, factor: f32| (changed[i] - reference[i] * factor).abs() < 1e-6;
    let change = (0..changed.len()).find(|&i| !at(i, old)).expect("the change took effect") / 2;
    let first_end = frames_at(Duration::from_millis(600), rate);
    assert!((1000..first_end).contains(&change), "changed at frame {change}");
    let ramp = frames_at(GAIN_RAMP, rate);
    // Linear from the old level to the new one; near a zero crossing the change shows a frame
    // late, so a few steps of slack.
    let step = (1.0 - old) / ramp as f32;
    for i in change * 2..(change + ramp) * 2 {
        let expected = old + step * (i / 2 - change + 1) as f32;
        let slack = reference[i].abs() * step * 3.0 + 1e-6;
        assert!(
            (changed[i] - reference[i] * expected).abs() <= slack,
            "frame {} off the ramp",
            i / 2
        );
    }
    // The rest of the first track and all of the next one play at the new level.
    let after = (change + ramp) * 2..changed.len();
    assert!(after.clone().all(|i| at(i, 1.0)), "new level not reached");
}

#[test]
fn output_follows_the_heard_track_through_pause_replacement_and_end() {
    use crate::timeline::Activity;

    let (mut engine, mut output, _) = engine();
    assert_eq!(engine.shared.report(), Activity::Idle);
    engine.pause();
    engine.load(source("ramp-48000.flac"));
    output.render(0);
    assert_eq!(engine.shared.report(), Activity::Paused);

    engine.play();
    output.render(1);
    assert_eq!(engine.shared.report(), Activity::Playing);
    engine.stop_for_load();
    output.render(0);
    assert_eq!(engine.shared.report(), Activity::Waiting);
    engine.load(source("ramp-48000.flac"));
    engine.set_next(source("ramp-48000.flac"));
    output.render(RAMP_FRAMES);
    assert_eq!(engine.shared.report(), Activity::Playing);
    output.render_to_end();
    assert_eq!(engine.shared.report(), Activity::Idle);
}

#[test]
fn a_paused_replacement_stays_paused_until_cancelled_or_rejected() {
    use crate::timeline::Activity;

    let (mut engine, mut output, _) = engine();
    engine.pause();
    engine.stop_for_load();
    output.render(0);
    assert_eq!(engine.shared.report(), Activity::Paused);
    engine.stop();
    output.render(0);
    assert_eq!(engine.shared.report(), Activity::Idle);

    engine.stop_for_load();
    engine.load(source("missing.flac"));
    output.render(0);
    assert_eq!(engine.shared.report(), Activity::Idle);
}

#[test]
fn pause_holds_and_stop_silences() {
    let (mut engine, mut output, events) = engine();
    let token = engine.load(source("ramp-48000.flac"));
    output.render(4800);

    engine.pause();
    let held = engine.position();
    assert!(output.render(4800).iter().all(|&s| s == 0.0));
    assert_eq!(engine.position(), held);
    engine.play();
    let frames = left(&output.render(4800));
    assert_ramp(&frames, 0..4800, Duration::from_millis(100), "after resume");

    engine.stop();
    assert!(output.render(4800).iter().all(|&s| s == 0.0));
    assert_eq!(engine.shared.report(), timeline::Activity::Idle);
    assert_eq!(engine.position(), None);

    let missing = engine.load(source("missing.flac"));
    output.render(4800);
    let events: Vec<_> = events.try_iter().collect();
    assert!(
        matches!(
            events[..],
            [Event::Started { token: a, .. }, Event::Failed { token: b, error: Error::Open(_) }]
                if a == token && b == missing
        ),
        "{events:?}"
    );
}

#[test]
fn seek_right_after_a_paused_load_lands() {
    let (mut engine, mut output, _) = engine();
    engine.pause();
    let token = engine.load(source("ramp-48000.flac"));
    engine.seek(ms(300));
    // Paused renders do not wait for decoding: poll until the track is current.
    let deadline = std::time::Instant::now() + TIMEOUT;
    while engine.position().is_none() {
        assert!(std::time::Instant::now() < deadline, "never started");
        output.render(480);
    }
    let position = engine.position().unwrap();
    assert_eq!(position.token, token);
    assert!(position.at.abs_diff(ms(300)) < ms(1), "at {:?}", position.at);
    engine.play();
    assert_ramp(&left(&output.render(4800)), 0..4800, ms(300), "after resume");
}

#[test]
fn events_may_query_the_position() {
    let slot: Arc<std::sync::OnceLock<Arc<Shared>>> = Arc::default();
    let (tx, events) = mpsc::channel();
    let callback_slot = Arc::clone(&slot);
    let (mut engine, mut output) = Engine::with_test_output(RATE, move |event| {
        if let Some(shared) = callback_slot.get() {
            shared.position();
        }
        let _ = tx.send(event);
    })
    .unwrap();
    let _ = slot.set(Arc::clone(&engine.shared));
    engine.load(source("ramp-48000.flac"));
    output.render_to_end();
    let events: Vec<_> = events.try_iter().collect();
    assert!(matches!(events[..], [Event::Started { .. }, Event::Ended { .. }]), "{events:?}");
}

#[test]
fn volume_ramps_and_clamps() {
    let (mut engine, mut output, _events) = engine();
    engine.load(source("ramp-48000.flac"));
    output.render(4800);
    engine.set_volume(f32::NAN);
    let silent = left(&output.render(4800));
    let ramp = (crate::shared::VOLUME_RAMP.as_secs_f32() * RATE as f32) as usize;
    assert!(silent[..ramp].windows(2).all(|w| w[1].abs() <= w[0].abs() + 1e-6), "no ramp down");
    assert!(silent[ramp + 1..].iter().all(|&s| s == 0.0), "NaN is silence");
    engine.set_volume(7.0);
    let loud = left(&output.render(4800));
    assert_ramp(&loud, ramp + 1..4800, Duration::from_millis(200), "volume clamped to 1");
}

#[test]
fn replacing_a_track_ends_only_the_new_one() {
    let (mut engine, mut output, events) = engine();
    let first = engine.load(source("ramp-44100.flac"));
    output.render(4800);
    let second = engine.load(source("ramp-48000.flac"));
    let data = output.render_to_end();
    assert_eq!(left(&data).len(), RAMP_FRAMES);
    let events: Vec<_> = events.try_iter().collect();
    assert!(
        matches!(
            events[..],
            [Event::Started { token: a, .. }, Event::Started { token: b, .. }, Event::Ended { token: c }]
                if a == first && b == second && c == second
        ),
        "{events:?}"
    );
}

#[test]
fn seeks_into_a_fully_decoded_tail() {
    let (mut engine, mut output, events) = engine();
    let token = engine.load(source("ramp-48000.flac"));
    // The 0.5 s track fits the ring whole, so decoding is done before the seek.
    output.render(1);
    engine.seek(Duration::from_millis(200));
    let frames = left(&output.render(2400));
    assert_ramp(&frames, EDGE..2400, Duration::from_millis(200), "tail seek");

    output.render_to_end();
    engine.seek(Duration::ZERO);
    assert!(output.render(2400).iter().all(|&s| s == 0.0), "seek after the end heard");
    let events: Vec<_> = events.try_iter().collect();
    assert!(matches!(events[..], [Event::Started { .. }, Event::Ended { token: t }] if t == token));
}

const SINE_RATE: u64 = 44_100;
/// Where the sine fixture is cut, in source frames.
const SINE_CUT: u64 = 11_964;

/// The cut in output frames at `rate`, as the resampler rounds it.
fn sine_cut(rate: u32) -> usize {
    output_frames(SINE_CUT, rate)
}

/// Sine source frames as output frames at `rate`, as the resampler rounds them.
fn output_frames(frames: u64, rate: u32) -> usize {
    ((frames * u64::from(rate) + SINE_RATE / 2) / SINE_RATE) as usize
}

/// Token order of `Started`, `Ended` and `Failed` events, tagged by kind.
fn kinds(events: &Receiver<Event>) -> Vec<(char, Token)> {
    events
        .try_iter()
        .filter_map(|event| match event {
            Event::Started { token, .. } => Some(('s', token)),
            Event::Ended { token } => Some(('e', token)),
            Event::Failed { token, .. } => Some(('f', token)),
            _ => None,
        })
        .collect()
}

#[test]
fn joins_next_track_without_a_gap() {
    // MP3 parts are encoded on their own, so their join differs from the uncut sine a little.
    for (ext, tolerance) in [("flac", 1e-6), ("mp3", 0.01)] {
        for rate in [44_100, 48_000] {
            let what = format!("{ext} at {rate} Hz");
            let (mut engine, mut output, _) = engine_at(rate);
            engine.load(source("sine.flac"));
            let whole = output.render_to_end();

            let (mut engine, mut output, events) = engine_at(rate);
            let a = engine.load(source(&format!("sine-a.{ext}")));
            let b = engine.set_next(source(&format!("sine-b.{ext}")));
            let cut = sine_cut(rate);
            let mut joined = output.render(cut - 1);
            assert_eq!(engine.position().unwrap().token, a, "{what}");
            joined.extend(output.render(1));
            let position = engine.position().unwrap();
            assert_eq!((position.token, position.at), (b, Duration::ZERO), "{what}");
            joined.extend(output.render_to_end());

            assert_eq!(joined.len(), whole.len(), "{what}: length");
            let worst = joined.iter().zip(&whole).map(|(j, w)| (j - w).abs()).fold(0.0, f32::max);
            assert!(worst < tolerance, "{what}: off the uncut sine by {worst}");
            assert_eq!(kinds(&events), [('s', a), ('e', a), ('s', b), ('e', b)], "{what}");
        }
    }
}

#[test]
fn joins_adjacent_segments_without_a_gap() {
    // A CUE time in whole milliseconds, inside a codec frame; the MP3 part after it starts
    // through a preroll.
    let cut = ms(271);
    for ext in ["flac", "mp3"] {
        for rate in [44_100, 48_000] {
            let what = format!("{ext} at {rate} Hz");
            let name = format!("sine.{ext}");
            let (mut engine, mut output, _) = engine_at(rate);
            engine.load(source(&name));
            let whole = output.render_to_end();

            let (mut engine, mut output, events) = engine_at(rate);
            let a = engine.load(part(&name, Duration::ZERO, Some(cut)));
            let b = engine.set_next(part(&name, cut, None));
            let join = output_frames(frames_at(cut, SINE_RATE as u32) as u64, rate);
            let mut joined = output.render(join - 1);
            assert_eq!(engine.position().unwrap().token, a, "{what}");
            joined.extend(output.render(1));
            let position = engine.position().unwrap();
            assert_eq!((position.token, position.at), (b, Duration::ZERO), "{what}");
            joined.extend(output.render_to_end());

            assert_eq!(joined.len(), whole.len(), "{what}: length");
            let worst = joined.iter().zip(&whole).map(|(j, w)| (j - w).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-6, "{what}: off the uncut sine by {worst}");
            let durations: Vec<_> = events
                .try_iter()
                .filter_map(|event| match event {
                    Event::Started { token, info } => Some((token, info.duration)),
                    _ => None,
                })
                .collect();
            assert_eq!(durations, [(a, Some(cut)), (b, Some(ms(600) - cut))], "{what}");
        }
    }
}

#[test]
fn seeks_count_from_the_segment_start() {
    let segment = || part("ramp-48000.flac", ms(100), Some(ms(400)));
    let (mut engine, mut output, _) = engine_at(RATE);
    engine.load(segment());
    let frames = left(&output.render_to_end());
    assert_eq!(frames.len(), RATE as usize * 3 / 10);
    assert_ramp(&frames, 0..frames.len(), ms(100), "whole segment");

    let (mut engine, mut output, _) = engine_at(RATE);
    let token = engine.load(segment());
    engine.seek(ms(100));
    let frames = left(&output.render(4800));
    assert_ramp(&frames, 0..4800, ms(200), "after seek");
    let position = engine.position().unwrap();
    assert_eq!((position.token, position.at), (token, ms(200)));
    assert_eq!(left(&output.render_to_end()).len(), 4800);

    // Past the segment's end, though inside the file.
    let (mut engine, mut output, events) = engine_at(RATE);
    let token = engine.load(segment());
    engine.seek(ms(300));
    assert!(output.render_to_end().is_empty());
    assert_eq!(kinds(&events), [('s', token), ('e', token)]);
}

#[test]
fn segment_past_the_end_of_its_file_fails() {
    // Past the end, though within the preroll of the codecs that have one.
    for name in ["ramp-48000.flac", "sine.mp3", "sine.opus"] {
        let (mut engine, mut output, events) = engine();
        let token = engine.load(part(name, ms(620), None));
        output.render(4800);
        assert_eq!(kinds(&events), [('f', token)], "{name}");
    }
}

#[test]
fn next_track_failing_to_open_fails_at_once() {
    let (mut engine, mut output, events) = engine();
    let a = engine.load(source("sine-a.flac"));
    let missing = engine.set_next(source("missing.flac"));
    // Reported before any of the current track is heard.
    output.render(0);
    let failed = events.try_recv().unwrap();
    assert!(matches!(failed, Event::Failed { token, error: Error::Open(_) } if token == missing));
    // A rate change at the join: the resampler is flushed, still without a gap.
    let b = engine.set_next(source("ramp-48000.flac"));
    let frames = left(&output.render_to_end());
    let cut = sine_cut(RATE);
    assert_eq!(frames.len(), cut + RAMP_FRAMES);
    assert_ramp(&frames[cut..], EDGE..RAMP_FRAMES - EDGE, Duration::ZERO, "after the join");
    assert_eq!(kinds(&events), [('s', a), ('e', a), ('s', b), ('e', b)]);
}

#[test]
fn unopenable_next_track_still_replaces_the_old_one() {
    let (mut engine, mut output, events) = engine();
    // Longer than the ring, so decoding cannot reach its end before the output pulls.
    let a = engine.load(source("sine.flac"));
    engine.set_next(source("ramp-48000.flac"));
    let missing = engine.set_next(source("missing.flac"));
    let frames = left(&output.render_to_end());
    assert_eq!(frames.len(), (0.6 * f64::from(RATE)) as usize);
    let (failed, rest): (Vec<_>, Vec<_>) = kinds(&events).into_iter().partition(|k| k.0 == 'f');
    assert_eq!((failed, rest), (vec![('f', missing)], vec![('s', a), ('e', a)]));
}

#[test]
fn next_track_is_ignored_while_stopped() {
    let (mut engine, mut output, events) = engine();
    engine.set_next(source("missing.flac"));
    engine.set_next(source("ramp-48000.flac"));
    assert!(output.render(4800).iter().all(|&s| s == 0.0));
    assert_eq!(kinds(&events), []);
}

#[test]
fn changes_after_decoding_moved_on_replay_the_heard_track() {
    for change in ["seek", "set next", "set unopenable", "clear next"] {
        let (mut engine, mut output, events) = engine();
        // The 0.5 s track fills the ring whole, so decoding moves on to the next one.
        let a = engine.load(source("ramp-48000.flac"));
        let b = engine.set_next(source("ramp-44100.flac"));
        output.render(4800);
        let start = std::time::Instant::now();
        while engine.shared.timeline().pending_marks() < 2 {
            assert!(start.elapsed() < TIMEOUT, "{change}: decoding never moved on");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut failed = None;
        let (resume, follower) = match change {
            "seek" => {
                engine.seek(Duration::from_millis(300));
                (Duration::from_millis(300), Some(b))
            }
            "set next" => {
                (Duration::from_millis(100), Some(engine.set_next(source("ramp-96000.flac"))))
            }
            "set unopenable" => {
                failed = Some(engine.set_next(source("missing.flac")));
                (Duration::from_millis(100), None)
            }
            _ => {
                engine.clear_next();
                (Duration::from_millis(100), None)
            }
        };
        let mut frames = left(&output.render(1));
        assert_eq!(engine.position().unwrap().seeks, u64::from(change == "seek"));
        frames.extend(left(&output.render_to_end()));
        let rest = RAMP_FRAMES - (resume.as_secs_f64() * f64::from(RATE)) as usize;
        let expected = rest + if follower.is_some() { RAMP_FRAMES } else { 0 };
        assert_eq!(frames.len(), expected, "{change}: length");
        let edge = if change == "seek" { EDGE } else { 0 };
        assert_ramp(&frames, edge..rest - EDGE, resume, change);
        let mut order = vec![('s', a)];
        order.extend(failed.map(|t| ('f', t)));
        order.push(('e', a));
        order.extend(follower.into_iter().flat_map(|t| [('s', t), ('e', t)]));
        assert_eq!(kinds(&events), order, "{change}");
    }
}

#[test]
fn skipping_plays_the_next_track_whole() {
    for decoded in [false, true] {
        let (mut engine, mut output, events) = engine();
        // Decoding stays in the 0.6 s track while the ring is full, and moves past the 0.5 s one.
        let a = engine.load(source(if decoded { "ramp-48000.flac" } else { "sine.flac" }));
        let b = engine.set_next(source("ramp-44100.flac"));
        output.render(480);
        let start = std::time::Instant::now();
        while decoded && engine.shared.timeline().pending_marks() < 2 {
            assert!(start.elapsed() < TIMEOUT, "decoding never moved on");
            std::thread::sleep(ms(1));
        }
        engine.skip_to(b);
        let frames = left(&output.render_to_end());
        assert_eq!(frames.len(), RAMP_FRAMES, "decoded: {decoded}");
        assert_ramp(&frames, EDGE..RAMP_FRAMES - EDGE, Duration::ZERO, "skipped to");
        assert_eq!(kinds(&events), [('s', a), ('s', b), ('e', b)]);
    }
}

#[test]
fn skipping_to_the_heard_track_leaves_it_playing() {
    let (mut engine, mut output, events) = engine();
    let a = engine.load(source("ramp-48000.flac"));
    let b = engine.set_next(source("ramp-44100.flac"));
    output.render(RAMP_FRAMES + 4800);
    engine.skip_to(b);
    assert_eq!(left(&output.render_to_end()).len(), RAMP_FRAMES - 4800);
    assert_eq!(kinds(&events), [('s', a), ('e', a), ('s', b), ('e', b)]);
}

#[test]
fn skipping_to_a_track_heard_to_its_end_does_not_repeat_it() {
    let (mut engine, mut output, events) = engine();
    let a = engine.load(source("ramp-48000.flac"));
    let b = engine.set_next(source("ramp-44100.flac"));
    assert_eq!(left(&output.render_to_end()).len(), 2 * RAMP_FRAMES);
    engine.skip_to(b);
    assert!(output.render_to_end().is_empty());
    assert_eq!(kinds(&events), [('s', a), ('e', a), ('s', b), ('e', b)]);
}

#[test]
fn skipping_to_an_unopenable_track_silences_the_heard_one() {
    let (mut engine, mut output, events) = engine();
    let a = engine.load(source("sine.flac"));
    let missing = engine.set_next(source("missing.flac"));
    output.render(480);
    engine.skip_to(missing);
    assert!(output.render_to_end().is_empty());
    // The failure is reported at once, maybe before the start of the heard track is.
    let mut got = kinds(&events);
    got.sort_by_key(|(kind, _)| *kind);
    assert_eq!(got, [('f', missing), ('s', a)]);
}

#[test]
fn probes_containers_lofty_cannot_read() {
    let near = |got: Option<Duration>| {
        got.is_some_and(|d| d.abs_diff(Duration::from_millis(500)).as_millis() < 30)
    };
    let caf = probe(&fixture("alac.caf")).unwrap().info;
    let lossless = AudioQuality::Lossless { codec: Codec::Alac, bits: Some(16), sample_rate: RATE };
    assert_eq!((caf.quality, caf.channels), (Some(lossless), Some(2)));
    assert!(near(caf.duration), "{:?}", caf.duration);
    let webm = probe(&fixture("opus.webm")).unwrap();
    let r128 = (webm.tags.r128_track_gain.as_deref(), webm.tags.r128_album_gain.as_deref());
    assert_eq!(r128, (Some("-2560"), Some("512")));
    let webm = webm.info;
    assert!(
        matches!(
            webm.quality,
            Some(AudioQuality::Lossy { codec: Codec::Opus, bitrate_kbps: Some(_) })
        ),
        "{:?}",
        webm.quality
    );
    // Matroska states the duration of the segment only.
    assert!(near(webm.duration), "{:?}", webm.duration);
}

#[test]
fn reads_matroska_tags_by_spec_and_as_ffmpeg_writes_them() {
    let some = |value: &str| Some(value.to_owned());
    let base = Tags {
        title: some("Title"),
        album: some("Album"),
        album_artists: vec!["AA".into()],
        disc: Some(1),
        track: Some(2),
        ..Tags::default()
    };
    let ffmpeg =
        Tags { artists: vec!["Artist".into()], track_gain: some("-6.50 dB"), ..base.clone() };
    assert_eq!(probe(&fixture("ffmpeg.mka")).unwrap().tags, ffmpeg);
    // The track inherits the album artist; the track TITLE wins over the segment title.
    let spec = Tags { artists: vec!["AA".into()], album_gain: some("-7.00 dB"), ..base };
    assert_eq!(probe(&fixture("spec.mka")).unwrap().tags, spec);
    // A video track renames the levels: album level is MOVIE then.
    let video = Tags {
        title: some("Title"),
        artists: vec!["Artist".into()],
        album: some("Album"),
        album_artists: vec!["Artist".into()],
        track: Some(2),
        ..Tags::default()
    };
    assert_eq!(probe(&fixture("video.webm")).unwrap().tags, video);
}

#[test]
fn older_tag_blocks_fill_gaps() {
    let tags = probe(&fixture("id3.mp3")).unwrap().tags;
    let expected =
        Tags { title: Some("Title".into()), album: Some("Album".into()), ..Tags::default() };
    assert_eq!(tags, expected);
}

#[test]
fn heard_returns_what_the_output_took() {
    let (mut engine, mut output, _events) = engine();
    let mut heard = vec![[1.0; 2]; 2400];
    engine.heard(&mut heard);
    assert!(heard.iter().all(|&frame| frame == [0.0; 2]), "nothing played yet");

    engine.load(source("ramp-48000.flac"));
    let first = output.render(4800);
    engine.heard(&mut heard);
    assert_eq!(
        heard.as_flattened(),
        &first[4800..],
        "the last frames heard, not those decoded ahead"
    );

    // A seek flushes the ring and numbers the frames after it again.
    engine.seek(ms(300));
    let after = output.render(4800);
    engine.heard(&mut heard);
    assert_eq!(heard.as_flattened(), &after[4800..]);

    // Channels stay apart: a downmix gives this fixture's sides different levels.
    let (mut engine, mut output, _events) = self::engine();
    engine.load(source("surround51.flac"));
    let rendered = output.render(4800);
    engine.heard(&mut heard);
    assert_eq!(heard.as_flattened(), &rendered[4800..]);
    assert!(heard[0][0] != heard[0][1], "left and right differ: {:?}", heard[0]);
}

#[test]
fn plays_and_seeks_96khz_m4a_at_its_codec_rate() {
    let (mut engine, mut output, events) = engine();
    engine.load(source("sine-96000.m4a"));
    let frames = left(&output.render_to_end());
    let Ok(Event::Started { info, .. }) = events.recv_timeout(TIMEOUT) else {
        panic!("expected a start");
    };
    let duration = info.duration.unwrap();
    assert_eq!(frames.len(), frames_at(duration, RATE), "output length at 48 kHz");

    // 0.3 s of 440 Hz in the steady middle holds ~132 rising zero crossings (220 Hz would hold 66).
    let middle = &frames[RATE as usize / 10..RATE as usize * 4 / 10];
    let crossings = middle.windows(2).filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0).count();
    assert!((130..=134).contains(&crossings), "rising crossings in 0.3 s: {crossings}");

    // Seek at the source rate so the window maps timestamps in the codec's rate.
    let target = Duration::from_micros(271_300);
    let (mut engine, mut output, _) = engine_at(96_000);
    engine.load(source("sine-96000.m4a"));
    let whole = output.render_to_end();

    let (mut engine, mut output, _) = engine_at(96_000);
    engine.load(source("sine-96000.m4a"));
    engine.seek(target);
    let part = output.render_to_end();
    let rest = &whole[frames_at(target, 96_000) * 2..];
    assert_eq!(part.len(), rest.len(), "seeked length");
    let worst = part.iter().zip(rest).map(|(p, w)| (p - w).abs()).fold(0.0, f32::max);
    assert!(worst < 1e-6, "off the unseeked decode by {worst}");
}

#[test]
fn rewind_keeps_prepared_tracks_after_eviction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entry.audio");
    std::fs::copy(fixture("noxing.mp3"), &path).unwrap();
    let cached = Source { input: Input::File(path.clone()), ..source("noxing.mp3") };
    let next = Prepared::cached(cached, Some("mp3")).unwrap();
    assert_eq!(
        next.track.as_ref().unwrap().info.quality,
        measure(&fixture("noxing.mp3")).unwrap().quality
    );
    std::fs::remove_file(path).unwrap();
    rewind_prepared(next);
}

pub(super) fn rewind_prepared(next: Prepared) {
    let (mut engine, mut output, events) = engine();
    let a = engine.load(source("ramp-48000.flac"));
    let b = engine.set_next(next);
    output.render(4800);
    let at = std::time::Instant::now();
    while engine.shared.timeline().pending_marks() < 2 {
        assert!(at.elapsed() < TIMEOUT);
        std::thread::sleep(ms(1));
    }
    // Hold the first command in seek_heard until both interrupts are pending.
    let locked = engine.shared.consumer.lock().unwrap();
    engine.seek(ms(200));
    engine.seek(ms(300));
    drop(locked);
    let samples = output.render_to_end();
    assert!(samples.len() > RAMP_FRAMES * 2);
    assert_eq!(kinds(&events), [('s', a), ('e', a), ('s', b), ('e', b)]);
}
