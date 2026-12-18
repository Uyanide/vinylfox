//! The end of the Windows session as a quit. Logoff and shutdown reach a console program only
//! through its windows: their console events go to services alone.

use crate::{
    consts::APP_NAME,
    event::{AppEvent, QuitReason},
    hidden_window::{self, HiddenWindow},
};
use std::sync::{OnceLock, mpsc::Sender};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::WindowsAndMessaging::{WM_ENDSESSION, WM_QUERYENDSESSION},
};

/// Where the window procedure, which takes no context, sends the quit.
static QUIT: OnceLock<Sender<AppEvent>> = OnceLock::new();

/// Starts a thread whose hidden window outlives the main loop; process exit ends it.
pub fn spawn(tx: Sender<AppEvent>) -> std::io::Result<()> {
    let _ = QUIT.set(tx);
    std::thread::Builder::new().name("session".into()).spawn(|| {
        let window = HiddenWindow::new(&format!("{APP_NAME}-session"), Some(procedure));
        if let Err(err) = &window {
            tracing::warn!(%err, "cannot watch for the end of the session");
            return;
        }
        while let Some(message) = hidden_window::next_message() {
            hidden_window::dispatch(&message);
        }
    })?;
    Ok(())
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION if wparam.0 != 0 => {
            if let Some(tx) = QUIT.get() {
                let _ = tx.send(AppEvent::Quit(QuitReason::Signal("session end")));
            }
            // The session may end as soon as this returns; holding it leaves the time until
            // Windows gives up waiting, and the process exits once the app has quit.
            loop {
                std::thread::park();
            }
        }
        // SAFETY: forwards what Windows passed in.
        _ => unsafe { hidden_window::default_procedure(window, message, wparam, lparam) },
    }
}
