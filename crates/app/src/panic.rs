use crate::terminal::{self, host};
use std::backtrace::Backtrace;
use std::thread;
use std::time::Instant;

/// Exit code of a process ended by a panic on any thread.
const PANIC_EXIT_CODE: i32 = 101;

/// A panic on any thread restores the terminal, logs, then ends the whole process.
///
/// Terminal restore comes first so the shell stays usable even if logging fails.
pub fn install() {
    std::panic::set_hook(Box::new(|info| {
        host::restore();
        host::await_restored(Instant::now() + host::RESTORE_TIMEOUT);
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string payload>");
        let location = info.location().map(ToString::to_string).unwrap_or_default();
        let thread = thread::current().name().unwrap_or("<unnamed>").to_owned();
        let backtrace = Backtrace::force_capture();
        let message = format!("panic on thread '{thread}' at {location}: {payload}\n{backtrace}");
        // A process that only runs a terminal keeps no log.
        if tracing::dispatcher::has_been_set() {
            tracing::error!("{message}");
        } else {
            terminal::report(&message);
        }
        std::process::exit(PANIC_EXIT_CODE);
    }));
}
