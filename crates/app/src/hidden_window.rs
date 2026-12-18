//! Hidden top-level windows, for what Windows delivers to windows only: SMTC attaches to a
//! top-level window of the process, and session-end messages reach top-level windows.
//!
//! A message-only window would do neither: it receives no broadcasts, and `GetForWindow`
//! requires a top-level window.

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
            PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, UnregisterClassW,
            WINDOW_EX_STYLE, WM_DESTROY, WNDCLASSW, WNDPROC, WS_OVERLAPPED,
        },
    },
    core::{HSTRING, PCWSTR},
};

/// A window of the thread that created it; it is never shown.
pub struct HiddenWindow {
    hwnd: HWND,
    class: HSTRING,
    instance: HINSTANCE,
}

impl HiddenWindow {
    /// `class` names the window class, registered here and unique per process; without a
    /// `procedure` the window handles every message the default way.
    pub fn new(class: &str, procedure: WNDPROC) -> windows::core::Result<Self> {
        let class = HSTRING::from(class);
        // SAFETY: plain Win32 calls with a class name that outlives the window.
        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let description = WNDCLASSW {
                lpfnWndProc: procedure.or(Some(default_procedure)),
                hInstance: instance,
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            if RegisterClassW(&description) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                &class,
                &class,
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            );
            match hwnd {
                Ok(hwnd) => Ok(Self { hwnd, class, instance }),
                Err(err) => {
                    let _ = UnregisterClassW(&class, Some(instance));
                    Err(err)
                }
            }
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// An address other threads can post to.
    pub fn handle(&self) -> WindowHandle {
        WindowHandle(self.hwnd.0 as isize)
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: the window and class this value created, on the thread that created them.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(&self.class, Some(self.instance));
        }
    }
}

/// A window address that crosses threads; posting to a destroyed window fails harmlessly.
#[derive(Clone, Copy)]
pub struct WindowHandle(isize);

impl WindowHandle {
    pub fn post(self, message: u32) {
        // SAFETY: posting takes any handle and fails on one that is gone.
        let _ =
            unsafe { PostMessageW(Some(HWND(self.0 as *mut _)), message, WPARAM(0), LPARAM(0)) };
    }
}

/// Handles a message the default way, and ends the thread's message loop once the window is
/// destroyed: a `WM_CLOSE` sent from outside destroys it without passing through the loop.
pub unsafe extern "system" fn default_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_DESTROY {
        // SAFETY: a plain Win32 call on the window's own thread.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    // SAFETY: forwards what Windows passed in.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Blocks for the calling thread's next message; `None` once it quits or fails.
pub fn next_message() -> Option<MSG> {
    let mut message = MSG::default();
    // SAFETY: reads into a local message.
    let got = unsafe { GetMessageW(&mut message, None, 0, 0) };
    (got.0 > 0).then_some(message)
}

pub fn dispatch(message: &MSG) {
    // SAFETY: a message `next_message` returned.
    unsafe {
        let _ = TranslateMessage(message);
        DispatchMessageW(message);
    }
}
