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
            amm::AmmPanel, book::BookPanel, flare_ftso::FlareFtsoPanel, oracle::OraclePanel,
            path_find::PathFindPanel, trust_lines::TrustLinesPanel,
        },
    },
    config::{Config, FlareDisplay},
};

pub struct MarketOracleTab {
    book: BookPanel,
    path: PathFindPanel,
    amm: AmmPanel,
    trust: TrustLinesPanel,
    ftso: FlareFtsoPanel,
    oracle: OraclePanel,
    focus_index: usize,
    /// Drawn rect per focus slot, in `focus_index` order (hidden FTSO skipped).
    areas: [Rect; 6],
    flare_display: FlareDisplay,
    action_tx: Option<tokio::sync::mpsc::UnboundedSender<Action>>,
}

impl MarketOracleTab {
    pub fn new(flare_display: FlareDisplay) -> Self {
        let mut book = BookPanel::default();
        book.is_focused = true;
        Self {
            book,
            path: PathFindPanel::default(),
            amm: AmmPanel::default(),
            trust: TrustLinesPanel::default(),
            ftso: FlareFtsoPanel::default(),
            oracle: OraclePanel::default(),
            focus_index: 0,
            areas: [Rect::default(); 6],
            flare_display,
            action_tx: None,
        }
    }

    fn panel_count(&self) -> usize {
        if self.flare_display == FlareDisplay::Off {
            5
        } else {
            6
        }
    }

    fn update_focus(&mut self) {
        let off = self.flare_display == FlareDisplay::Off;
        self.book.is_focused = self.focus_index == 0;
        self.path.is_focused = self.focus_index == 1;
        self.amm.is_focused = self.focus_index == 2;
        self.trust.is_focused = self.focus_index == 3;
        if off {
            // Hidden FTSO is skipped — index 4 lands on oracle.
            self.ftso.is_focused = false;
            self.oracle.is_focused = self.focus_index == 4;
        } else {
            self.ftso.is_focused = self.focus_index == 4;
            self.oracle.is_focused = self.focus_index == 5;
        }
    }
}

impl Component for MarketOracleTab {
    fn register_action_handler(
        &mut self,
        action_tx: tokio::sync::mpsc::UnboundedSender<Action>,
    ) -> color_eyre::Result<()> {
        self.action_tx = Some(action_tx.clone());
        self.book.register_action_handler(action_tx.clone())?;
        self.path.register_action_handler(action_tx.clone())?;
        self.amm.register_action_handler(action_tx.clone())?;
        self.trust.register_action_handler(action_tx.clone())?;
        self.ftso.register_action_handler(action_tx.clone())?;
        self.oracle.register_action_handler(action_tx)?;
        Ok(())
    }

