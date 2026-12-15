use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Gauge, Paragraph},
};
use std::sync::Arc;

use crate::{
    action::Action,
    components::{
        Component,
        shared::{fmt, theme, widgets::render_loading},
    },
    config::Config,
    xrpl::AccountSummary,
};

/// Default XRPL reserve_increment if no ledger has been observed yet.
/// (Mainnet currently 0.2 XRP = 200_000 drops; the live ledgerClose value
/// always overrides this.)
const DEFAULT_RESERVE_INC_DROPS: u32 = 200_000;
const DEFAULT_RESERVE_BASE_DROPS: u32 = 1_000_000;

#[derive(Default)]
pub struct AccountPanel {
    account: Option<AccountSummary>,
    last_tx_hash: Option<String>,
    last_price: Option<String>,
    reserve_base_drops: Option<u32>,
    reserve_inc_drops: Option<u32>,
    not_activated: bool,
    tick: usize,
    config: Option<Arc<Config>>,
    pub is_focused: bool,
}

impl AccountPanel {
    /// Left column: identity and activity.
    fn draw_identity(
        &self,
        frame: &mut Frame,
        area: Rect,
        account: &AccountSummary,
        balance_xrp: f64,
    ) {
        let label_style = theme::dim_style();
        let value_style = theme::accent_style();
        let currency = self
            .config
            .as_ref()
            .map(|c| c.xrpl.currency.clone())
            .unwrap_or_else(|| "CCY".to_string());
        let est_value = if let Some(price) = self.last_price.as_ref() {
            if let Ok(p) = price.parse::<f64>() {
                format!("{:.3} {}", balance_xrp * p, currency)
            } else {
                "-".to_string()
            }
        } else {
            "-".to_string()
        };
        let id_lines = vec![
            Line::from(vec![
                Span::styled("Account:    ", label_style),
                Span::styled(account.account.clone(), value_style),
            ]),
            Line::from(vec![
                Span::styled("Sequence:   ", label_style),
                Span::raw(fmt::group_digits_u64(u64::from(account.sequence))),
            ]),
            Line::from(vec![
                Span::styled("OwnerCount: ", label_style),
                Span::raw(account.owner_count.to_string()),
            ]),
            Line::from(vec![
                Span::styled("Last Tx:    ", label_style),
                Span::raw(self.last_tx_hash.clone().unwrap_or_else(|| "-".to_string())),
            ]),
            Line::from(vec![
                Span::styled("Mid Price:  ", label_style),
                Span::raw(self.last_price.clone().unwrap_or_else(|| "-".to_string())),
            ]),
            Line::from(vec![
                Span::styled("Est. Value: ", label_style),
                Span::raw(est_value),
            ]),
        ];

        frame.render_widget(Paragraph::new(id_lines), area);
    }

    /// Right column: balance, reserve and how much of the balance the reserve takes.
    fn draw_reserve(
        &self,
        frame: &mut Frame,
        area: Rect,
        account: &AccountSummary,
        balance_xrp: f64,
    ) {
        let label_style = theme::dim_style();
        let [balance_area, gauge_label_area, gauge_area, footnote_area] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(area);

        let reserve_base = self
            .reserve_base_drops
            .unwrap_or(DEFAULT_RESERVE_BASE_DROPS) as u64;
        let reserve_inc = self.reserve_inc_drops.unwrap_or(DEFAULT_RESERVE_INC_DROPS) as u64;
        let required_reserve_drops = reserve_base + (account.owner_count as u64) * reserve_inc;
        let required_reserve_xrp = required_reserve_drops as f64 / 1_000_000.0;
        let spendable_xrp =
            account.balance_drops.saturating_sub(required_reserve_drops) as f64 / 1_000_000.0;

        let balance_lines = vec![
            Line::from(vec![
                Span::styled("Balance:    ", label_style),
                Span::styled(
                    format!("{} XRP", fmt::fmt_xrp(balance_xrp)),
                    theme::success_style().bold(),
                ),
            ]),
            Line::from(vec![
                Span::styled("Spendable:  ", label_style),
                Span::styled(
                    format!("{} XRP", fmt::fmt_xrp(spendable_xrp)),
                    theme::accent_style(),
                ),
            ]),
            Line::from(vec![
                Span::styled("Reserve:    ", label_style),
                Span::raw(format!(
                    "{} XRP  ({} base + {} owners × {} XRP)",
                    fmt::fmt_xrp(required_reserve_xrp),
                    fmt::fmt_xrp(reserve_base as f64 / 1_000_000.0),
                    account.owner_count,
                    fmt::fmt_xrp(reserve_inc as f64 / 1_000_000.0),
                )),
            ]),
        ];
        frame.render_widget(Paragraph::new(balance_lines), balance_area);

        let usage_ratio: f64 = if balance_xrp > 0.0 {
            (required_reserve_xrp / balance_xrp).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let usage_pct = (usage_ratio * 100.0).round() as u16;
        let gauge_color = if usage_pct >= 90 {
            theme::ERROR
        } else if usage_pct >= 60 {
            theme::WARNING
        } else {
            theme::SUCCESS
        };
        frame.render_widget(
            Paragraph::new(Span::styled("Reserve usage", label_style)),
            gauge_label_area,
        );
        let gauge = Gauge::default()
            .gauge_style(Style::new().fg(gauge_color))
            .use_unicode(true)
            .ratio(usage_ratio)
            .label(format!("{usage_pct}%"));
        frame.render_widget(gauge, gauge_area);

        if self.reserve_base_drops.is_none() {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "(reserve values are defaults until first ledger close)",
                    theme::dim_style().italic(),
                )),
                footnote_area,
            );
        }
    }
}

