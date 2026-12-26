//! Helper module to build a protocol, and swap protocols at runtime

#[cfg(not(windows))]
use std::os::fd::{AsFd, BorrowedFd};
use std::{
    env,
    io::{self},
    time::{Duration, Instant},
};

use crate::{
    FontSize, Resize, Result,
    errors::Errors,
    protocol::{
        Protocol, StatefulProtocol, StatefulProtocolType,
        halfblocks::Halfblocks,
        iterm2::Iterm2,
        kitty::{Kitty, StatefulKitty},
        sixel::Sixel,
    },
};
use cap_parser::{Parser, QueryStdioOptions, Response};
use image::{DynamicImage, Rgba};
use rand::random;
use ratatui::layout::Size;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

pub mod cap_parser;

#[derive(Debug, PartialEq, Clone)]
pub enum Capability {
    /// Reports supporting kitty graphics protocol.
    Kitty,
    /// Reports supporting sixel graphics protocol.
    Sixel,
    /// Reports supporting rectangular ops.
    RectangularOps,
    /// Reports being able to inflate a zlib-compressed kitty transmission
    /// (`o=z`).
    ///
    /// Only probed for, and so only ever present, when
    /// [`cap_parser::QueryStdioOptions::kitty_compression`] is set: it
    /// optimises for bandwidth at the cost of render latency, so it is off
    /// by default and you probably want it off. See that field's doc for
    /// when it's worth turning on.
    KittyCompression,
    /// A kitty image has been transmitted as a POSIX shared-memory-object,
    /// and the terminal has unlinked it, signaling reception.
    KittySharedMemory,
    /// Reports font size in pixels.
    CellSize(Option<(u16, u16)>),
    /// Reports supporting text sizing protocol.
    TextSizingProtocol,
    /// Reports the default text color.
    Foreground(u8, u8, u8),
    /// Reports a background color.
    Background(u8, u8, u8),
}

const STDIN_READ_TIMEOUT_MILLIS: i32 = 2000;

#[derive(Clone, Debug)]
pub struct Picker {
    font_size: FontSize,
    protocol_type: ProtocolType,
    background_color: Option<Rgba<u8>>,
    pub(crate) is_tmux: bool,
    retried: bool,
    capabilities: Vec<Capability>,
}

/// Serde-friendly protocol-type enum for [Picker].
#[derive(PartialEq, Eq, Clone, Debug, Copy)]
#[cfg_attr(
    feature = "serde",
    derive(Deserialize, Serialize),
    serde(rename_all = "lowercase")
)]
pub enum ProtocolType {
    Halfblocks,
    Sixel,
    Kitty,
    Iterm2,
}

impl ProtocolType {
    pub fn next(&self) -> ProtocolType {
        match self {
            ProtocolType::Halfblocks => ProtocolType::Sixel,
            ProtocolType::Sixel => ProtocolType::Kitty,
            ProtocolType::Kitty => ProtocolType::Iterm2,
            ProtocolType::Iterm2 => ProtocolType::Halfblocks,
        }
    }
}

/// Helper for building widgets
impl Picker {
    /// Query terminal stdio for graphics capabilities and font-size with some escape sequences.
    ///
    /// # Important
    ///
    /// Must be called before reading events from stdin.
    ///
    /// Sends several queries as escape sequences to stdout, reads back the terminal's reply from
    /// stdin. Common input reading like `ratatui::event::read()` (or e.g. crossterm's) also reads
    /// from stdin, so those get garbage input events and prevent [Picker] from parsing the reply.
    ///
    /// # Example
    /// ```rust
    /// use ratatui_image::picker::Picker;
    /// let mut picker = Picker::from_query_stdio();
    /// ```
    ///
    pub fn from_query_stdio() -> Result<Self> {
        Picker::from_query_stdio_with_options(QueryStdioOptions::default())
    }

