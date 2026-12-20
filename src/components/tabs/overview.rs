use std::sync::Arc;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
};

use crate::{
    action::Action,
    components::{
        Component,
        panels::{
            combined_oracle::CombinedOraclePanel, flare_wallet::FlareWalletPanel,
            server::ServerPanel,
        },
    },
    config::{Config, FlareDisplay},
    network::Network,
};

/// Dashboard tab: server (left), Oracle/FTSO/FXRP combined (right).
pub struct OverviewTab {
    server: ServerPanel,
    combined: CombinedOraclePanel,
    flare_wallet: FlareWalletPanel,
    focus_index: usize,
    /// Drawn rect per focus slot (server, combined).
    areas: [Rect; 2],
    flare_display: FlareDisplay,
    action_tx: Option<tokio::sync::mpsc::UnboundedSender<Action>>,
}

impl OverviewTab {
    pub fn new(server_url: String, network: Network, flare_display: FlareDisplay) -> Self {
        let mut server = ServerPanel::new(server_url, network);
        server.is_focused = true;
        let combined = CombinedOraclePanel::new(flare_display);
        Self {
            server,
            combined,
            flare_wallet: FlareWalletPanel::default(),
            focus_index: 0,
            areas: [Rect::default(); 2],
            flare_display,
            action_tx: None,
        }
    }

    fn max_focus(&self) -> usize {
        if self.flare_display == FlareDisplay::Off {
            1
        } else {
            2
        }
    }

    fn update_focus(&mut self) {
        self.server.is_focused = self.focus_index == 0;
        self.combined.is_focused = self.flare_display != FlareDisplay::Off && self.focus_index == 1;
    }
}

impl Component for OverviewTab {
    fn register_config_handler(&mut self, config: Arc<Config>) -> color_eyre::Result<()> {
        self.flare_wallet.register_config_handler(config)?;
        Ok(())
    }

    fn register_action_handler(
        &mut self,
        action_tx: tokio::sync::mpsc::UnboundedSender<Action>,
    ) -> color_eyre::Result<()> {
        self.action_tx = Some(action_tx.clone());
        self.server.register_action_handler(action_tx.clone())?;
        self.combined.register_action_handler(action_tx.clone())?;
        self.flare_wallet.register_action_handler(action_tx)?;
        Ok(())
    }

    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        match action {
            Action::FocusNext if self.focus_index + 1 < self.max_focus() => {
                self.focus_index += 1;
                self.update_focus();
            }
            Action::FocusPrev if self.focus_index > 0 => {
                self.focus_index -= 1;
                self.update_focus();
            }
            Action::FocusAt(x, y) => {
                if let Some(i) = crate::components::area_at(&self.areas, *x, *y) {
                    self.focus_index = i;
                    self.update_focus();
                }
            }
            _ => {}
        }

        let tx = self.action_tx.as_ref();
        crate::components::update_children(
            &mut [&mut self.server, &mut self.flare_wallet, &mut self.combined],
            action,
            tx,
        )
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        if self.flare_display == FlareDisplay::Off {
            self.areas = [area, Rect::default()];
            self.server.draw(frame, area)?;
            return Ok(());
        }
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(44), Constraint::Percentage(56)])
                .areas(area);

        self.server.draw(frame, left)?;
        let [combined_area, wallet_area] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(7)]).areas(right);
        self.areas = [left, combined_area];
        self.combined.draw(frame, combined_area)?;
        self.flare_wallet.draw(frame, wallet_area)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_tab(tab: &mut OverviewTab) -> String {
        crate::test_support::render_to_string(120, 30, |f| tab.draw(f, f.area()).unwrap())
    }

    /// TC-116: Overview Off omits the combined Flare panel.
    #[test]
    fn overview_off_omits_combined_flare_panel() {
        let mut tab = OverviewTab::new("wss://example".into(), Network::Mainnet, FlareDisplay::Off);
        tab.update(&Action::XrplServerInfo(Box::new(
            crate::xrpl::ServerInfoSummary {
                ledger_index: 100,
                hostid: "rippled-test".into(),
                build_version: "1.2.3".into(),
                validation_quorum: None,
                validator_list: None,
            },
        )))
        .unwrap();
        let out = render_tab(&mut tab);
        assert!(
            out.contains("rippled-test"),
            "server panel must still render"
        );
        assert!(!out.contains("FTSO"));
    }

    /// With Flare Off focus never leaves the server panel (combined panel is hidden).
    #[test]
    fn overview_off_focus_stays_on_server() {
        let mut tab = OverviewTab::new("wss://example".into(), Network::Mainnet, FlareDisplay::Off);
        for action in [Action::FocusNext, Action::FocusPrev, Action::FocusNext] {
            tab.update(&action).unwrap();
            assert!(tab.server.is_focused && !tab.combined.is_focused);
        }
    }

    /// TC-380: a click focuses the panel drawn under it; with Flare Off the server panel spans
    /// the tab, so a click anywhere keeps focus on it and never reaches the hidden panel.
    #[test]
    fn focus_at_follows_flare_layout() {
        let mut tab = OverviewTab::new(
            "wss://example".into(),
            Network::Mainnet,
            FlareDisplay::Compact,
        );
        let lines =
            crate::test_support::render_to_lines(120, 30, |f| tab.draw(f, f.area()).unwrap());
        let (x, y) = crate::test_support::find_text(&lines, "Oracle / FTSO / FXRP").unwrap();
        tab.update(&Action::FocusAt(x, y + 1)).unwrap();
        assert!(tab.combined.is_focused && !tab.server.is_focused);
        let (x, y) = crate::test_support::find_text(&lines, "Server").unwrap();
        tab.update(&Action::FocusAt(x, y + 1)).unwrap();
        assert!(tab.server.is_focused && !tab.combined.is_focused);
    }

    /// TC-117: Overview Compact keeps split but uses one-line FTSO/FXRP summaries.
    #[test]
    fn overview_compact_uses_one_line_flare_summaries() {
        let mut tab = OverviewTab::new(
            "wss://example".into(),
            Network::Mainnet,
            FlareDisplay::Compact,
        );
        tab.update(&Action::FlareOraclePrices(vec![
            crate::xrpl::FlareFeedPrice {
                pair: "XRP/USD".into(),
                price: "0.52".into(),
                timestamp_unix_secs: 1,
                source: "test".into(),
            },
        ]))
        .unwrap();
        let out = render_tab(&mut tab);
        assert!(out.contains("Oracle / FTSO / FXRP"));
        assert!(out.contains("XRP/USD 0.52"));
        // "Source" is FTSO-table-header-only vocabulary (XRPL oracle header has none).
        assert!(!out.contains("Source"));
    }
}
