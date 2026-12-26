use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};

#[derive(Debug, Default, Parser)]
#[command(version, about)]
pub struct Cli {
    /// Config file to read instead of the platform default.
    #[arg(long, value_name = "FILE", global = true)]
    pub config: Option<PathBuf>,
    /// Data directory to use instead of the platform default.
    #[arg(long, value_name = "DIR", global = true)]
    pub data_dir: Option<PathBuf>,
    /// Start playing right away, from where playback last stopped.
    #[arg(long)]
    pub play: bool,
    /// Panic on a background thread shortly after startup.
    #[cfg(debug_assertions)]
    #[arg(long, hide = true)]
    pub debug_panic: bool,
    #[command(subcommand)]
    pub verb: Option<Verb>,
}

impl Cli {
    /// What the process was started with; ends it if that makes no sense.
    pub fn read() -> Self {
        Self::parse().checked().unwrap_or_else(|err| err.exit())
    }

    /// clap would take `--play` ahead of a subcommand, which then went without it.
    fn checked(self) -> Result<Self, clap::Error> {
        if self.play && self.verb.is_some() {
            let message = "'--play' belongs after the subcommand";
            return Err(Self::command().error(ErrorKind::ArgumentConflict, message));
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum Verb {
    /// Start the player in the background, or keep the running one there.
    #[cfg(unix)]
    Background {
        /// Start playing right away, from where playback last stopped.
        #[arg(long)]
        play: bool,
    },
    /// Run without a terminal until stopped by a signal or the media controls.
    Headless {
        /// Retry audio initialization until it succeeds or a client connects.
        /// On connection, try once more and start even if playback is unavailable.
        /// A missing configured device still falls back to the system default.
        #[cfg(unix)]
        #[arg(long)]
        wait_for_output: bool,
        /// Start playing right away, from where playback last stopped.
        #[arg(long)]
        play: bool,
    },
    /// Stop the player that is using the data directory.
    #[cfg(unix)]
    Kill,
    /// The player of a process that starts one for its terminal.
    #[cfg(unix)]
    #[command(hide = true)]
    Player {
        #[arg(long)]
        play: bool,
    },
    /// Whether this build takes the config, for a player about to go on as it.
    #[cfg(unix)]
    #[command(hide = true)]
    Check,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_taken_on_either_side_of_the_subcommand() {
        for args in
            [["--data-dir", "d", "headless", "--play"], ["headless", "--play", "--data-dir", "d"]]
        {
            let cli = Cli::try_parse_from(["app"].into_iter().chain(args)).unwrap();
            assert_eq!(cli.data_dir, Some("d".into()));
            assert!(matches!(cli.verb, Some(Verb::Headless { play: true, .. })));
        }
    }

    #[test]
    fn play_is_not_lost_ahead_of_a_subcommand() {
        let read = |args: &[&str]| Cli::try_parse_from(args).unwrap().checked();
        assert!(read(&["app", "--play"]).unwrap().play);
        assert!(read(&["app", "--play", "headless"]).is_err());
        assert!(read(&["app", "headless", "--play"]).is_ok());
    }
}