    /// Like [Picker::from_query_stdio], but with extra options.
    ///
    /// See [QueryStdioOptions] for documentation the exact options. Generally,
    ///
    /// The specific results of some of the options can be inspected on [Picker::capabilities].
    pub fn from_query_stdio_with_options(mut options: QueryStdioOptions) -> Result<Self> {
        // Detect tmux, and only if positive then take some risky guess for iTerm2 support.
        let (is_tmux, tmux_proto) = detect_tmux_and_outer_protocol_from_env();

        // Kitty SMO drop guard, unlinks the SMO file if not cleared by terminal.
        #[cfg(not(windows))]
        let _kitty_smo_drop_guard = options
            .kitty_shared_memory_object
            .as_ref()
            .map(|smo_filename| KittySmoProbeGuard(smo_filename.clone()));

        let is_wezterm = env::var("WEZTERM_EXECUTABLE").is_ok_and(|s| !s.is_empty());
        let is_konsole = env::var("KONSOLE_VERSION").is_ok_and(|s| !s.is_empty());
        if is_wezterm || is_konsole {
            // WezTerm could use Sixel, but iTerm2 (detected later is better).
            // Konsole's Sixel implementation is buggy: https://github.com/ratatui/ratatui-image?tab=readme-ov-file#compatibility-matrix
            // Neither implement the placeholder part of kitty correctly.
            options.blacklist_protocols = vec![ProtocolType::Kitty, ProtocolType::Sixel];
        }

        // Write and read to stdin to query protocol capabilities and font-size.
        let replies = query_with_timeout(is_tmux, options)?;
        match interpret_parser_responses(replies.responses) {
            Ok((capability_proto, Some(font_size), caps)) => {
                let iterm2_proto = iterm2_from_env();

                // IO-based detection is authoritative; env-based hints are fallbacks
                // (env vars like KITTY_WINDOW_ID can be stale in tmux sessions).
                let protocol_type = capability_proto
                    .or(tmux_proto)
                    .or(iterm2_proto)
                    .unwrap_or(ProtocolType::Halfblocks);

                Ok(Self {
                    font_size,
                    background_color: None,
                    protocol_type,
                    is_tmux,
                    retried: replies.retried,
                    capabilities: caps,
                })
            }
            // Without a cell size (e.g. on Alacritty) only halfblocks are safe.
            reply @ (Ok((_, None, _)) | Err(Errors::NoCap)) => {
                let mut picker = DEFAULT_PICKER.clone();
                picker.is_tmux = is_tmux;
                picker.retried = replies.retried;
                // A missing cell size still leaves independent replies such as OSC 11 usable.
                if let Ok((_, _, caps)) = reply {
                    picker.capabilities = caps;
                }
                // We can only allow ioctl tcgetwinsize for font-size for halfblocks, where it
                // doesn't matter if it's not precise.
                #[cfg(not(windows))]
                if let Some(ioctl_fontsize) = font_size_fallback() {
                    picker.font_size = ioctl_fontsize;
                }
                Ok(picker)
            }
            Err(err) => Err(err),
        }
    }

    /// Create a picker that is guaranteed to only work with Halfblocks.
    ///
    /// # Example
    /// ```rust
    /// use ratatui_image::picker::Picker;
    ///
    /// let mut picker = Picker::halfblocks();
    /// ```
    pub fn halfblocks() -> Self {
        // Detect tmux, ignore iTerm2 as we don't have font-size.
        let (is_tmux, _tmux_proto) = detect_tmux_and_outer_protocol_from_env();

        Self {
            font_size: FontSize::new(10, 20),
            background_color: None,
            protocol_type: ProtocolType::Halfblocks,
            is_tmux,
            retried: false,
            capabilities: Vec::new(),
        }
    }

