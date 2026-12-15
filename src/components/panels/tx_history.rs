use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Paragraph, Table},
};

use crate::{
    action::Action,
    components::{
        Component,
        shared::{
            selectable_table::{SelectableTableState, render_selectable_table},
            theme,
            tx_detail::{TxDetailState, render_tx_detail},
            widgets::{render_empty, render_loading, titled_block_with_count, tx_table},
        },
    },
    xrpl::TxRow,
};

#[derive(Default)]
pub struct TxHistoryPanel {
    txs: Vec<TxRow>,
    filtered: Option<Vec<usize>>,
    table_state: SelectableTableState,
    table: Table<'static>,
    tick: usize,
    has_received_history: bool,
    pub is_focused: bool,
    detail: TxDetailState,
    marker: Option<serde_json::Value>,
    has_more: bool,
    loading_more: bool,
    /// Set once `m` appended an older page; scheduled page-1 polls then merge instead of replace.
    has_appended: bool,
    is_filter_mode: bool,
    filter_input: String,
}

impl TxHistoryPanel {
    /// Bracketed paste into the filter while it is being edited (control characters dropped);
    /// ignored otherwise so pasted text never acts as hotkeys.
    pub fn paste(&mut self, text: &str) {
        if !self.is_focused || self.detail.visible || !self.is_filter_mode {
            return;
        }
        self.filter_input
            .extend(text.chars().filter(|c| !c.is_control()));
        self.reapply_filter();
    }

    fn reapply_filter(&mut self) {
        if self.filter_input.is_empty() {
            self.filtered = None;
        } else {
            let f = self.filter_input.to_lowercase();
            self.filtered = Some(
                self.txs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, r)| {
                        (r.tx_type.to_lowercase().contains(&f)
                            || r.hash.to_lowercase().contains(&f))
                        .then_some(index)
                    })
                    .collect(),
            );
        }
        let count = self.row_count();
        self.table_state.reset_len(count);
        self.table = tx_table((0..count).filter_map(|index| self.display_row(index)));
    }

    fn row_count(&self) -> usize {
        self.filtered
            .as_ref()
            .map(|v| v.len())
            .unwrap_or(self.txs.len())
    }

    fn display_row(&self, index: usize) -> Option<&TxRow> {
        self.txs.get(match &self.filtered {
            Some(indices) => *indices.get(index)?,
            None => index,
        })
    }
}

