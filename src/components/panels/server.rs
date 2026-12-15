use std::collections::VecDeque;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{BarChart, Block, Paragraph},
};

use crate::{
    action::Action,
    components::{
        Component,
        shared::{fmt, selectable_table::SelectableTableState, theme, widgets::render_loading},
    },
    network::Network,
    xrpl::{DunlSummary, ServerInfoSummary},
};

/// The preset whose RPC URL is `url`; `None` for a custom endpoint.
fn preset_network(url: &str) -> Option<Network> {
    std::iter::successors(Some(Network::Mainnet), |n| {
        Some(n.next_network()).filter(|n| *n != Network::Mainnet)
    })
    .find(|n| n.rpc_url() == url)
}

const FEE_HISTORY_LEN: usize = 40;
/// URL / rippled version / ledger+host / fee+reserve / quorum+dUNL
const METRICS_LINES: u16 = 5;
#[path = "server_detail.rs"]
mod detail;
#[path = "server_dunl.rs"]
mod dunl;

use detail::{TomlFetch, ValidatorDetail, render_validator_detail};

fn dunl_expiry_tag(dunl: &DunlSummary) -> String {
    dunl.days_until_expiry()
        .map(|d| {
            if d < 0 {
                "expired".to_string()
            } else if d < 14 {
                format!("{d}d left!")
            } else {
                format!("{d}d left")
            }
        })
        .unwrap_or_default()
}

fn unl_count_match_tag(dunl_count: Option<usize>, node_unl_count: u32) -> Option<&'static str> {
    dunl_count.map(|d| {
        if d == node_unl_count as usize {
            "matches dUNL"
        } else {
            "≠ dUNL size"
        }
    })
}

#[derive(Default)]
pub struct ServerPanel {
    server_url: String,
    /// The fetched dUNL is mainnet's (vl.ripple.com); comparing it with another network's UNL is meaningless.
    network: Network,
    server_info: Option<ServerInfoSummary>,
    dunl: Option<DunlSummary>,
    dunl_table: SelectableTableState,
    open_ledger_fee_drops: Option<u32>,
    /// Reference (base) fee from ledger close; kept apart from the open-ledger fee.
    reference_fee_drops: Option<u32>,
    reserve_base_drops: Option<u32>,
    fee_history: VecDeque<u64>,
    tick: usize,
    pub is_focused: bool,
    detail: ValidatorDetail,
}

impl ServerPanel {
    pub fn new(server_url: String, network: Network) -> Self {
        Self {
            network,
            server_url,
            is_focused: false,
            ..Self::default()
        }
    }

    fn push_fee(&mut self, drops: u32) {
        if self.fee_history.len() >= FEE_HISTORY_LEN {
            self.fee_history.pop_front();
        }
        self.fee_history.push_back(drops as u64);
    }

    fn dunl_len(&self) -> usize {
        self.dunl.as_ref().map(|d| d.validators.len()).unwrap_or(0)
    }
}

impl ServerPanel {
    /// The metrics block: URL, version, ledger, fees, quorum and dUNL, plus the node's own UNL.
    fn metrics_lines(&self) -> Vec<Line<'static>> {
        let label_style = theme::dim_style();
        let server_info = self.server_info.as_ref();
        let ledger = server_info
            .map(|s| fmt::group_digits_u64(u64::from(s.ledger_index)))
            .unwrap_or_else(|| "-".to_string());
        let host = server_info
            .map(|s| crate::xrpl::sanitize_text(&s.hostid, 64))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let version = server_info
            .map(|s| crate::xrpl::sanitize_text(&s.build_version, 64))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let fee = self
            .open_ledger_fee_drops
            .map(|v| fmt::group_digits_u64(v as u64))
            .unwrap_or_else(|| "-".to_string());
        let ref_fee = self
            .reference_fee_drops
            .map(|v| fmt::group_digits_u64(v as u64))
            .unwrap_or_else(|| "-".to_string());
        let reserve = self
            .reserve_base_drops
            .map(|v| fmt::fmt_xrp(v as f64 / 1_000_000.0))
            .unwrap_or_else(|| "-".to_string());
        let quorum = server_info
            .and_then(|s| s.validation_quorum)
            .map(|q| q.to_string())
            .unwrap_or_else(|| "-".to_string());

        let dunl_count = self.dunl.as_ref().map(|d| d.validators.len()).unwrap_or(0);
        let dunl_seq = self
            .dunl
            .as_ref()
            .map(|d| d.sequence.to_string())
            .unwrap_or_else(|| "-".to_string());
        let dunl_exp = self.dunl.as_ref().map(dunl_expiry_tag).unwrap_or_default();

