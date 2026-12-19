use super::*;
use provider::Prompt;

impl Settings {
    pub(super) fn categories(&self) -> usize {
        GROUPS.len() + usize::from(!self.accounts.is_empty())
    }

    pub(super) fn account(&self) -> Option<Account> {
        if self.category.selected() != GROUPS.len() {
            return None;
        }
        Some(self.accounts.get(self.row.selected())?.auth()?.account())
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
        let provider = &self.accounts[self.row.selected()];
        self.request = Some((provider.id(), action));
    }

    pub(super) fn draw_accounts(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: Theme,
        pointer: &mut Targets,
    ) {
        pointer.add(area, Target::Pane(Pane::SettingRows));
        let label = self
            .accounts
            .iter()
            .map(|p| text::width(p.name()))
            .max()
            .unwrap_or_default()
            .min(usize::from(area.width.saturating_sub(GAP) / 2)) as u16;
        let window = self.row.window(self.accounts.len(), area.height.into());
        for (y, i) in (area.y..).zip(window) {
            let provider = &self.accounts[i];
            let state = match provider.auth().unwrap().account() {
                Account::SignedOut => s::SIGNED_OUT.to_owned(),
                Account::SigningIn(_) => s::SIGNING_IN.to_owned(),
                Account::SignedIn(name) => name,
            };
            let selected = matches!(self.focus, Focus::Rows) && i == self.row.selected();
            let style = if selected { theme.selected() } else { theme.text() };
            let line = Rect { y, height: 1, ..area };
            pointer.add(line, Target::Row(Pane::SettingRows, i));
            frame.buffer_mut().set_style(line, style);
            let name = text::fit(provider.name(), label);
            let padding = usize::from(label + GAP) - text::width(&name);
            let width = line.width.saturating_sub(label + GAP);
            frame.render_widget(
                Line::from(vec![
                    Span::raw(name),
                    Span::raw(" ".repeat(padding)),
                    Span::styled(
                        text::fit(&state, width),
                        if selected { style } else { theme.detail() },
                    ),
                ]),
                line,
            );
        }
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
