use std::f32::consts::FRAC_1_SQRT_2;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use provider::{AudioQuality, Codec, Input, ReplayGain, Source};

use super::*;

const RATE: u32 = 48_000;
/// Rise of the ramp fixtures per second; they last 0.5 s.
const SLOPE: f32 = 0.9;
const RAMP_FRAMES: usize = RATE as usize / 2;
/// Frames at both ends where the resampler filter bends the ramp.
const EDGE: usize = 1000;
const TIMEOUT: Duration = Duration::from_secs(5);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn source(name: &str) -> Source {
    Source { input: Input::File(fixture(name)), segment: None, gain: ReplayGain::default() }
}

fn engine() -> (Engine, TestOutput, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let (engine, output) = Engine::with_test_output(RATE, move |event| {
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
    engine.seek(target);
    let frames = left(&output.render(4800));
    assert_ramp(&frames, EDGE..4000, target, "after seek");
    let position = engine.position().unwrap();
    assert_eq!(position.token, token);
    let expected = target + Duration::from_millis(100);
    assert!(position.at.abs_diff(expected) < Duration::from_millis(1), "at {:?}", position.at);

    engine.seek(Duration::from_secs(5));
    output.render_to_end();
    let events: Vec<_> = events.try_iter().collect();
    assert!(matches!(events[..], [Event::Started { .. }, Event::Ended { token: t }] if t == token));
}

#[test]
fn live_bitrate_follows_what_is_heard() {
    let (mut engine, mut output, _events) = engine();
    engine.load(source("pcm768k.wav"));
    output.render(RATE as usize / 20);
    assert_eq!(engine.position().unwrap().bitrate_kbps, None, "too little heard");
    output.render(RATE as usize * 2 / 5);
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
    let ramp = (consts::VOLUME_RAMP.as_secs_f32() * RATE as f32) as usize;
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

#[test]
fn probes_containers_lofty_cannot_read() {
    let near = |got: Option<Duration>| {
        got.is_some_and(|d| d.abs_diff(Duration::from_millis(500)).as_millis() < 30)
    };
    let caf = probe(&fixture("alac.caf")).unwrap().info;
    let lossless = AudioQuality::Lossless { codec: Codec::Alac, bits: Some(16), sample_rate: RATE };
    assert_eq!((caf.quality, caf.channels), (Some(lossless), Some(2)));
    assert!(near(caf.duration), "{:?}", caf.duration);
    let webm = probe(&fixture("opus.webm")).unwrap().info;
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
