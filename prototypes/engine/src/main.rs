//! Playback-engine prototype: decode thread -> DSP -> ring -> cpal, without UI.

mod consts;
mod decode;
mod output;
mod resample;
mod server;
mod shared;
mod stream;
mod tap;

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_channel::RecvTimeoutError;

use decode::{DecodeCmd, Engine, SourceSpec};
use output::OutputCmd;
use shared::Shared;

const USAGE: &str = "\
usage:
  engine-proto play [options] <source>...
  engine-proto analyze <tap.wav>

sources: a file path, sim:<path> (served by the local test server), or an http(s) URL

options:
  --host pipewire|pulse|alsa|default   audio host (default pipewire)
  --device <substring>                 output device id/description filter
  --volume <0..1>                      initial volume (default 1)
  --gain-db <dB>                       fixed pre-volume gain
  --tap <file.wav>                     write post-gain PCM (volume is applied later)
  --period <frames|default>            callback period (default 1024; `default` = host's)
  --exit-at-end                        quit when the queue is done
  --cache-dir <dir>                    online cache (default ./cache)
  --rate <bytes/s>                     test server throttle
  --ttl <secs>                         test server URL lifetime
  --drop-after <bytes>                 test server cuts its first response
  --latency <ms>                       test server delay before each response

stdin commands: s <secs> | n | p | v <0..1> | d | o <substring|default> | i | q";

struct Args {
    host: String,
    device: Option<String>,
    volume: f32,
    gain_db: f32,
    tap: Option<PathBuf>,
    exit_at_end: bool,
    cache_dir: PathBuf,
    rate: Option<u64>,
    ttl: Option<u64>,
    drop_after: Option<u64>,
    latency_ms: u64,
    period: Option<u32>,
    sources: Vec<String>,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args> {
    let mut a = Args {
        host: "pipewire".into(),
        device: None,
        volume: 1.0,
        gain_db: 0.0,
        tap: None,
        exit_at_end: false,
        cache_dir: "cache".into(),
        rate: None,
        ttl: None,
        drop_after: None,
        latency_ms: 0,
        period: Some(consts::output::PERIOD_FRAMES),
        sources: Vec::new(),
    };
    while let Some(arg) = it.next() {
        let mut val = || it.next().context("missing option value");
        match arg.as_str() {
            "--host" => a.host = val()?,
            "--device" => a.device = Some(val()?),
            "--volume" => a.volume = val()?.parse()?,
            "--gain-db" => a.gain_db = val()?.parse()?,
            "--tap" => a.tap = Some(val()?.into()),
            "--exit-at-end" => a.exit_at_end = true,
            "--cache-dir" => a.cache_dir = val()?.into(),
            "--rate" => a.rate = Some(val()?.parse()?),
            "--ttl" => a.ttl = Some(val()?.parse()?),
            "--drop-after" => a.drop_after = Some(val()?.parse()?),
            "--latency" => a.latency_ms = val()?.parse()?,
            "--period" => {
                let v = val()?;
                a.period = if v == "default" { None } else { Some(v.parse()?) };
            }
            s if s.starts_with("--") => bail!("unknown option {s}"),
            _ => a.sources.push(arg),
        }
    }
    Ok(a)
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let mut argv = std::env::args().skip(1);
    match argv.next().as_deref() {
        Some("play") => play(parse_args(argv)?),
        Some("analyze") => tap::analyze(&PathBuf::from(argv.next().context(USAGE)?)),
        _ => {
            eprintln!("{USAGE}");
            Ok(())
        }
    }
}

fn play(args: Args) -> Result<()> {
    shared::elapsed_secs();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let client = reqwest::Client::new();

    let sim_files: Vec<PathBuf> =
        args.sources.iter().filter_map(|s| s.strip_prefix("sim:")).map(PathBuf::from).collect();
    let server = if sim_files.is_empty() {
        None
    } else {
        let cfg = server::ServerConfig {
            files: sim_files.clone(),
            rate: args.rate,
            url_ttl: args.ttl.map_or(consts::server::URL_TTL, Duration::from_secs),
            drop_after: args.drop_after,
            latency: Duration::from_millis(args.latency_ms),
        };
        Some(rt.block_on(server::Server::start(cfg))?)
    };

    let mut sim_id = 0;
    let queue = args
        .sources
        .iter()
        .map(|s| {
            if let Some(path) = s.strip_prefix("sim:") {
                let id = sim_id;
                sim_id += 1;
                let resolve_url = server.as_ref().unwrap().resolve_url(id);
                let client = client.clone();
                let resolver: stream::Resolver = Arc::new(move || {
                    let (client, url) = (client.clone(), resolve_url.clone());
                    Box::pin(async move {
                        let resp = client.get(url).send().await.map_err(std::io::Error::other)?;
                        resp.text().await.map_err(std::io::Error::other)
                    })
                });
                let name = PathBuf::from(path);
                let name = name.file_name().unwrap().to_string_lossy().into_owned();
                SourceSpec::Online { cache: args.cache_dir.join(format!("sim-{id}-{name}")), label: name, resolver }
            } else if s.starts_with("http://") || s.starts_with("https://") {
                let url = s.clone();
                let resolver: stream::Resolver = Arc::new(move || {
                    let url = url.clone();
                    Box::pin(async move { Ok(url) })
                });
                let name = s.rsplit('/').next().unwrap_or("stream").to_string();
                SourceSpec::Online { cache: args.cache_dir.join(format!("url-{name}")), label: name, resolver }
            } else {
                SourceSpec::File(s.into())
            }
        })
        .collect();

    let host = output::host_from_name(&args.host)?;
    let rate = output::probe_rate(&host, &args.device)?;
    let channels = consts::output::CHANNELS as usize;
    let capacity = (consts::ring::CAPACITY.as_secs_f64() * rate as f64) as usize * channels;
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let shared = Arc::new(Shared::new(consumer, rate, channels, args.volume));
    let tap = match &args.tap {
        Some(p) => Some(tap::WavTap::create(p, rate, channels as u16)?),
        None => None,
    };

    let (out_tx, out_rx) = crossbeam_channel::bounded(16);
    let out_handle = {
        let (shared, tx, device, period) = (shared.clone(), out_tx.clone(), args.device.clone(), args.period);
        std::thread::Builder::new()
            .name("output".into())
            .spawn(move || output::run(host, device, period, shared, tx, out_rx))?
    };

    let (dec_tx, dec_rx) = crossbeam_channel::unbounded();
    let gain = 10f32.powf(args.gain_db / 20.0);
    let engine = Engine::new(shared.clone(), producer, dec_rx, queue, tap, gain, rt.handle().clone(), client);
    let cancel = engine.current_cancel.clone();
    let exit_at_end = args.exit_at_end;
    let dec_handle = std::thread::Builder::new().name("decode".into()).spawn(move || engine.run(exit_at_end))?;

    let (line_tx, line_rx) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut last_underrun = 0;
    let mut last_underrun_log = Instant::now();
    loop {
        shared.report_markers();
        let underrun = shared.underrun_frames.load(Ordering::Relaxed);
        if underrun != last_underrun && last_underrun_log.elapsed() >= consts::status::UNDERRUN_LOG_INTERVAL {
            last_underrun_log = Instant::now();
            log!("underrun: +{} frames (total {underrun})", underrun - last_underrun);
            last_underrun = underrun;
        }
        if dec_handle.is_finished() {
            break;
        }
        let line = match line_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(l) => l,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        let mut words = line.split_whitespace();
        let now = Instant::now();
        match (words.next(), words.next()) {
            (Some("s"), Some(t)) => {
                if let Ok(t) = t.parse() {
                    let _ = dec_tx.send(DecodeCmd::Seek(t, now));
                }
            }
            (Some("n"), _) => {
                // Send first: the cancelled read checks for this command.
                let _ = dec_tx.send(DecodeCmd::Next(now));
                if let Some(c) = cancel.lock().unwrap().as_ref() {
                    c.cancel();
                }
            }
            (Some("p"), _) => {
                let p = !shared.paused.fetch_xor(true, Ordering::Relaxed);
                log!("paused: {p}");
            }
            (Some("v"), Some(v)) => {
                if let Ok(v) = v.parse::<f32>() {
                    shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
                    log!("volume {v} set at unix {:.3}", wall.as_secs_f64());
                }
            }
            (Some("d"), _) => {
                let _ = out_tx.send(OutputCmd::ListDevices);
            }
            (Some("o"), d) => {
                let d = d.filter(|d| *d != "default").map(str::to_string);
                let _ = out_tx.send(OutputCmd::Switch(d));
            }
            (Some("i"), _) => print_stats(&shared),
            (Some("q"), _) => break,
            _ => log!("unknown command: {line}"),
        }
    }
    let _ = dec_tx.send(DecodeCmd::Quit);
    if let Some(c) = cancel.lock().unwrap().as_ref() {
        c.cancel();
    }
    let _ = dec_handle.join();
    shared.report_markers();
    print_stats(&shared);
    let _ = out_tx.send(OutputCmd::Quit);
    let _ = out_handle.join();
    Ok(())
}

fn print_stats(shared: &Shared) {
    let rate = shared.sample_rate as f64;
    log!(
        "stats: played {:.2} s, underrun {:.1} ms, callbacks {}, max callback gap {:.1} ms",
        shared.consumed.load(Ordering::Relaxed) as f64 / rate,
        shared.underrun_frames.load(Ordering::Relaxed) as f64 / rate * 1e3,
        shared.callbacks.load(Ordering::Relaxed),
        shared.max_callback_gap_ns.load(Ordering::Relaxed) as f64 / 1e6,
    );
}
