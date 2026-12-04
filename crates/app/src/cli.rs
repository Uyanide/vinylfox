use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Default, Parser)]
#[command(version, about)]
pub struct Cli {
    /// Config file to read instead of the platform default.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Data directory to use instead of the platform default.
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// Panic on a background thread shortly after startup.
    #[cfg(debug_assertions)]
    #[arg(long, hide = true)]
    pub debug_panic: bool,
}