impl Component for TxHistoryPanel {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        let len = self.row_count();
        let open = matches!(action, Action::TxDetailToggle)
            .then(|| self.table_state.selected_if_focused(self.is_focused, len))
            .flatten()
            .and_then(|idx| self.display_row(idx))
            .map(|tx| (tx.tx_json.clone(), tx.meta_json.clone()));
        if self.detail.handle_panel_action(action, open) {
            return Ok(None);
        }

        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::XrplTxHistory(txs, marker) => {
                // A page with no hash in common is another account/network: replace.
                let overlaps = txs
                    .iter()
                    .any(|t| self.txs.iter().any(|r| r.hash == t.hash));
                if self.has_appended && overlaps {
                    let mut merged: Vec<TxRow> = txs
                        .iter()
                        .filter(|t| !self.txs.iter().any(|r| r.hash == t.hash))
                        .cloned()
                        .collect();
                    merged.append(&mut self.txs);
                    self.txs = merged;
                } else {
                    self.txs = txs.to_vec();
                    self.marker = marker.clone();
                    self.has_more = marker.is_some();
                    self.has_appended = false;
                }
                self.has_received_history = true;
                self.reapply_filter();
            }
            // Page-1 and `m` errors share the `account_tx:` prefix; Append dedupes if `m` re-sends a marker.
            Action::XrplError(e) if e.starts_with("account_tx") => self.loading_more = false,
            Action::NetworkChange(_) => {
                self.txs.clear();
                self.marker = None;
                self.has_more = false;
                self.loading_more = false;
                self.has_appended = false;
                self.has_received_history = false;
                self.reapply_filter();
            }
            Action::XrplTxHistoryAppend(txs, marker) => {
                self.has_appended = true;
                let fresh: Vec<TxRow> = txs
                    .iter()
                    .filter(|t| !self.txs.iter().any(|r| r.hash == t.hash))
                    .cloned()
                    .collect();
                self.txs.extend(fresh);
                self.marker = marker.clone();
                self.has_more = marker.is_some();
                self.loading_more = false;
                self.reapply_filter();
            }
            _ => {
                self.table_state
                    .handle_row_select(action, self.is_focused, len);
            }
        }
        Ok(None)
    }

    fn on_key_event(&mut self, key: KeyEvent) -> color_eyre::Result<Option<Action>> {
        if !self.is_focused || self.detail.visible {
            return Ok(None);
        }
        // Typing a filter must not reach the global keymap (`q` quits, digits switch tabs).
        if self.is_filter_mode {
            match key.code {
                KeyCode::Enter => {
                    self.is_filter_mode = false;
                    return Ok(Some(Action::SetKeymapSuppression(false)));
                }
                KeyCode::Esc => {
                    self.is_filter_mode = false;
                    self.filter_input.clear();
                    self.reapply_filter();
                    return Ok(Some(Action::SetKeymapSuppression(false)));
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.filter_input.push(c);
                    self.reapply_filter();
                }
                KeyCode::Backspace => {
                    self.filter_input.pop();
                    self.reapply_filter();
                }
                _ => {}
            }
            return Ok(None);
        }
        if key.code == KeyCode::Char('m') && self.has_more && !self.loading_more {
            self.loading_more = true;
            return Ok(Some(Action::RefreshTxHistoryMore(self.marker.clone())));
        }
        if key.code == KeyCode::Char('f') {
            self.is_filter_mode = true;
            self.filter_input.clear();
            self.reapply_filter();
            return Ok(Some(Action::SetKeymapSuppression(true)));
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        if !self.has_received_history {
            render_loading(
                frame,
                area,
                "Tx History",
                self.tick,
                "loading tx history...",
                self.is_focused,
            );
            return Ok(());
        }
        let row_count = self.row_count();
        if row_count == 0 && !self.is_filter_mode && self.filter_input.is_empty() {
            render_empty(frame, area, "Tx History", "None", self.is_focused);
            return Ok(());
        }
        let title = if self.filter_input.is_empty() {
            "Tx History".to_string()
        } else {
            format!("Tx History [filter: {}]", self.filter_input)
        };
        let block = titled_block_with_count(
            &title,
            self.table_state.selected(),
            row_count,
            self.is_focused,
        );
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let hint = if self.is_filter_mode {
            format!("Filter: {}_", self.filter_input)
        } else if self.loading_more {
            "loading more…".to_string()
        } else if self.has_more {
            "f: filter · m: more".to_string()
        } else {
            "f: filter".to_string()
        };

        let [table_area, hint_area] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);

        if row_count == 0 {
            frame.render_widget(
                Paragraph::new(Span::styled("no matches", theme::dim_style())),
                table_area,
            );
        } else {
            self.table = render_selectable_table(
                frame,
                table_area,
                std::mem::take(&mut self.table),
                &mut self.table_state,
                self.is_focused,
            );
        }

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(hint, theme::dim_style()))),
            hint_area,
        );

        render_tx_detail(frame, area, &mut self.detail);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xrpl::ArcValue;

    fn fixture_tx_row(hash: &str, tx_type: &str) -> TxRow {
        TxRow {
            hash: hash.to_string(),
            tx_type: tx_type.to_string(),
            ledger_index: 1,
            result: "tesSUCCESS".to_string(),
            direction: "·".to_string(),
            tx_json: ArcValue::new(serde_json::json!({"hash": hash, "TransactionType": tx_type})),
            meta_json: ArcValue::new(serde_json::json!({})),
        }
    }

    /// The history filter matches by field, renders only matching rows, and takes pasted text only
    /// while editing.
    ///
    /// TC-077-079: filter matches by field; empty filter shows all
    ///
    /// TC-365: paste goes to filter only while editing
    /// A pasted tx hash lands in the filter only while it is being edited; otherwise it is dropped.
    ///
    /// TC-153: filter input renders matching rows only
    #[test]
    fn history_filter() {
        // history filter matches by field and empty shows all
        /// Rows = expected displayed hashes in order; NoFilter = filtered cache stays empty
        enum Expected {
            Rows(&'static [&'static str]),
            NoFilter,
        }
        struct FilterCase {
            filter: &'static str,
            rows: &'static [(&'static str, &'static str)],
            expected: Expected,
        }
        let cases = [
            FilterCase {
                filter: "pay",
                rows: &[
                    ("aaa", "Payment"),
                    ("bbb", "OfferCreate"),
                    ("ccc", "Payment"),
                ],
                expected: Expected::Rows(&["aaa", "ccc"]),
            },
            FilterCase {
                filter: "cafe",
                rows: &[("deadbeef", "Payment"), ("cafebabe", "AccountSet")],
                expected: Expected::Rows(&["cafebabe"]),
            },
            FilterCase {
                filter: "",
                rows: &[("aaa", "Payment"), ("bbb", "TrustSet")],
                expected: Expected::NoFilter,
            },
        ];
        for FilterCase {
            filter: filter_input,
            rows,
            expected,
        } in cases
        {
            let mut panel = TxHistoryPanel {
                txs: rows
                    .iter()
                    .map(|&(hash, tx_type)| fixture_tx_row(hash, tx_type))
                    .collect(),
                filter_input: filter_input.to_string(),
                ..Default::default()
            };
            panel.reapply_filter();
            match expected {
                Expected::Rows(hashes) => {
                    assert_eq!(panel.row_count(), hashes.len(), "filter {filter_input:?}");
                    for (i, hash) in hashes.iter().enumerate() {
                        assert_eq!(
                            panel.display_row(i).unwrap().hash,
                            *hash,
                            "filter {filter_input:?}"
                        );
                    }
                }
                Expected::NoFilter => {
                    assert!(panel.filtered.is_none(), "filter {filter_input:?}");
                    assert_eq!(panel.row_count(), 2, "filter {filter_input:?}");
                }
            }
        }

        // paste goes to filter only while editing
        let mut panel = panel_with_payment_rows();
        panel.paste("ignored");
        assert!(panel.filter_input.is_empty());
        panel
            .on_key_event(KeyEvent::from(KeyCode::Char('f')))
            .unwrap();
        panel.paste("AB\r\nCD\u{1b}");
        assert_eq!(panel.filter_input, "ABCD");

        // filter input renders matching rows only
        let mut panel = panel_with_payment_rows();
        apply_payment_filter(&mut panel);
        let rendered = render_tx_history_panel(&mut panel);
        assert!(rendered.contains("first"));
        assert!(!rendered.contains("excluded"));
    }

    fn render_tx_history_panel(panel: &mut TxHistoryPanel) -> String {
        crate::test_support::render_to_string(100, 20, |f| panel.draw(f, f.area()).unwrap())
    }

    fn panel_with_payment_rows() -> TxHistoryPanel {
        let mut panel = TxHistoryPanel {
            is_focused: true,
            ..Default::default()
        };
        panel
            .update(&Action::XrplTxHistory(
                vec![
                    fixture_tx_row("first", "Payment"),
                    fixture_tx_row("excluded", "OfferCreate"),
                ],
                None,
            ))
            .unwrap();
        panel
    }

    fn apply_payment_filter(panel: &mut TxHistoryPanel) {
        panel
            .on_key_event(KeyEvent::from(KeyCode::Char('f')))
            .unwrap();
        for c in "pay".chars() {
            panel
                .on_key_event(KeyEvent::from(KeyCode::Char(c)))
                .unwrap();
        }
        panel.on_key_event(KeyEvent::from(KeyCode::Enter)).unwrap();
    }

    /// Appending keeps the filtered cache; a full replacement invalidates it.
    ///
    /// TC-154: append preserves filtered cache through redraw
    ///
    /// TC-156: full history replace invalidates cached rows
    #[test]
    fn history_cache_follows_appends_and_replacements() {
        // append preserves filtered cache
        let mut panel = panel_with_payment_rows();
        apply_payment_filter(&mut panel);
        panel
            .update(&Action::XrplTxHistoryAppend(
                vec![fixture_tx_row("second", "Payment")],
                None,
            ))
            .unwrap();
        let rendered = render_tx_history_panel(&mut panel);
        assert!(rendered.contains("first"));
        assert!(rendered.contains("second"));
        assert!(!rendered.contains("excluded"));

        // full history replace invalidates cached rows
        let mut panel = panel_with_payment_rows();
        apply_payment_filter(&mut panel);
        panel
            .update(&Action::XrplTxHistoryAppend(
                vec![fixture_tx_row("second", "Payment")],
                None,
            ))
            .unwrap();
        panel
            .update(&Action::XrplTxHistory(
                vec![fixture_tx_row("replacement", "Payment")],
                None,
            ))
            .unwrap();
        let rendered = render_tx_history_panel(&mut panel);
        assert!(rendered.contains("replacement"));
        assert!(!rendered.contains("first"));
        assert!(!rendered.contains("second"));
    }

    #[test]
    fn scheduled_page_one_keeps_loaded_older_pages() {
        let mut panel = TxHistoryPanel::default();
        let marker = Some(serde_json::json!({"ledger": 5}));
        let rows = |hs: &[&str]| {
            hs.iter()
                .map(|h| fixture_tx_row(h, "Payment"))
                .collect::<Vec<_>>()
        };
        panel
            .update(&Action::XrplTxHistory(rows(&["a", "b"]), marker.clone()))
            .unwrap();
        panel.loading_more = true;
        panel
            .update(&Action::XrplError("account_tx: timeout".into()))
            .unwrap();
        assert!(!panel.loading_more);
        panel
            .update(&Action::XrplTxHistoryAppend(
                rows(&["c", "d"]),
                marker.clone(),
            ))
            .unwrap();
        panel
            .update(&Action::XrplTxHistory(rows(&["new", "a"]), marker))
            .unwrap();
        let hashes: Vec<_> = panel.txs.iter().map(|t| t.hash.as_str()).collect();
        assert_eq!(hashes, ["new", "a", "b", "c", "d"]);
        assert!(panel.has_more);
    }

    #[test]
    fn network_change_unblocks_more_after_inflight_m() {
        let mut panel = TxHistoryPanel {
            is_focused: true,
            ..Default::default()
        };
        let rows = |hs: &[&str]| {
            hs.iter()
                .map(|h| fixture_tx_row(h, "Payment"))
                .collect::<Vec<_>>()
        };
        let marker = Some(serde_json::json!({"ledger": 5}));
        panel
            .update(&Action::XrplTxHistory(rows(&["a"]), marker.clone()))
            .unwrap();
        let m = KeyEvent::from(KeyCode::Char('m'));
        assert!(panel.on_key_event(m).unwrap().is_some());
        panel
            .update(&Action::NetworkChange(crate::network::Network::Devnet))
            .unwrap();
        panel
            .update(&Action::XrplTxHistory(rows(&["x"]), marker.clone()))
            .unwrap();
        assert!(matches!(
            panel.on_key_event(m).unwrap(),
            Some(Action::RefreshTxHistoryMore(mk)) if mk == marker
        ));
    }

    #[test]
    fn page_one_does_not_reenable_more_and_append_dedupes() {
        let mut panel = TxHistoryPanel {
            is_focused: true,
            ..Default::default()
        };
        let rows = |hs: &[&str]| {
            hs.iter()
                .map(|h| fixture_tx_row(h, "Payment"))
                .collect::<Vec<_>>()
        };
        let marker = Some(serde_json::json!({"ledger": 5}));
        panel
            .update(&Action::XrplTxHistory(rows(&["a", "b"]), marker.clone()))
            .unwrap();
        let m = KeyEvent::from(KeyCode::Char('m'));
        assert!(panel.on_key_event(m).unwrap().is_some());
        // Scheduled page-1 poll lands while `m` is in flight: `m` stays blocked.
        panel
            .update(&Action::XrplTxHistory(rows(&["a", "b"]), marker.clone()))
            .unwrap();
        assert!(panel.on_key_event(m).unwrap().is_none());
        // The same older page delivered twice is appended once.
        for _ in 0..2 {
            panel
                .update(&Action::XrplTxHistoryAppend(rows(&["c"]), marker.clone()))
                .unwrap();
        }
        let hashes: Vec<_> = panel.txs.iter().map(|t| t.hash.as_str()).collect();
        assert_eq!(hashes, ["a", "b", "c"]);

        // A page sharing no hash (other account) replaces even after an append.
        panel
            .update(&Action::XrplTxHistory(rows(&["z"]), None))
            .unwrap();
        let hashes: Vec<_> = panel.txs.iter().map(|t| t.hash.as_str()).collect();
        assert_eq!(hashes, ["z"]);
        assert!(!panel.has_more);
    }

    /// TC-155: tx detail toggle shows the selected transaction JSON
    #[test]
    fn tx_detail_toggle_shows_selected_tx_json() {
        let mut panel = panel_with_payment_rows();
        apply_payment_filter(&mut panel);
        panel
            .update(&Action::XrplTxHistoryAppend(
                vec![fixture_tx_row("second", "Payment")],
                None,
            ))
            .unwrap();
        panel.update(&Action::SelectNext).unwrap();
        panel.update(&Action::TxDetailToggle).unwrap();
        assert_eq!(panel.detail.tx_json.0["hash"], "second");
    }

    #[test]
    fn filter_ignores_ctrl_alt_and_keeps_bar_visible_on_no_matches() {
        let mut panel = panel_with_payment_rows();
        panel
            .on_key_event(KeyEvent::from(KeyCode::Char('f')))
            .unwrap();
        panel
            .on_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .unwrap();
        panel
            .on_key_event(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT))
            .unwrap();
        assert!(panel.filter_input.is_empty());

        for c in "zzz".chars() {
            panel
                .on_key_event(KeyEvent::from(KeyCode::Char(c)))
                .unwrap();
        }
        let rendered = render_tx_history_panel(&mut panel);
        assert!(rendered.contains("[filter: zzz]"), "{rendered}");
        assert!(rendered.contains("no matches"), "{rendered}");
        assert!(rendered.contains("Filter: zzz_"), "{rendered}");

        panel.on_key_event(KeyEvent::from(KeyCode::Enter)).unwrap();
        let after_enter = render_tx_history_panel(&mut panel);
        assert!(after_enter.contains("[filter: zzz]"), "{after_enter}");
        assert!(after_enter.contains("no matches"), "{after_enter}");
    }
}
