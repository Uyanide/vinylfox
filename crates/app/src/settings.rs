use config::{Config, Setting, Value};
use library::Library;
use playback::session::Session;
use std::{path::Path, time::Instant};
use ui::{Ui, notice::Tone};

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

pub fn devices(ui: &mut Ui, config: &Config) {
    let devices =
        engine::devices(None).inspect_err(|err| tracing::warn!("cannot list devices: {err}")).ok();
    ui.devices(config, devices);
}

pub fn save(
    (config, path): (&mut Config, &Path),
    setting: Setting,
    value: Value,
    library: &Library,
    session: &Session,
    ui: &mut Ui,
    now: Instant,
) {
    use config::Setting::*;

    let before = setting.read(config);
    if let Err(err) = setting.save(config, path, value) {
        tracing::error!("cannot save {}: {err:#}", setting.name());
        ui.notify(ui::strings::SAVE_FAILED.into(), Tone::Attention, now);
        return;
    }
    let changed = setting.read(config) != before;
    match setting {
        Roots | Separators if changed => library.configure(&library_settings(&config.library)),
        Mode | Preamp | Untagged => {
            if let Some(engine) = session.player().engine() {
                engine.set_replaygain(replaygain(&config.playback.replaygain));
            }
        }
        Roots | Separators | Accent | Spectrum | Device | Level => {}
    }
    ui.setting_saved(config, setting, changed, now);
}