        let mut lines = vec![
            Line::from(vec![
                Span::styled("URL:     ", label_style),
                Span::styled(
                    fmt::truncate_middle(&self.server_url, 48),
                    theme::accent_style(),
                ),
            ]),
            Line::from(vec![
                Span::styled("rippled: ", label_style),
                Span::styled(version, theme::accent_style()),
            ]),
            Line::from(vec![
                Span::styled("Ledger:  ", label_style),
                Span::styled(ledger, theme::accent_style()),
                Span::styled("  Host: ", label_style),
                Span::raw(host),
            ]),
            Line::from(vec![
                Span::styled("Fee:     ", label_style),
                Span::raw(format!("{fee} drops (open) · {ref_fee} ref")),
                Span::styled("  Reserve: ", label_style),
                Span::raw(format!("{reserve} XRP")),
            ]),
            Line::from(vec![
                Span::styled("Quorum:  ", label_style),
                Span::raw(quorum),
                Span::styled(
                    if self.network == Network::Mainnet {
                        "  dUNL: "
                    } else {
                        "  mainnet dUNL: "
                    },
                    label_style,
                ),
                Span::styled(
                    format!("{dunl_count} · seq {dunl_seq}"),
                    theme::accent_style(),
                ),
                Span::styled("  ", label_style),
                Span::styled(
                    dunl_exp.clone(),
                    if dunl_exp == "expired" {
                        theme::error_style()
                    } else if dunl_exp.contains('!') {
                        theme::warning_style()
                    } else {
                        theme::dim_style()
                    },
                ),
            ]),
        ];

        if let Some(vl) = server_info.and_then(|s| s.validator_list.as_ref()) {
            let match_note = unl_count_match_tag(
                self.dunl
                    .as_ref()
                    .filter(|_| self.network == Network::Mainnet)
                    .map(|d| d.validators.len()),
                vl.count,
            );
            let mut spans = vec![
                Span::styled("Node UNL:", label_style),
                Span::raw(" "),
                Span::styled(
                    format!("{} · {} val", vl.status, vl.count),
                    theme::accent_style(),
                ),
                Span::styled(format!(" · exp {}", vl.expiration), theme::dim_style()),
            ];
            if let Some(note) = match_note {
                let style = if note == "matches dUNL" {
                    theme::success_style()
                } else {
                    theme::warning_style()
                };
                spans.push(Span::raw(" · "));
                spans.push(Span::styled(note, style));
            }
            lines.push(Line::from(spans));
        }
        lines
    }

    /// Bar chart of the open-ledger fee over the last [`FEE_HISTORY_LEN`] polls.
    fn draw_fee_history(&self, frame: &mut Frame, area: Rect) {
        let fee_chart_data: Vec<(&str, u64)> = self.fee_history.iter().map(|&v| ("", v)).collect();
        let spark_block = Block::default()
            .title_style(theme::dim_style())
            .title(" open-ledger fee history (drops) ");
        let barchart = BarChart::default()
            .data(&fee_chart_data)
            .bar_width(2)
            .bar_gap(1)
            .bar_style(theme::accent_style())
            .value_style(theme::chart_value_style())
            .block(spark_block);
        frame.render_widget(barchart, area);
    }
}