    /// Create a picker from a given terminal [FontSize].
    #[deprecated(
        since = "9.0.0",
        note = "use `from_query_stdio` or `halfblocks` instead"
    )]
    pub fn from_fontsize(font_size: FontSize) -> Self {
        // Detect tmux, and if positive then take some risky guess for iTerm2 support.
        let (is_tmux, tmux_proto) = detect_tmux_and_outer_protocol_from_env();

        // Disregard protocol-from-capabilities if some env var says that we could try iTerm2.
        let iterm2_proto = iterm2_from_env();

        let protocol_type = tmux_proto
            .or(iterm2_proto)
            .unwrap_or(ProtocolType::Halfblocks);

        Self {
            font_size,
            background_color: None,
            protocol_type,
            is_tmux,
            retried: false,
            capabilities: Vec::new(),
        }
    }

    /// Create a picker for a terminal another process queried.
    pub fn from_known(protocol_type: ProtocolType, font_size: FontSize, is_tmux: bool) -> Self {
        Self {
            font_size,
            background_color: None,
            protocol_type,
            is_tmux,
            retried: false,
            capabilities: Vec::new(),
        }
    }

    /// Returns the current protocol type.
    pub fn protocol_type(&self) -> ProtocolType {
        self.protocol_type
    }

    /// Force a protocol type.
    pub fn set_protocol_type(&mut self, protocol_type: ProtocolType) {
        self.protocol_type = protocol_type;
    }

    /// Returns the [FontSize] detected by [Picker::from_query_stdio].
    pub fn font_size(&self) -> FontSize {
        self.font_size
    }

    /// Follow a font change without another query.
    pub fn set_font_size(&mut self, font_size: FontSize) {
        self.font_size = font_size;
    }

    /// Whether launch-time detection (from `TERM`/`TERM_PROGRAM`) concluded this
    /// app is running inside tmux.
    ///
    /// This is a best-effort guess, not a guarantee — tmux does not announce
    /// itself unambiguously in every configuration.
    pub fn tmux_detected(&self) -> bool {
        self.is_tmux
    }

    /// A second passthrough query can leave a duplicate reply on stdin.
    pub fn tmux_retried(&self) -> bool {
        self.retried
    }

    /// Change the default background color (transparent black).
    pub fn set_background_color<T: Into<Rgba<u8>>>(&mut self, background_color: Option<T>) {
        self.background_color = background_color.map(Into::into);
    }

    /// Returns the capabilities detected by [Picker::from_query_stdio].
    pub fn capabilities(&self) -> &Vec<Capability> {
        &self.capabilities
    }

    /// Returns a new protocol.
    ///
    /// The image must match the given area at the terminal's current font size.
    pub(crate) fn new_protocol_raw(&self, image: DynamicImage, size: Size) -> Result<Protocol> {
        match self.protocol_type {
            ProtocolType::Halfblocks => Ok(Protocol::Halfblocks(Halfblocks::new(image, size)?)),
            ProtocolType::Sixel => Ok(Protocol::Sixel(Sixel::new(image, size, self.is_tmux)?)),
            ProtocolType::Kitty => Ok(Protocol::Kitty(Kitty::new(
                image,
                size,
                rand::random(),
                self.is_tmux,
                self.capabilities.contains(&Capability::KittyCompression),
                self.capabilities.contains(&Capability::KittySharedMemory),
            )?)),
            ProtocolType::Iterm2 => Ok(Protocol::ITerm2(Iterm2::new(image, size, self.is_tmux)?)),
        }
    }

    /// Returns a new protocol for [`crate::Image`] widgets that fits into the given size.
    pub fn new_protocol(
        &self,
        image: DynamicImage,
        size: Size,
        resize: Resize,
    ) -> Result<Protocol> {
        let desired =
            Resize::round_pixel_size_to_cells(image.width(), image.height(), self.font_size);
        let (image, area) =
            match resize.needs_resize(&image, Some(desired), self.font_size, None, size, false) {
                Some(area) => {
                    let image = resize.resize(&image, self.font_size, area, self.background_color);
                    (image, area)
                }
                None => (image, desired),
            };

        self.new_protocol_raw(image, area)
    }

    /// Returns a new *stateful* protocol for [`crate::StatefulImage`] widgets.
    pub fn new_resize_protocol(&self, image: DynamicImage) -> StatefulProtocol {
        let protocol_type = match self.protocol_type {
            ProtocolType::Halfblocks => StatefulProtocolType::Halfblocks(Halfblocks::default()),
            ProtocolType::Sixel => StatefulProtocolType::Sixel(Sixel {
                is_tmux: self.is_tmux,
                ..Sixel::default()
            }),
            ProtocolType::Kitty => StatefulProtocolType::Kitty(StatefulKitty::new(
                random(),
                self.is_tmux,
                self.capabilities.contains(&Capability::KittyCompression),
                self.capabilities.contains(&Capability::KittySharedMemory),
            )),
            ProtocolType::Iterm2 => StatefulProtocolType::ITerm2(Iterm2 {
                is_tmux: self.is_tmux,
                ..Iterm2::default()
            }),
        };
        StatefulProtocol::new(image, self.font_size, self.background_color, protocol_type)
    }
}

