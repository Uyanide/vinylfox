use super::*;
use provider::Prompt;

impl Settings {
    pub(super) fn account(&self) -> Option<Account> {
        if self.row.selected() != 0 {
            return None;
        }
        Some(self.current().provider?.auth()?.account())
    }

    pub(in crate::views) fn account_changed(&mut self) -> bool {
        let account = self.account();
        if account == self.last {
            return false;
        }
        self.last = account;
        true
    }

    pub(super) fn auth(&mut self, action: AuthAction) {
        let provider = self.current().provider.expect("account row");
        self.request = Some((provider.id(), action));
    }
}

pub(super) fn draw_prompt(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    prompt: Prompt,
    theme: Theme,
    pointer: &mut Targets,
) {
    let (mut message, fallback, code) = match prompt {
        Prompt::Paste => (s::PASTE, s::PASTE, None),
        Prompt::Waiting => (s::SIGNING_IN, s::SIGNING_IN, None),
        Prompt::Qr { modules, scanned, paste } => {
            let (prompt, fallback) = match (scanned, paste) {
                (true, _) => (s::SCANNED, s::SCANNED),
                (false, true) => (s::SCAN_OR_PASTE, s::PASTE),
                (false, false) => (s::SCAN, s::QR_SMALL),
            };
            (prompt, fallback, Some(modules))
        }
    };
    let side = code.as_ref().map_or(0, Vec::len);
    let rows = side.div_ceil(2);
    let rect = overlay::content_window(
        area,
        side.max(text::width(fallback)).max(text::width(message)).max(text::width(title)),
        rows + 1,
        &[],
        s::CANCEL,
    );
    let body =
        overlay::hinted_window(frame, rect, title, std::iter::empty(), s::CANCEL, theme, pointer);
    if body.is_empty() {
        return;
    }
    if let Some(code) = code {
        if side > usize::from(body.width)
            || rows >= usize::from(body.height)
            || code.iter().any(|r| r.len() != side)
        {
            message = fallback;
        } else {
            for (y, pair) in (body.y..).zip(code.chunks(2)) {
                let line: String = (0..side)
                    .map(|x| match (pair[0][x], pair.get(1).is_some_and(|r| r[x])) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        _ => ' ',
                    })
                    .collect();
                frame.render_widget(
                    Line::styled(line, theme.qr()).centered(),
                    Rect { y, height: 1, ..body },
                );
            }
        }
    }
    frame.render_widget(
        Line::styled(message, theme.text()).centered(),
        Rect { y: body.bottom() - 1, height: 1, ..body },
    );
}
