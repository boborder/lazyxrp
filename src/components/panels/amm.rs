use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    action::Action,
    components::{
        Component,
        shared::{
            fmt, theme,
            widgets::{render_empty, render_error, render_loading},
        },
    },
    xrpl::AmmSummary,
};

#[derive(Default)]
pub struct AmmPanel {
    amm: Option<AmmSummary>,
    tick: usize,
    has_received_amm_info: bool,
    error: Option<String>,
    pub is_focused: bool,
}

impl Component for AmmPanel {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::XrplAmmInfo(amm) => {
                self.amm = amm.as_deref().cloned();
                self.has_received_amm_info = true;
                self.error = None;
            }
            Action::NetworkChange(_) => {
                self.amm = None;
                self.has_received_amm_info = false;
                self.error = None;
            }
            Action::XrplError(e) if e.contains("amm_info") => {
                self.has_received_amm_info = true;
                self.error = Some(e.to_string());
            }
            _ => {}
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        if !self.has_received_amm_info {
            render_loading(
                frame,
                area,
                "AMM Pool",
                self.tick,
                "loading AMM info...",
                self.is_focused,
            );
            return Ok(());
        }
        if let Some(err) = &self.error {
            render_error(frame, area, "AMM Pool", err, self.is_focused);
            return Ok(());
        }
        let Some(amm) = &self.amm else {
            render_empty(
                frame,
                area,
                "AMM Pool",
                "no AMM pool for this pair",
                self.is_focused,
            );
            return Ok(());
        };
        let block = theme::panel_block("AMM Pool", self.is_focused);
        let label_style = theme::dim_style();
        let value_style = theme::accent_style();
        let lines = vec![
            Line::from(vec![
                Span::styled("Asset1:      ", label_style),
                Span::styled(crate::xrpl::asset_display_name(&amm.asset1), value_style),
            ]),
            Line::from(vec![
                Span::styled("Asset2:      ", label_style),
                Span::styled(crate::xrpl::asset_display_name(&amm.asset2), value_style),
            ]),
            Line::from(vec![
                Span::styled("Pool1:       ", label_style),
                Span::raw(fmt::amount_label(&amm.pool1)),
            ]),
            Line::from(vec![
                Span::styled("Pool2:       ", label_style),
                Span::raw(fmt::amount_label(&amm.pool2)),
            ]),
            Line::from(vec![
                Span::styled("LP Token:    ", label_style),
                Span::raw(fmt::amount_label(&amm.lp_token)),
            ]),
            Line::from(vec![
                Span::styled("Trading Fee: ", label_style),
                Span::raw(format!("{} (× 0.001%)", amm.trading_fee)),
            ]),
        ];
        frame.render_widget(Paragraph::new(lines).block(block), area);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TC-161: AMM panel loading / pool summary
    #[test]
    fn amm_panel_renders_loading_and_pool_summary() {
        let mut panel = AmmPanel::default();
        let loading = crate::test_support::render_to_string(80, 10, |frame| {
            panel.draw(frame, frame.area()).unwrap()
        });
        assert!(loading.contains("loading AMM info"));

        panel
            .update(&Action::XrplAmmInfo(Some(Box::new(AmmSummary {
                asset1: "XRP".into(),
                asset2: "USD".into(),
                lp_token: "42 USD".into(),
                trading_fee: 12,
                pool1: "2.000000".into(),
                pool2: "3 USD".into(),
            }))))
            .unwrap();
        let out = crate::test_support::render_to_string(80, 10, |frame| {
            panel.draw(frame, frame.area()).unwrap()
        });
        for value in ["XRP", "USD", "2.000000", "3 USD", "42 USD", "12 (× 0.001%)"] {
            assert!(out.contains(value), "missing {value:?} in {out}");
        }
    }
}