static DEFAULT_PICKER: Picker = Picker {
    // This is completely arbitrary. For halfblocks, it doesn't have to be precise
    // since we're not rendering pixels. It should be roughly 1:2 ratio, and some
    // reasonable size.
    font_size: FontSize::new(10, 20),
    background_color: None,
    protocol_type: ProtocolType::Halfblocks,
    is_tmux: false,
    retried: false,
    capabilities: Vec::new(),
};

fn detect_tmux_and_outer_protocol_from_env() -> (bool, Option<ProtocolType>) {
    // Check if we're inside tmux.
    if !env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
        && !env::var("TERM_PROGRAM").is_ok_and(|term_program| term_program == "tmux")
    {
        return (false, None);
    }

    let _ = std::process::Command::new("tmux")
        .args(["set", "-p", "allow-passthrough", "on"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut child| child.wait()); // wait(), for check_device_attrs.

    // Crude guess based on the *existence* of some magic program specific env vars.
    // Note: kitty is detected via io query (which works through tmux passthrough),
    // not env vars, since KITTY_WINDOW_ID is often stale in tmux sessions.
    const OUTER_TERM_HINTS: [(&str, ProtocolType); 2] = [
        ("ITERM_SESSION_ID", ProtocolType::Iterm2),
        ("WEZTERM_EXECUTABLE", ProtocolType::Iterm2),
    ];
    for (hint, proto) in OUTER_TERM_HINTS {
        if env::var(hint).is_ok_and(|s| !s.is_empty()) {
            return (true, Some(proto));
        }
    }
    (true, None)
}

fn iterm2_from_env() -> Option<ProtocolType> {
    if env::var("TERM_PROGRAM").is_ok_and(|term_program| {
        term_program.contains("iTerm")
            || term_program.contains("WezTerm")
            || term_program.contains("mintty")
            || term_program.contains("vscode")
            || term_program.contains("Tabby")
            || term_program.contains("Hyper")
            || term_program.contains("rio")
            || term_program.contains("Bobcat")
            || term_program.contains("WarpTerminal")
    }) {
        return Some(ProtocolType::Iterm2);
    }
    if env::var("LC_TERMINAL").is_ok_and(|lc_term| lc_term.contains("iTerm")) {
        return Some(ProtocolType::Iterm2);
    }
    None
}

#[cfg(not(windows))]
fn enable_raw_mode(stdin: BorrowedFd) -> Result<impl FnOnce() -> Result<()>> {
    use rustix::termios::{self, LocalModes, OptionalActions};

    let mut termios = termios::tcgetattr(stdin)?;
    let termios_original = termios.clone();

    // Disable canonical mode to read without waiting for Enter, disable echoing.
    termios.local_modes &= !LocalModes::ICANON;
    termios.local_modes &= !LocalModes::ECHO;
    termios::tcsetattr(stdin, OptionalActions::Drain, &termios)?;

    Ok(move || {
        Ok(termios::tcsetattr(
            stdin,
            OptionalActions::Now,
            &termios_original,
        )?)
    })
}

#[cfg(windows)]
fn enable_raw_mode() -> Result<impl FnOnce() -> Result<()>> {
    use windows::{
        Win32::{
            Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE},
            Storage::FileSystem::{
                self, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            },
            System::Console::{
                self, CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
            },
        },
        core::PCWSTR,
    };

    let utf16: Vec<u16> = "CONIN$\0".encode_utf16().collect();
    let utf16_ptr: *const u16 = utf16.as_ptr();

    let in_handle = unsafe {
        FileSystem::CreateFileW(
            PCWSTR(utf16_ptr),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE::default(),
        )
    }?;

    let mut original_in_mode = CONSOLE_MODE::default();
    unsafe { Console::GetConsoleMode(in_handle, &mut original_in_mode) }?;

    let requested_in_modes = !ENABLE_ECHO_INPUT & !ENABLE_LINE_INPUT & !ENABLE_PROCESSED_INPUT;
    let in_mode = original_in_mode & requested_in_modes;
    unsafe { Console::SetConsoleMode(in_handle, in_mode) }?;

    Ok(move || {
        unsafe { Console::SetConsoleMode(in_handle, original_in_mode) }?;
        Ok(())
    })
}

