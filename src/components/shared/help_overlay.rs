use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Clear, Paragraph, Row, Table},
};

use crate::action::Action;
use crate::components::{Component, shared::theme};

const BINDINGS: &[(&str, &str)] = &[
    ("q / Ctrl-c / Ctrl-d", "Quit"),
    ("Ctrl-z", "Suspend"),
    ("Tab / BackTab / 1-4", "Next / prev tab / jump by number"),
    ("↑ / ↓ / j / k", "Select next / prev row"),
    ("← / → / h / l", "Focus prev / next pane"),
    ("r", "Refresh account (Account tab)"),
    ("b", "Refresh book (Market tab)"),
    (
        "o",
        "Refresh ledger objects (Assets: objects/channels/escrows)",
    ),
    (
        "t (wallet)",
        "Tx composer (1-0, d/w AMM, x Delete, a Smart, m any tx)",
    ),
    (
        "Enter / e / s / Esc",
        "Wallet modal: Enter/e edit, s/Ctrl-S send, Esc back",
    ),
    ("g", "Generate new key pair (Account tab; seed shown once)"),
    ("x", "Burn the selected NFT (Assets tab)"),
    ("Ctrl-n", "Cycle network (mainnet → testnet → devnet → …)"),
    ("Enter", "Transaction detail (all table panels)"),
    ("f", "Filter by tx type / hash (Tx History + Wallet Recent)"),
    ("m", "Load more transactions (Tx History pagination)"),
    ("?", "Toggle this help"),
];

pub struct HelpOverlay;

impl Component for HelpOverlay {
    fn update(&mut self, _action: &Action) -> color_eyre::Result<Option<Action>> {
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        let popup_w = 86u16.min(area.width.saturating_sub(4));
        let popup_h = (BINDINGS.len() as u16 + 4).min(area.height.saturating_sub(2));
        let popup_x = area.x + (area.width.saturating_sub(popup_w)) / 2;
        let popup_y = area.y + (area.height.saturating_sub(popup_h)) / 2;
        let popup_area = Rect::new(popup_x, popup_y, popup_w, popup_h);

        frame.render_widget(Clear, popup_area);

        let block = theme::panel_block("Keybindings", true);
        let inner = block.inner(popup_area);
        frame.render_widget(block, popup_area);

        let [header_area, table_area, footer_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(inner);

        let header = Paragraph::new(Line::from(vec![
            Span::styled("Key", theme::header_row_style()),
            Span::raw("                      "),
            Span::styled("Action", theme::header_row_style()),
        ]));
        frame.render_widget(header, header_area);

        let rows = BINDINGS.iter().map(|(k, v)| {
            Row::new(vec![
                Span::styled(*k, theme::accent_style().bold()),
                Span::raw(*v),
            ])
        });
        let table = Table::new(rows, [Constraint::Length(24), Constraint::Min(0)]);
        frame.render_widget(table, table_area);

        let footer = Paragraph::new("press ? or Esc to close")
            .alignment(Alignment::Center)
            .style(theme::dim_style().dim());
        frame.render_widget(footer, footer_area);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_overlay_renders_all_bindings_without_truncation_on_90_cols() {
        let mut overlay = HelpOverlay;
        let out =
            crate::test_support::render_to_string(90, 24, |f| overlay.draw(f, f.area()).unwrap());
        for (key, desc) in BINDINGS {
            assert!(out.contains(key), "missing key `{key}` in:\n{out}");
            assert!(out.contains(desc), "missing action `{desc}` in:\n{out}");
        }
    }
}
