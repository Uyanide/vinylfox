use config::{Config, Setting, Value};
use library::Library;
use playback::session::Session;
use std::path::Path;

pub fn library_settings(config: &config::LibraryConfig) -> library::Settings {
    library::Settings { roots: config.roots.clone(), separators: config.artist_separators.clone() }
}

pub fn replaygain(config: &config::ReplayGainConfig) -> engine::ReplayGainSettings {
    use config::ReplayGainMode;
    let mode = match config.mode {
        ReplayGainMode::Track => engine::ReplayGainMode::Track,
        ReplayGainMode::Album => engine::ReplayGainMode::Album,
        ReplayGainMode::Off => engine::ReplayGainMode::Off,
    };
    engine::ReplayGainSettings {
        mode,
        preamp_db: config.preamp_db,
        untagged_db: config.untagged_db,
    }
}

pub fn save(
    config: &mut Config,
    path: &Path,
    setting: Setting,
    value: Value,
    library: &Library,
    session: &Session,
) -> anyhow::Result<bool> {
    let before = setting.read(config);
    setting.save(config, path, value)?;
    let changed = setting.read(config) != before;
    if changed {
        apply(&[setting], config, library, session);
    }
    Ok(changed)
}

/// Has the settings that `config` changed take effect where nothing reads them anew.
pub fn apply(changed: &[Setting], config: &Config, library: &Library, session: &Session) {
    use config::Setting::*;

    let (mut scan, mut gain) = (false, false);
    for setting in changed {
        match setting {
            Roots | Separators => scan = true,
            Mode | Preamp | Untagged => gain = true,
            Accent | Cover | CoverAccent | Spectrum | SpectrumGain | FrameRate | Translation
            | LyricsEnabled | Sources | Online | Provider(..) | CacheSize | MediaControls
            | DiscordStatus | KeepOnClose | Device | Level | Graphics | Background | Colors => {}
        }
    }
    // Once for both, as each configuration starts a sync.
    if scan {
        library.configure(&library_settings(&config.library));
    }
    if gain && let Some(engine) = session.player().engine() {
        engine.set_replaygain(replaygain(&config.playback.replaygain));
    }
}