#[cfg(not(windows))]
fn font_size_fallback() -> Option<FontSize> {
    use rustix::termios::{self, Winsize};

    let winsize = termios::tcgetwinsize(io::stdout()).ok()?;
    let Winsize {
        ws_xpixel: x,
        ws_ypixel: y,
        ws_col: cols,
        ws_row: rows,
    } = winsize;
    if x == 0 || y == 0 || cols == 0 || rows == 0 {
        return None;
    }

    Some(FontSize::new(x / cols, y / rows))
}

fn interpret_parser_responses(
    responses: Vec<Response>,
) -> Result<(Option<ProtocolType>, Option<FontSize>, Vec<Capability>)> {
    if responses.is_empty() {
        return Err(Errors::NoCap);
    }

    let mut capabilities = Vec::new();

    let mut proto = None;
    let mut font_size: Option<FontSize> = None;

    let mut scale = None;
    let mut cursor_position_reports = vec![];
    for response in &responses {
        if let Some(capability) = match response {
            Response::Kitty => {
                proto = Some(ProtocolType::Kitty);
                Some(Capability::Kitty)
            }
            Response::Sixel => {
                if proto.is_none() {
                    // Only if kitty is not supported.
                    proto = Some(ProtocolType::Sixel);
                }
                Some(Capability::Sixel)
            }
            Response::RectangularOps => Some(Capability::RectangularOps),
            Response::KittyCompression => Some(Capability::KittyCompression),
            Response::KittySharedMemory => Some(Capability::KittySharedMemory),
            Response::CellSize(cell_size) => {
                if let Some((w, h)) = cell_size {
                    font_size = Some((*w, *h).into());
                }
                Some(Capability::CellSize(*cell_size))
            }
            Response::CursorPositionReport(x, y) => {
                cursor_position_reports.push((x, y));
                None
            }
            Response::Foreground(r, g, b) => Some(Capability::Foreground(*r, *g, *b)),
            Response::Background(r, g, b) => Some(Capability::Background(*r, *g, *b)),
            Response::CellScale(s) => {
                scale = Some(*s);
                None
            }
            Response::Status => None,
        } {
            capabilities.push(capability);
        }
    }

    if let (Some(size), Some(scale)) = (font_size.as_mut(), scale) {
        let scaled = |n: u16| ((f64::from(n) * scale).round() as u16).max(1);
        *size = FontSize::new(scaled(size.width), scaled(size.height));
    }

    if let [(x1, _y1), (x2, _y2), (x3, _y3)] = cursor_position_reports[..] {
        // Test if the cursor advanced exactly two columns (instead of one) on both the width and
        // scaling queries of the protocol.
        // The documentation is a bit ambiguous, as it only says the cursor positions "need to be
        // different from each other".
        // However from my testing on Kitty and other terminals that do not support the feature,
        // the cursor always advances at least one column since it is printing a space, so the CPRs
        // will always be different from each other (unless we would move the cursor to a known
        // position or something like that - and this also begs the question of needing to do this
        // anyway, for the edge case of the cursor being at the very end of a line).
        // My interpretation is that the cursor should advance 2 columns, instead of one, with both
        // queries, and only then can we interpret it as supported.
        // The Foot terminal notably reports a 2 column movement but fortunately only for the `w=2`
        // query.
        //
        // The row part can be ignored.
        if *x2 == x1 + 2 && *x3 == x2 + 2 {
            capabilities.push(Capability::TextSizingProtocol);
        }
    }

    Ok((proto, font_size, capabilities))
}

#[derive(Default)]
struct Replies {
    parser: Parser,
    responses: Vec<Response>,
    retried: bool,
}

