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
    use config::Setting::*;

    let before = setting.read(config);
    setting.save(config, path, value)?;
    let changed = setting.read(config) != before;
    match setting {
        Roots | Separators if changed => library.configure(&library_settings(&config.library)),
        Mode | Preamp | Untagged => {
            if let Some(engine) = session.player().engine() {
                engine.set_replaygain(replaygain(&config.playback.replaygain));
            }
        }
        Roots | Separators | Accent | Cover | CoverAccent | Spectrum | SpectrumGain | FrameRate
        | Translation | LyricsEnabled | Sources | Online | Provider(..) | CacheSize
        | MediaControls | DiscordStatus | KeepOnClose | Device | Level | Graphics | Background
        | Colors => {}
    }
    Ok(changed)
}