    fn register_config_handler(&mut self, config: Arc<Config>) -> color_eyre::Result<()> {
        self.book.register_config_handler(Arc::clone(&config))?;
        self.path.register_config_handler(Arc::clone(&config))?;
        self.amm.register_config_handler(Arc::clone(&config))?;
        self.trust.register_config_handler(Arc::clone(&config))?;
        self.ftso.register_config_handler(Arc::clone(&config))?;
        self.oracle.register_config_handler(config)?;
        Ok(())
    }

    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        match action {
            Action::FocusNext => {
                self.focus_index = (self.focus_index + 1) % self.panel_count();
                self.update_focus();
            }
            Action::FocusPrev => {
                self.focus_index = (self.focus_index + self.panel_count() - 1) % self.panel_count();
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
            &mut [
                &mut self.book,
                &mut self.path,
                &mut self.amm,
                &mut self.trust,
                &mut self.ftso,
                &mut self.oracle,
            ],
            action,
            tx,
        )
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        let [top, bottom] =
            Layout::vertical([Constraint::Percentage(70), Constraint::Percentage(30)]).areas(area);
        let [top_left, top_right] =
            Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)]).areas(top);
        let [path_a, amm_a, trust_a] = Layout::vertical([
            Constraint::Percentage(34),
            Constraint::Percentage(33),
            Constraint::Percentage(33),
        ])
        .areas(top_right);
        if self.flare_display == FlareDisplay::Off {
            self.areas = [top_left, path_a, amm_a, trust_a, bottom, Rect::default()];
            self.book.draw(frame, top_left)?;
            self.path.draw(frame, path_a)?;
            self.amm.draw(frame, amm_a)?;
            self.trust.draw(frame, trust_a)?;
            self.oracle.draw(frame, bottom)?;
            return Ok(());
        }
        let [ftso_a, oracle_a] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(bottom);
        self.areas = [top_left, path_a, amm_a, trust_a, ftso_a, oracle_a];

        self.book.draw(frame, top_left)?;
        self.path.draw(frame, path_a)?;
        self.amm.draw(frame, amm_a)?;
        self.trust.draw(frame, trust_a)?;
        if self.flare_display == FlareDisplay::Compact {
            self.ftso.render_compact(frame, ftso_a);
        } else {
            self.ftso.draw(frame, ftso_a)?;
        }
        self.oracle.draw(frame, oracle_a)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_tab(tab: &mut MarketOracleTab) -> String {
        crate::test_support::render_to_string(120, 40, |f| tab.draw(f, f.area()).unwrap())
    }

    /// TC-118: Market Off omits the FTSO panel but keeps XRPL oracle; Full shows it.
    #[test]
    fn market_off_omits_ftso_panel() {
        let mut full = MarketOracleTab::new(FlareDisplay::Full);
        let prices = Action::FlareOraclePrices(vec![crate::xrpl::FlareFeedPrice {
            pair: "FLR/USD".into(),
            price: "0.03".into(),
            timestamp_unix_secs: 1,
            source: "test".into(),
        }]);
        full.update(&prices).unwrap();
        assert!(render_tab(&mut full).contains("FTSOv2"), "positive control");
        let mut tab = MarketOracleTab::new(FlareDisplay::Off);
        tab.update(&prices).unwrap();
        let out = render_tab(&mut tab);
        assert!(!out.contains("FTSOv2"));
        assert!(out.contains("Oracle"));
    }

    /// With Flare Off the hidden FTSO panel is never focused in either direction.
    #[test]
    fn market_off_focus_cycle_skips_hidden_ftso() {
        let mut tab = MarketOracleTab::new(FlareDisplay::Off);
        let mut seen_oracle = false;
        for action in [Action::FocusNext, Action::FocusPrev] {
            for _ in 0..12 {
                tab.update(&action).unwrap();
                assert!(!tab.ftso.is_focused);
                let n = [
                    &tab.book.is_focused,
                    &tab.path.is_focused,
                    &tab.amm.is_focused,
                    &tab.trust.is_focused,
                    &tab.oracle.is_focused,
                ]
                .iter()
                .filter(|f| ***f)
                .count();
                assert_eq!(n, 1, "exactly one visible panel focused");
                seen_oracle |= tab.oracle.is_focused;
            }
        }
        assert!(seen_oracle);
    }

    /// TC-377: a click focuses the panel drawn under it, with the hidden FTSO slot skipped.
    #[test]
    fn focus_at_focuses_panel_under_cell() {
        let mut tab = MarketOracleTab::new(FlareDisplay::Off);
        let lines =
            crate::test_support::render_to_lines(120, 40, |f| tab.draw(f, f.area()).unwrap());
        let at = |needle| crate::test_support::find_text(&lines, needle).expect(needle);

        let (x, y) = at("Trust Lines");
        tab.update(&Action::FocusAt(x, y + 1)).unwrap();
        assert!(tab.trust.is_focused);
        assert!(!tab.book.is_focused);

        let (x, y) = at("Oracle");
        tab.update(&Action::FocusAt(x, y + 1)).unwrap();
        assert!(tab.oracle.is_focused);
        assert!(!tab.trust.is_focused);
    }

    /// TC-119: Market Compact uses a one-line FTSO summary instead of the feed table.
    #[test]
    fn market_compact_uses_one_line_ftso_summary() {
        let mut tab = MarketOracleTab::new(FlareDisplay::Compact);
        tab.update(&Action::FlareOraclePrices(vec![
            crate::xrpl::FlareFeedPrice {
                pair: "FLR/USD".into(),
                price: "0.03".into(),
                timestamp_unix_secs: 1,
                source: "test".into(),
            },
        ]))
        .unwrap();
        let out = render_tab(&mut tab);
        assert!(out.contains("FLR/USD 0.03"));
        // "Source" is FTSO-table-header-only vocabulary (XRPL oracle header has none).
        assert!(!out.contains("Source"));
    }
}