fn query_with_timeout(is_tmux: bool, options: QueryStdioOptions) -> Result<Replies> {
    #[cfg(not(windows))]
    {
        let mut options = options;
        let stdio = options.stdio.take();
        let (stdin, stdout) = stdio
            .as_ref()
            .map(|(stdin, stdout)| (stdin.as_fd(), stdout.as_fd()))
            .unwrap_or_else(|| (rustix::stdio::stdin(), rustix::stdio::stdout()));

        let disable_raw_mode = enable_raw_mode(stdin)?;

        let responses = query_replies(is_tmux, options, |query, deadline, replies| {
            rustix::io::write(stdout, query.as_bytes())?;
            poll_and_parse(stdin, deadline, replies)
        });
        disable_raw_mode()?;
        responses
    }
    #[cfg(windows)]
    {
        use std::io::Write as _;
        let disable_raw_mode = enable_raw_mode()?;

        let responses = query_replies(is_tmux, options, |query, deadline, replies| {
            io::stdout().write_all(query.as_bytes())?;
            io::stdout().flush()?;
            poll_and_parse(deadline, replies)
        });
        disable_raw_mode()?;
        responses
    }
}

fn query_replies(
    is_tmux: bool,
    options: QueryStdioOptions,
    mut exchange: impl FnMut(&str, Instant, &mut Replies) -> Result<()>,
) -> Result<Replies> {
    let timeout = Duration::from_millis(options.timeout_ms as u64);
    let mut foreground = options.terminal_foreground_color_osc;
    let mut background = options.terminal_background_color_osc;
    let query = Parser::query(is_tmux, options);
    let mut replies = Replies::default();
    let start = Instant::now();
    let deadline = start + timeout;
    // tmux can drop passthrough during the client's first redraw. Keep the
    // parser across the retry in case a slow reply straddles the halfway mark.
    let first = if is_tmux {
        start + timeout / 2
    } else {
        deadline
    };
    match exchange(&query, first, &mut replies) {
        Err(Errors::NoStdinResponse) if is_tmux => {
            replies.retried = true;
            match exchange(&query, deadline, &mut replies) {
                // The pane can supply colors even without an outer terminal.
                Err(Errors::NoStdinResponse) => return Ok(replies),
                result => result?,
            }
        }
        Err(Errors::NoStdinResponse) => return Ok(Replies::default()),
        Ok(()) if !is_tmux => return Ok(replies),
        result => result?,
    }

    // The pane can receive our OSC queries before tmux learns the client's
    // colors. After the outer round trip, ask the pane alone for missing colors.
    for response in &replies.responses {
        match response {
            Response::Foreground(..) => foreground = false,
            Response::Background(..) => background = false,
            _ => {}
        }
    }
    if (foreground || background) && Instant::now() < deadline {
        let mut colors = Parser::query_colors(foreground, background);
        colors.push_str("\x1b[5n");
        let _ = exchange(&colors, deadline, &mut replies);
    }
    Ok(replies)
}

// The important thing is that stdin reading must work with any size.
const STDIN_READ_SIZE: usize = 64;

fn poll_and_parse(
    #[cfg(not(windows))] stdin: BorrowedFd,
    deadline: Instant,
    replies: &mut Replies,
) -> Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Errors::NoStdinResponse);
        }
        // Don't let poll() overshoot the deadline, however unlikely.
        let timeout_ms = remaining.as_millis() as i32;

        let mut charbuf: [u8; STDIN_READ_SIZE] = [0; STDIN_READ_SIZE];
        #[cfg(not(windows))]
        let read_count = poll_stdin(stdin, timeout_ms, &mut charbuf)?;
        #[cfg(windows)]
        let read_count = poll_stdin(timeout_ms, &mut charbuf)?;
        for ch in charbuf.iter().take(read_count) {
            let mut more_caps = replies.parser.push(char::from(*ch));
            match more_caps[..] {
                [Response::Status] => return Ok(()),
                _ => replies.responses.append(&mut more_caps),
            }
        }
    }
}

#[cfg(not(windows))]
struct KittySmoProbeGuard(String);
#[cfg(not(windows))]
impl Drop for KittySmoProbeGuard {
    fn drop(&mut self) {
        let _ = rustix::shm::unlink(self.0.as_str());
    }
}

