use ratatui::{
    Frame,
    layout::{Constraint, Rect},
    widgets::{Cell, Paragraph, Row, Table},
};

use crate::{
    action::Action,
    components::{
        Component,
        shared::{
            fmt::fmt_local_datetime,
            selectable_table::{SelectableTableState, render_selectable_table},
            theme,
            widgets::{render_loading_inline, titled_block_with_count},
        },
    },
    xrpl::{AggregatePrice, asset_display_name},
};

pub struct OraclePanel {
    prices: Vec<AggregatePrice>,
    table_state: SelectableTableState,
    tick: usize,
    pub is_focused: bool,
    /// Assumed until `XrplOracleNotConfigured` arrives, so startup shows "loading".
    configured: bool,
    /// Last per-pair `get_aggregate_price` error, shown while no pair has a price.
    last_error: Option<String>,
}

impl Default for OraclePanel {
    fn default() -> Self {
        Self {
            prices: Vec::new(),
            table_state: SelectableTableState::default(),
            tick: 0,
            is_focused: false,
            configured: true,
            last_error: None,
        }
    }
}

impl OraclePanel {
    pub(crate) fn render_content(&mut self, frame: &mut Frame, area: Rect) {
        let has_xrpl = !self.prices.is_empty();

        if !self.configured && !has_xrpl {
            let para = Paragraph::new("No XRPL oracles — set [[xrpl.oracles]] in config");
            frame.render_widget(para, area);
            return;
        }
        if !has_xrpl {
            if let Some(e) = &self.last_error {
                frame.render_widget(
                    Paragraph::new(e.as_str())
                        .style(theme::error_style())
                        .wrap(ratatui::widgets::Wrap { trim: true }),
                    area,
                );
                return;
            }
            render_loading_inline(frame, area, self.tick, "loading prices...");
            return;
        }

        let rows = self.prices.iter().map(|p| {
            let pair = format!(
                "{}/{}",
                asset_display_name(&p.base_asset),
                asset_display_name(&p.quote_asset)
            );
            Row::new(vec![
                Cell::from(pair),
                Cell::from(p.entire_set.mean.as_str()),
                Cell::from(p.entire_set.size.to_string()),
                Cell::from(p.entire_set.standard_deviation.as_str()),
                Cell::from(if p.time_unix_secs > 0 {
                    fmt_local_datetime(i64::try_from(p.time_unix_secs).unwrap_or(i64::MAX))
                } else {
                    "-".to_owned()
                }),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(14),
                Constraint::Length(12),
                Constraint::Length(6),
                Constraint::Length(10),
                Constraint::Fill(1),
            ],
        )
        .header(
            Row::new(vec!["Pair", "Mean", "Size", "Std Dev", "Time"])
                .style(theme::header_row_style()),
        );
        render_selectable_table(frame, area, table, &mut self.table_state, self.is_focused);
    }
}
impl Component for OraclePanel {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::XrplOraclePrices(prices) => {
                self.prices = prices.clone();
                self.prices.sort_by_cached_key(|p| {
                    format!(
                        "{}/{}",
                        asset_display_name(&p.base_asset),
                        asset_display_name(&p.quote_asset)
                    )
                });
                self.table_state.reset_len(self.prices.len());
                self.configured = true;
                self.last_error = None;
            }
            Action::XrplError(e) if e.starts_with("get_aggregate_price") => {
                self.last_error = Some(e.clone());
            }
            Action::NetworkChange(_) => {
                self.prices.clear();
                self.table_state.reset_len(0);
                self.last_error = None;
            }
            Action::XrplOracleNotConfigured => {
                self.configured = false;
            }
            _ => {
                self.table_state
                    .handle_row_select(action, self.is_focused, self.prices.len());
            }
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        let block = titled_block_with_count(
            "Oracle",
            self.table_state.selected(),
            self.prices.len(),
            self.is_focused,
        );
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.render_content(frame, inner);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xrpl::PriceStats;

    /// TC-162: Oracle panel not-configured / price table
    #[test]
    fn oracle_panel_renders_not_configured_and_price_rows() {
        let mut panel = OraclePanel::default();
        panel.update(&Action::XrplOracleNotConfigured).unwrap();
        let out = crate::test_support::render_to_string(90, 8, |frame| {
            panel.draw(frame, frame.area()).unwrap()
        });
        assert!(out.contains("No XRPL oracles"));

        let mut failing = OraclePanel::default();
        failing
            .update(&Action::XrplError(
                "get_aggregate_price(XRP/USD): timeout".into(),
            ))
            .unwrap();
        let out = crate::test_support::render_to_string(90, 8, |frame| {
            failing.draw(frame, frame.area()).unwrap()
        });
        assert!(out.contains("timeout"));
        failing
            .update(&Action::NetworkChange(crate::network::Network::Testnet))
            .unwrap();
        assert!(failing.last_error.is_none());

        panel
            .update(&Action::XrplOraclePrices(vec![AggregatePrice {
                base_asset: "XRP".into(),
                quote_asset: "USD".into(),
                entire_set: PriceStats {
                    mean: "0.52".into(),
                    size: 3,
                    standard_deviation: "0.01".into(),
                },
                trimmed_set: None,
                time_unix_secs: 1_700_000_000,
            }]))
            .unwrap();
        let out = crate::test_support::render_to_string(90, 8, |frame| {
            panel.draw(frame, frame.area()).unwrap()
        });
        assert!(out.contains("XRP/USD"));
        assert!(out.contains("0.52"));
    }
}