impl Component for AccountPanel {
    fn register_config_handler(&mut self, config: Arc<Config>) -> color_eyre::Result<()> {
        self.config = Some(config);
        Ok(())
    }

    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::XrplAccount(account) => {
                self.account = Some((**account).clone());
                self.not_activated = false;
            }
            Action::XrplAccountNotFound => {
                self.account = None;
                self.not_activated = true;
            }
            Action::NetworkChange(_) => {
                self.account = None;
                self.not_activated = false;
                self.last_tx_hash = None;
                self.last_price = None;
                self.reserve_base_drops = None;
                self.reserve_inc_drops = None;
            }
            Action::XrplAccountTx(tx) => self.last_tx_hash = Some(tx.hash.clone()),
            Action::BookMidPrice(p) => self.last_price = Some(p.mid.clone()),
            Action::XrplLedgerClose {
                reserve_base_drops,
                reserve_inc_drops,
                ..
            } => {
                self.reserve_base_drops = Some(*reserve_base_drops);
                self.reserve_inc_drops = Some(*reserve_inc_drops);
            }
            _ => {}
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        if self.not_activated {
            let block = theme::panel_block("Account", self.is_focused);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "account not activated (unfunded: send it at least the base reserve)",
                    theme::dim_style(),
                ))
                .block(block),
                area,
            );
            return Ok(());
        }
        let Some(account) = &self.account else {
            render_loading(
                frame,
                area,
                "Account",
                self.tick,
                "loading account...",
                self.is_focused,
            );
            return Ok(());
        };

        let block = theme::panel_block("Account", self.is_focused);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        // Two columns: identity (left) | balance / reserve (right)
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(inner);

        let balance_xrp = account.balance_drops as f64 / 1_000_000.0;
        self.draw_identity(frame, left, account, balance_xrp);
        self.draw_reserve(frame, right, account, balance_xrp);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xrpl::AccountSummary;

    fn rendered(panel: &mut AccountPanel) -> String {
        crate::test_support::render_to_string(100, 12, |f| panel.draw(f, f.area()).unwrap())
    }

    /// TC-160: Account panel loading / populated
    #[test]
    fn account_panel_renders_loading_then_balance_and_reserve() {
        let mut panel = AccountPanel::default();
        assert!(rendered(&mut panel).contains("loading account"));

        panel
            .update(&Action::XrplAccount(Box::new(AccountSummary {
                account: "rTest".into(),
                balance_xrp: "10.000000".into(),
                balance_drops: 10_000_000,
                sequence: 7,
                owner_count: 1,
                flags: 0,
                regular_key: None,
                domain_hex: None,
            })))
            .unwrap();
        panel
            .update(&Action::XrplLedgerClose {
                ledger_index: 1,
                base_fee_drops: 12,
                reserve_base_drops: 1_000_000,
                reserve_inc_drops: 200_000,
            })
            .unwrap();

        let out = rendered(&mut panel);
        assert!(out.contains("rTest"));
        assert!(out.contains("10 XRP"));
        assert!(out.contains("Reserve:"));
        assert!(out.contains("1.2 XRP"));
        assert!(!out.contains("loading account"));

        panel
            .update(&Action::NetworkChange(crate::network::Network::Testnet))
            .unwrap();
        assert!(rendered(&mut panel).contains("loading account"));
        panel.update(&Action::XrplAccountNotFound).unwrap();
        assert!(rendered(&mut panel).contains("not activated"));
    }
}