#[cfg(not(windows))]
fn poll_stdin(
    stdin_fd: BorrowedFd,
    timeout_ms: i32,
    charbuf: &mut [u8; STDIN_READ_SIZE],
) -> Result<usize> {
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::io::read;
    let mut pollfds = [PollFd::new(&stdin_fd, PollFlags::IN)];
    let ready = poll(&mut pollfds, timeout_ms).map_err(|_| Errors::NoStdinResponse)?;
    if ready == 0 {
        return Err(Errors::NoStdinResponse);
    }

    let revents = pollfds[0].revents();

    // https://man7.org/linux/man-pages/man2/poll.2.html
    // POLLIN - There is data to read.
    // POLLHUP - Hung up but there may still be data to read.
    // The remaining events mean that something's wrong.
    let readable = revents == PollFlags::IN || revents == (PollFlags::IN | PollFlags::HUP);

    if !readable {
        return Err(Errors::NoStdinResponse);
    }

    // Important to use rustix::io::read and not std::io::read, which can do its userspace
    // buffering, where poll() would return 0 on next read.
    Ok(read(stdin_fd, charbuf)?)
}

#[cfg(windows)]
fn poll_stdin(timeout_ms: i32, charbuf: &mut [u8; STDIN_READ_SIZE]) -> Result<usize> {
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, WAIT_TIMEOUT};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{INPUT_RECORD, KEY_EVENT, ReadConsoleInputA};
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::core::PCWSTR;

    let utf16: Vec<u16> = "CONIN$\0".encode_utf16().collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(utf16.as_ptr()),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )?
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);

    loop {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32;
        if remaining == 0 {
            return Err(Errors::NoStdinResponse);
        }
        if unsafe { WaitForSingleObject(handle, remaining) } == WAIT_TIMEOUT {
            return Err(Errors::NoStdinResponse);
        }
        let mut record = INPUT_RECORD::default();
        let mut count = 0u32;
        unsafe { ReadConsoleInputA(handle, std::slice::from_mut(&mut record), &mut count)? };
        if count == 0 {
            continue;
        }
        if record.EventType as u32 == KEY_EVENT
            && unsafe { record.Event.KeyEvent.bKeyDown.as_bool() }
        {
            charbuf[0] = unsafe { record.Event.KeyEvent.uChar.AsciiChar as u8 };
            return Ok(1);
        }
        // Non-key event or key-up: discard and loop with remaining timeout.
    }
}

#[cfg(test)]
mod tests {
    use std::assert_eq;

    use crate::{
        FontSize,
        picker::{Capability, Picker, ProtocolType, cap_parser::QueryStdioOptions},
    };

    use super::{cap_parser::Response, interpret_parser_responses};

    #[test]
    fn tmux_retries_lost_passthrough_then_asks_the_pane_for_missing_colors() {
        let options = QueryStdioOptions {
            terminal_foreground_color_osc: true,
            terminal_background_color_osc: true,
            ..Default::default()
        };
        let mut queries = Vec::new();
        let replies = super::query_replies(true, options, |query, deadline, replies| {
            queries.push((query.to_owned(), deadline));
            match queries.len() {
                1 => {
                    replies.responses.push(Response::Foreground(1, 2, 3));
                    return Err(crate::errors::Errors::NoStdinResponse);
                }
                2 => replies.responses.push(Response::Kitty),
                3 => replies.responses.push(Response::Background(4, 5, 6)),
                _ => panic!("unexpected query"),
            }
            Ok(())
        })
        .unwrap();
        assert!(replies.retried);
        assert_eq!(queries[0].0, queries[1].0);
        assert!(queries[0].1 < queries[1].1);
        assert_eq!(queries[2].0, "\x1b]11;?\x07\x1b[5n");
        assert_eq!(queries[2].1, queries[1].1);
        assert_eq!(replies.responses.len(), 3);
    }

