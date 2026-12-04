use std::backtrace::Backtrace;
use std::thread;

use crate::consts::PANIC_EXIT_CODE;
use crate::terminal;

/// A panic on any thread restores the terminal, logs, then ends the whole process.
///
/// Terminal restore comes first so the shell stays usable even if logging fails.
pub fn install() {
    std::panic::set_hook(Box::new(|info| {
        terminal::restore();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string payload>");
        let location = info.location().map(ToString::to_string).unwrap_or_default();
        let thread = thread::current().name().unwrap_or("<unnamed>").to_owned();
        let backtrace = Backtrace::force_capture();
        tracing::error!("panic on thread '{thread}' at {location}: {payload}\n{backtrace}");
        std::process::exit(PANIC_EXIT_CODE);
    }));
}