impl Component for ServerPanel {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        if self.detail.visible {
            match action {
                Action::TxDetailToggle => {
                    self.detail.close();
                    return Ok(None);
                }
                Action::SelectNext | Action::FocusNext => {
                    self.detail.scroll = self.detail.scroll.saturating_add(1);
                    return Ok(None);
                }
                Action::SelectPrev | Action::FocusPrev => {
                    self.detail.scroll = self.detail.scroll.saturating_sub(1);
                    return Ok(None);
                }
                Action::Quit => return Ok(None),
                Action::XrplTomlFetched {
                    domain,
                    status,
                    content_type,
                    raw,
                    result,
                } => {
                    if let Some(idx) = self.dunl_table.selected()
                        && let (Some(d), Some(row)) = (
                            self.dunl.as_ref(),
                            self.dunl.as_ref().and_then(|d| d.validators.get(idx)),
                        )
                        && row.domain.as_deref() == Some(domain.as_str())
                    {
                        self.detail.set_toml(
                            row,
                            idx,
                            d,
                            TomlFetch {
                                status: *status,
                                content_type: content_type.clone(),
                                raw: raw.clone(),
                                result: result.clone(),
                            },
                        );
                    }
                    return Ok(None);
                }
                Action::NetworkChange(_) => {
                    self.detail.close();
                }
                Action::Tick
                | Action::XrplServerInfo(_)
                | Action::XrplDunl(_)
                | Action::XrplFee(_)
                | Action::XrplLedgerClose { .. } => {}
                _ => return Ok(None),
            }
        }
        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::NetworkChange(net) => {
                if preset_network(&self.server_url).is_some() {
                    self.server_url = net.rpc_url().to_string();
                }
                self.network = *net;
                self.server_info = None;
                self.fee_history.clear();
                self.open_ledger_fee_drops = None;
                self.reference_fee_drops = None;
                self.reserve_base_drops = None;
            }
            Action::XrplServerInfo(info) => self.server_info = Some((**info).clone()),
            Action::XrplDunl(dunl) => {
                self.dunl_table.reset_len(dunl.validators.len());
                self.dunl = Some(dunl.clone());
            }
            Action::XrplFee(fee) => {
                self.push_fee(fee.open_ledger_fee_drops);
                self.open_ledger_fee_drops = Some(fee.open_ledger_fee_drops);
            }
            Action::XrplLedgerClose {
                base_fee_drops,
                reserve_base_drops,
                ..
            } => {
                self.reference_fee_drops = Some(*base_fee_drops);
                self.reserve_base_drops = Some(*reserve_base_drops);
            }
            _a if self
                .dunl_table
                .handle_row_select(action, self.is_focused, self.dunl_len()) => {}
            Action::TxDetailToggle if self.is_focused && self.dunl_len() > 0 => {
                if let Some(idx) = self.dunl_table.selected()
                    && let (Some(d), Some(row)) = (
                        self.dunl.as_ref(),
                        self.dunl.as_ref().and_then(|d| d.validators.get(idx)),
                    )
                {
                    self.detail.open(row, idx, d);
                    if let Some(domain) = row.domain.as_deref() {
                        let expected_pubkey = row
                            .master_public_key
                            .as_deref()
                            .unwrap_or(&row.validation_public_key)
                            .to_string();
                        return Ok(Some(Action::RequestXrplToml {
                            domain: domain.to_string(),
                            expected_pubkey,
                        }));
                    }
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        if self.detail.visible {
            render_validator_detail(frame, area, &mut self.detail);
            return Ok(());
        }

        if self.server_info.is_none() {
            render_loading(
                frame,
                area,
                "Server",
                self.tick,
                "loading server info...",
                self.is_focused,
            );
            return Ok(());
        }
        let block = theme::panel_block("Server", self.is_focused);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let sparkline_height = if self.fee_history.len() > 1 { 4 } else { 0 };
        let node_unl_line = self
            .server_info
            .as_ref()
            .and_then(|s| s.validator_list.as_ref())
            .is_some();
        let metrics_lines = METRICS_LINES + u16::from(node_unl_line);

        let [metrics_area, list_area, spark_area] = Layout::vertical([
            Constraint::Length(metrics_lines),
            Constraint::Fill(1),
            Constraint::Length(sparkline_height),
        ])
        .areas(inner);

        frame.render_widget(Paragraph::new(self.metrics_lines()), metrics_area);

        match self.dunl.as_ref() {
            None => dunl::draw_dunl_loading(frame, list_area, self.tick, self.is_focused),
            Some(d) => {
                dunl::draw_dunl_panel(frame, list_area, d, &mut self.dunl_table, self.is_focused)
            }
        }

        if sparkline_height > 0 {
            self.draw_fee_history(frame, spark_area);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xrpl::FeeSummary;

    fn output(panel: &mut ServerPanel) -> String {
        crate::test_support::render_to_string(110, 18, |f| panel.draw(f, f.area()).unwrap())
    }

    /// TC-165: Server panel loading / metrics
    #[test]
    fn server_panel_renders_loading_then_metrics() {
        let mut panel = ServerPanel::new("http://local-rpc".into(), Network::Mainnet);
        assert!(output(&mut panel).contains("loading server info"));

        panel
            .update(&Action::XrplServerInfo(Box::new(ServerInfoSummary {
                ledger_index: 80_000_000,
                hostid: "local-host".into(),
                build_version: "2.5.0".into(),
                validation_quorum: Some(28),
                validator_list: None,
            })))
            .unwrap();
        panel
            .update(&Action::XrplFee(FeeSummary {
                open_ledger_fee_drops: 15,
            }))
            .unwrap();

        let out = output(&mut panel);
        assert!(out.contains("local-rpc"));
        assert!(out.contains("2.5.0"));
        assert!(out.contains("80,000,000"));
        assert!(out.contains("15 drops"));
        let quorum = out
            .lines()
            .find(|l| l.contains("Quorum:"))
            .expect("quorum line");
        assert!(quorum.contains("28"), "{quorum}");
    }

    #[test]
    fn unl_count_match_tag_compares_dunl_against_node_unl() {
        assert_eq!(unl_count_match_tag(Some(35), 35), Some("matches dUNL"));
        assert_eq!(unl_count_match_tag(Some(35), 34), Some("≠ dUNL size"));
        assert_eq!(unl_count_match_tag(None, 35), None);
    }

    #[test]
    fn stale_toml_fetch_for_other_domain_does_not_overwrite_detail() {
        use crate::xrpl::{DunlValidatorRow, XrplTomlData};
        use std::time::SystemTime;

        let mut panel = ServerPanel::new("http://local-rpc".into(), Network::Mainnet);
        panel.is_focused = true;
        panel
            .update(&Action::XrplDunl(DunlSummary {
                sequence: 1,
                expiration_ripple: 0,
                expiration_utc: "2026-01-01T00:00:00Z".into(),
                fetched_at: SystemTime::now(),
                validators: vec![DunlValidatorRow {
                    validation_public_key: "EDAA".into(),
                    has_manifest: true,
                    domain: Some("alpha.example".into()),
                    sequence: Some(1),
                    master_public_key: None,
                }],
            }))
            .unwrap();
        panel.update(&Action::TxDetailToggle).unwrap();
        assert!(panel.detail.visible);

        // Stale response for a different validator domain must be ignored.
        panel
            .update(&Action::XrplTomlFetched {
                domain: "other.example".into(),
                status: 200,
                content_type: Some("text/plain".into()),
                raw: Some("STALE_TOML".into()),
                result: Ok(XrplTomlData {
                    domain: "other.example".into(),
                    validator_found: true,
                    ..Default::default()
                }),
            })
            .unwrap();
        let rendered = |p: &mut ServerPanel| {
            crate::test_support::render_to_string(110, 26, |f| p.draw(f, f.area()).unwrap())
        };
        let after_stale = rendered(&mut panel);
        assert!(after_stale.contains("fetching..."), "{after_stale}");
        assert!(!after_stale.contains("STALE_TOML"), "{after_stale}");

        // Matching domain updates the open detail view.
        panel
            .update(&Action::XrplTomlFetched {
                domain: "alpha.example".into(),
                status: 200,
                content_type: Some("text/plain".into()),
                raw: Some("FRESH_TOML".into()),
                result: Ok(XrplTomlData {
                    domain: "alpha.example".into(),
                    validator_found: true,
                    ..Default::default()
                }),
            })
            .unwrap();
        let after_fresh = rendered(&mut panel);
        assert!(after_fresh.contains("FRESH_TOML"), "{after_fresh}");
    }

    #[test]
    fn background_updates_apply_while_validator_detail_open_and_network_change_closes_it() {
        use crate::xrpl::DunlValidatorRow;
        use std::time::SystemTime;

        let mut panel = ServerPanel::new("http://local-rpc".into(), Network::Mainnet);
        panel.is_focused = true;
        panel
            .update(&Action::XrplDunl(DunlSummary {
                sequence: 1,
                expiration_ripple: 0,
                expiration_utc: "2026-01-01T00:00:00Z".into(),
                fetched_at: SystemTime::now(),
                validators: vec![DunlValidatorRow {
                    validation_public_key: "EDAA".into(),
                    has_manifest: true,
                    domain: None,
                    sequence: Some(1),
                    master_public_key: None,
                }],
            }))
            .unwrap();
        panel.update(&Action::TxDetailToggle).unwrap();
        assert!(panel.detail.visible);

        panel
            .update(&Action::XrplServerInfo(Box::new(ServerInfoSummary {
                ledger_index: 90_000_000,
                hostid: "updated-host".into(),
                build_version: "2.6.0".into(),
                validation_quorum: Some(28),
                validator_list: None,
            })))
            .unwrap();
        panel
            .update(&Action::XrplFee(FeeSummary {
                open_ledger_fee_drops: 25,
            }))
            .unwrap();
        assert!(panel.detail.visible);
        assert_eq!(
            panel.server_info.as_ref().map(|s| s.ledger_index),
            Some(90_000_000)
        );
        assert_eq!(panel.open_ledger_fee_drops, Some(25));
        panel
            .update(&Action::XrplLedgerClose {
                ledger_index: 1,
                base_fee_drops: 10,
                reserve_base_drops: 1_000_000,
                reserve_inc_drops: 200_000,
            })
            .unwrap();
        assert_eq!(panel.open_ledger_fee_drops, Some(25));
        assert_eq!(panel.reference_fee_drops, Some(10));
        assert_eq!(panel.fee_history, VecDeque::from([25]));

        panel
            .update(&Action::NetworkChange(crate::network::Network::Testnet))
            .unwrap();
        assert!(!panel.detail.visible);
        assert!(panel.server_info.is_none() && panel.fee_history.is_empty());
        assert_eq!(panel.server_url, "http://local-rpc");

        let mut preset = ServerPanel::new(Network::Mainnet.rpc_url().into(), Network::Mainnet);
        preset
            .update(&Action::NetworkChange(Network::Testnet))
            .unwrap();
        assert_eq!(preset.server_url, Network::Testnet.rpc_url());
    }
}