    /// Exercises the probe end to end: `Parser::query` writes a real object and
    /// names it in the escape, and `KittySmoProbeGuard` — which `Picker` uses to
    /// wrap the probe while waiting for replies — must clean it up on drop. The
    /// object has to actually exist while the guard is alive and actually be gone
    /// once it drops, not just the string plumbing between the two.
    #[test]
    #[cfg(not(windows))]
    fn test_shm_probe_round_trips() {
        use crate::picker::KittySmoProbeGuard;

        let name =
            QueryStdioOptions::probe_kitty_smo().expect("this platform writes shared memory");

        // Parser::query is what actually writes the SHM object with that name.
        let _ = super::cap_parser::Parser::query(
            false,
            QueryStdioOptions {
                kitty_shared_memory_object: Some(name.clone()),
                ..Default::default()
            },
        );
        let _guard = KittySmoProbeGuard(name.clone());

        let fd = rustix::shm::open(
            name.as_str(),
            rustix::shm::OFlags::RDONLY,
            rustix::fs::Mode::empty(),
        )
        .expect("the object exists before the guard has dropped");
        // At least the one RGBA pixel `f=32,s=1,v=1` promises, since a terminal
        // rejects an object smaller than `s * v * bpp`. Not exactly: macOS rounds
        // a shared memory object up to a page, so this reads 16384 there and 4 on
        // Linux, and only the floor is a portable claim.
        let size = rustix::fs::fstat(&fd).expect("stat the object").st_size;
        assert!(
            size >= 4,
            "the probe object holds one RGBA pixel, got {size}"
        );
        drop(fd);

        drop(_guard);
        assert!(
            rustix::shm::open(
                name.as_str(),
                rustix::shm::OFlags::RDONLY,
                rustix::fs::Mode::empty(),
            )
            .is_err(),
            "the guard leaves nothing behind for a terminal that never read it"
        );
    }

    #[test]
    fn test_cycle_protocol() {
        let mut proto = ProtocolType::Halfblocks;
        proto = proto.next();
        assert_eq!(proto, ProtocolType::Sixel);
        proto = proto.next();
        assert_eq!(proto, ProtocolType::Kitty);
        proto = proto.next();
        assert_eq!(proto, ProtocolType::Iterm2);
        proto = proto.next();
        assert_eq!(proto, ProtocolType::Halfblocks);
    }

    #[test]
    fn test_tmux_detected_reflects_is_tmux() {
        let mut picker = Picker {
            font_size: FontSize::new(10, 20),
            protocol_type: ProtocolType::Kitty,
            background_color: None,
            is_tmux: true,
            retried: false,
            capabilities: Vec::new(),
        };
        assert!(picker.tmux_detected());

        picker.is_tmux = false;
        assert!(!picker.tmux_detected());
    }

    #[test]
    fn test_from_query_stdio_no_hang() {
        let _ = Picker::from_query_stdio();
    }

    #[test]
    fn test_iterm2_cell_size_scales_to_device_pixels() {
        // iTerm2 3.7.10 on a Retina display.
        let mut parser = crate::picker::cap_parser::Parser::new();
        let responses = "\x1b[6;17;7t\x1b]1337;ReportCellSize=17.0;7.0;2.0\x1b\\\x1b[0n"
            .chars()
            .flat_map(|c| parser.push(c))
            .collect();
        let (_, font_size, _) = interpret_parser_responses(responses).unwrap();
        let font_size = font_size.unwrap();
        assert_eq!((font_size.width, font_size.height), (14, 34));
    }

    #[test]
    fn test_interpret_parser_responses_text_sizing_protocol() {
        let (_, _, caps) = interpret_parser_responses(vec![
            // Example response from Kitty.
            Response::CursorPositionReport(1, 1),
            Response::CursorPositionReport(3, 1),
            Response::CursorPositionReport(5, 1),
        ])
        .unwrap();
        assert!(caps.contains(&Capability::TextSizingProtocol));
    }

    #[test]
    fn test_interpret_parser_responses_text_sizing_protocol_incomplete() {
        let (_, _, caps) = interpret_parser_responses(vec![
            // Example response from Foot, notably moves 2 columns only on `w=2` query, but not
            // `s=2`.
            Response::CursorPositionReport(1, 22),
            Response::CursorPositionReport(3, 22),
            Response::CursorPositionReport(4, 22),
        ])
        .unwrap();
        assert!(!caps.contains(&Capability::TextSizingProtocol));
    }
}
