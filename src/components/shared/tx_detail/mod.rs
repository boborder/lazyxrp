use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};

use serde_json::Value;

use crate::action::Action;
use crate::components::shared::{theme, widgets::centered_popup_rect};
use crate::xrpl::ArcValue;
use crate::xrpl::ripple_to_unix;

mod format;
mod parsers;

use format::format_value;
use parsers::typed_detail_lines;

/// `TransactionType`s with a registered detail parser (coverage "read" column).
pub(crate) fn registered_tx_types() -> impl Iterator<Item = &'static str> {
    parsers::TX_DETAIL_PARSERS.iter().map(|(name, _)| *name)
}

/// Scrollable transaction-detail overlay state.
#[derive(Default)]
pub struct TxDetailState {
    pub visible: bool,
    pub tx_json: ArcValue,
    pub meta_json: ArcValue,
    pub scroll: u16,
    cached_paragraph: Option<Paragraph<'static>>,
}

impl TxDetailState {
    pub fn open(&mut self, tx_json: ArcValue, meta_json: ArcValue) {
        self.visible = true;
        self.tx_json = tx_json;
        self.meta_json = meta_json;
        self.scroll = 0;
        self.cached_paragraph = None;
    }

    pub fn close(&mut self) {
        self.visible = false;
        self.scroll = 0;
    }

    /// Consume interactive panel actions while open; let background data updates pass through.
    pub fn handle_action(&mut self, action: &Action) -> bool {
        if !self.visible {
            return false;
        }
        match action {
            Action::TxDetailToggle => {
                self.close();
                true
            }
            Action::SelectNext | Action::FocusNext => {
                self.scroll = self.scroll.saturating_add(1);
                true
            }
            Action::SelectPrev | Action::FocusPrev => {
                self.scroll = self.scroll.saturating_sub(1);
                true
            }
            Action::NetworkChange(_) => {
                self.close();
                false
            }
            Action::Quit
            | Action::RefreshAccount
            | Action::RefreshBook
            | Action::RefreshNfts
            | Action::RefreshLines
            | Action::RefreshTxHistory
            | Action::RefreshTxHistoryMore(_)
            | Action::RefreshLedgerObjects
            | Action::RefreshAccountEscrows
            | Action::RefreshAccountOffers
            | Action::NftBurnStart
            | Action::TxComposerOpen { .. }
            | Action::GenerateWalletKeys
            | Action::SelectAt(..) => true,
            _ => false,
        }
    }

    /// Overlay guard plus open-on-toggle for table panels.
    pub fn handle_panel_action(
        &mut self,
        action: &Action,
        open: Option<(ArcValue, ArcValue)>,
    ) -> bool {
        if self.handle_action(action) {
            return true;
        }
        if matches!(action, Action::TxDetailToggle)
            && let Some((tx_json, meta_json)) = open
        {
            self.open(tx_json, meta_json);
            return true;
        }
        false
    }
}

fn to_static_lines(lines: Vec<Line<'_>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            let spans: Vec<Span<'static>> = line
                .spans
                .into_iter()
                .map(|span| Span::styled(span.content.into_owned(), span.style))
                .collect();
            let mut new_line = Line::from(spans);
            new_line.style = line.style;
            new_line.alignment = line.alignment;
            new_line
        })
        .collect()
}

/// Render a centered popup with parsed transaction details.
pub fn render_tx_detail(frame: &mut Frame, area: Rect, state: &mut TxDetailState) {
    if !state.visible {
        return;
    }

    let popup = centered_popup_rect(area, 40, 12);

    frame.render_widget(Clear, popup);

    let tx_type = state
        .tx_json
        .0
        .get("TransactionType")
        .and_then(Value::as_str)
        .unwrap_or("Transaction");
    let block = theme::panel_block_owned(format!(" {tx_type} Detail "), true);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let [content_area, sb_area] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);

    let paragraph = state.cached_paragraph.get_or_insert_with(|| {
        Paragraph::new(to_static_lines(detail_lines_for(
            &state.tx_json.0,
            &state.meta_json.0,
        )))
        .wrap(Wrap { trim: true })
    });
    let max_scroll = paragraph
        .line_count(content_area.width)
        .saturating_sub(content_area.height as usize);
    state.scroll = (state.scroll as usize).min(max_scroll) as u16;
    *paragraph = std::mem::take(paragraph).scroll((state.scroll, 0));
    frame.render_widget(&*paragraph, content_area);

    let mut sb_state = ScrollbarState::new(max_scroll).position(state.scroll as usize);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .style(theme::dim_style())
            .thumb_style(theme::secondary_style()),
        sb_area,
        &mut sb_state,
    );
}

/// Transaction fields shown in this order (labelled, accent value) when no typed parser applies;
/// anything else falls under "Other fields".
const KNOWN_FIELDS: &[&str] = &[
    "TransactionType",
    "Account",
    "Destination",
    "Amount",
    "Fee",
    "Sequence",
    "SetFlag",
    "ClearFlag",
    "Domain",
    "TickSize",
    "TransferRate",
    "LimitAmount",
    "QualityIn",
    "QualityOut",
    "TakerGets",
    "TakerPays",
    "OfferSequence",
    "Expiration",
    "NFTokenID",
    "URI",
    "TransferFee",
    "NFTokenTaxon",
    "Issuer",
    "RegularKey",
    "SignerQuorum",
    "Channel",
    "PublicKey",
    "SettleDelay",
    "CancelAfter",
    "FinishAfter",
    "Condition",
    "Fulfillment",
    "OwnerCount",
    "Balance",
    "Flags",
    "LastLedgerSequence",
    "SourceTag",
    "DestinationTag",
    "InvoiceID",
    "SendMax",
    "DeliverMin",
    "Memos",
    "Signers",
    "TxnSignature",
    "SigningPubKey",
    "MPTokenIssuanceID",
    "Holder",
    "Asset",
    "Asset2",
    "TradingFee",
    "LPTokenOut",
    "LPTokenIn",
    "EPrice",
    "BidMin",
    "BidMax",
    "Authorize",
    "Unauthorize",
    "DIDDocument",
    "Data",
];

/// Detail lines of one transaction: header, then the typed parser's lines (or the recognised
/// fields when none applies), the remaining fields and the compact metadata.
fn detail_lines_for<'a>(tx: &'a Value, meta: &'a Value) -> Vec<Line<'a>> {
    let mut lines = header_lines(tx, meta);

    // Keys a typed parser (registration table in parsers.rs) rendered, read back from its labels;
    // the remaining known fields follow, and "Other fields" skips both.
    let mut rendered: Vec<String> = Vec::new();
    if let Some(mut typed_lines) = typed_detail_lines(tx) {
        rendered.push("TransactionType".into());
        rendered.extend(typed_lines.iter().filter_map(|line| {
            let label = line.spans.first()?.content.as_ref();
            Some(parsers::rendered_key(label).to_string())
        }));
        if let Some(delivered) = partial_payment_line(tx, meta) {
            let after_amount = typed_lines
                .iter()
                .position(|line| line.spans.first().is_some_and(|s| s.content == "Amount"))
                .map_or(typed_lines.len(), |i| i + 1);
            typed_lines.insert(after_amount, delivered);
        }
        lines.extend(typed_lines);
    }
    let is_rendered = |key: &str| rendered.iter().any(|r| r == key);

    let Value::Object(tx_object) = tx else {
        return lines;
    };
    lines.extend(known_field_lines(tx_object, is_rendered));
    lines.extend(other_field_lines(tx_object, is_rendered));
    lines.extend(metadata_lines(meta));
    lines
}

/// What a Payment with `tfPartialPayment` really delivered: `Amount` is only its upper limit, so a
/// `tesSUCCESS` alone says nothing about the received amount. `None` for every other transaction
/// and when the metadata has no `delivered_amount` (failed payment).
fn partial_payment_line(tx: &Value, meta: &Value) -> Option<Line<'static>> {
    const TF_PARTIAL_PAYMENT: u64 = 0x0002_0000;
    let flags = tx.get("Flags").and_then(Value::as_u64)?;
    if tx.get("TransactionType")?.as_str()? != "Payment" || flags & TF_PARTIAL_PAYMENT == 0 {
        return None;
    }
    let delivered = meta.get("delivered_amount").filter(|v| !v.is_null())?;
    let style = theme::warning_style();
    Some(Line::from(vec![
        Span::styled("Delivered (partial payment)", style),
        Span::raw(": "),
        Span::styled(format_value("delivered_amount", delivered), style),
    ]))
}

/// Hash, result, ledger and date, followed by a blank line.
fn header_lines<'a>(tx: &'a Value, meta: &'a Value) -> Vec<Line<'a>> {
    let mut lines = Vec::new();
    let value_style = theme::accent_style();
    let hi_style = Style::new().fg(theme::TITLE).bold();

    if let Some(hash) = tx.get("hash").and_then(Value::as_str) {
        lines.push(Line::from(vec![
            Span::styled("Hash", hi_style),
            Span::raw(": "),
            Span::styled(hash, theme::secondary_style()),
        ]));
    }

    let result = meta
        .get("TransactionResult")
        .and_then(Value::as_str)
        .or_else(|| tx.get("TransactionResult").and_then(Value::as_str))
        .unwrap_or("-");
    let result_style = if result == "tesSUCCESS" {
        theme::success_style()
    } else {
        theme::error_style()
    };
    lines.push(Line::from(vec![
        Span::styled("Result", hi_style),
        Span::raw(": "),
        Span::styled(result, result_style),
    ]));

    if let Some(ledger) = tx
        .get("ledger_index")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    {
        lines.push(Line::from(vec![
            Span::styled("Ledger", hi_style),
            Span::raw(": "),
            Span::styled(
                crate::components::shared::fmt::group_digits_u64(ledger),
                value_style,
            ),
        ]));
    }

    if let Some(date) = tx.get("date").and_then(Value::as_u64) {
        let ts = crate::components::shared::fmt::fmt_local_datetime(ripple_to_unix(date));
        lines.push(Line::from(vec![
            Span::styled("Date", hi_style),
            Span::raw(": "),
            Span::styled(ts, value_style),
        ]));
    }

    lines.push(Line::from(""));

    lines
}

/// The recognised fields of `tx_object`, in [`KNOWN_FIELDS`] order.
fn known_field_lines(
    tx_object: &serde_json::Map<String, Value>,
    skip: impl Fn(&str) -> bool,
) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let label_style = theme::dim_style();
    let value_style = theme::accent_style();
    for key in KNOWN_FIELDS.iter().filter(|k| !skip(k)) {
        if let Some(value) = tx_object.get(*key) {
            if value.is_null() {
                continue;
            }
            let formatted = format_value(key, value);
            lines.push(Line::from(vec![
                Span::styled(*key, label_style),
                Span::raw(": "),
                Span::styled(formatted, value_style),
            ]));
        }
    }
    lines
}

/// Fields that are neither shown elsewhere nor in [`KNOWN_FIELDS`], under an "Other fields" heading.
fn other_field_lines(
    tx_object: &serde_json::Map<String, Value>,
    skip: impl Fn(&str) -> bool,
) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let label_style = theme::dim_style();
    let hi_style = Style::new().fg(theme::TITLE).bold();
    let mut has_remaining = false;
    for (key, value) in tx_object.iter() {
        if KNOWN_FIELDS.contains(&key.as_str())
            || skip(key)
            || key == "hash"
            || key == "ledger_index"
            || key == "TransactionResult"
            || key == "date"
            || key == "meta"
        {
            continue;
        }
        if value.is_null() {
            continue;
        }
        if !has_remaining {
            lines.push(Line::from(""));
            lines.push(Line::styled("Other fields", hi_style));
            has_remaining = true;
        }
        let formatted = format_value(key, value);
        lines.push(Line::from(vec![
            Span::styled(key.as_str(), label_style),
            Span::raw(": "),
            Span::styled(formatted, theme::dim_style()),
        ]));
    }
    lines
}

/// Compact metadata block: every `meta` field but the result, with `AffectedNodes` as a count.
fn metadata_lines(meta: &Value) -> Vec<Line<'_>> {
    let Some(meta_obj) = meta.as_object() else {
        return Vec::new();
    };
    let label_style = theme::dim_style();
    let hi_style = Style::new().fg(theme::TITLE).bold();
    let mut lines = Vec::new();
    let mut meta_lines = Vec::new();
    for (key, value) in meta_obj.iter() {
        if key == "TransactionResult" || value.is_null() {
            continue;
        }
        if key == "AffectedNodes" {
            let count = value.as_array().map(|a| a.len()).unwrap_or(0);
            meta_lines.push(Line::from(vec![
                Span::styled(key.as_str(), label_style),
                Span::raw(": "),
                Span::styled(format!("[{count} nodes]"), theme::dim_style()),
            ]));
            continue;
        }
        let formatted = format_value(key, value);
        meta_lines.push(Line::from(vec![
            Span::styled(key.as_str(), label_style),
            Span::raw(": "),
            Span::styled(formatted, theme::dim_style()),
        ]));
    }
    if !meta_lines.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::styled("Metadata", hi_style));
        lines.extend(meta_lines);
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    fn arc(v: serde_json::Value) -> ArcValue {
        ArcValue(Arc::new(v))
    }

    /// Typed parsers keep the known fields they do not print and never print a field twice.
    #[test]
    fn typed_detail_keeps_unprinted_fields_once() {
        let labels = |tx: serde_json::Value| -> Vec<String> {
            detail_lines_for(&tx, &json!({}))
                .iter()
                .filter_map(|l| Some(l.spans.first()?.content.to_string()))
                .collect()
        };
        let count = |ls: &[String], k: &str| ls.iter().filter(|l| *l == k).count();

        let ls = labels(json!({
            "TransactionType": "Payment", "Account": "rA", "Destination": "rB",
            "Amount": {"currency": "USD", "value": "1", "issuer": "rI"},
            "SendMax": "2000000", "Flags": 131072, "Fee": "12"
        }));
        for k in ["SendMax", "Flags", "Amount", "Destination", "Fee"] {
            assert_eq!(count(&ls, k), 1, "{k} in {ls:?}");
        }

        let ls = labels(json!({
            "TransactionType": "MPTokenIssuanceCreate", "Account": "rA",
            "MaximumAmount": "1000", "AssetScale": 2
        }));
        assert_eq!(count(&ls, "MaximumAmount"), 1, "{ls:?}");
        assert_eq!(count(&ls, "AssetScale"), 1, "{ls:?}");
    }

    /// TC-386: a partial payment shows what was delivered right below the requested `Amount`; a
    /// payment without the flag, one with nothing delivered, and another type get no such line.
    #[test]
    fn partial_payment_shows_delivered_below_amount() {
        let payment = |flags: u32| {
            json!({
                "TransactionType": "Payment", "Account": "rA", "Destination": "rB",
                "Amount": {"currency": "USD", "value": "1000", "issuer": "rI"},
                "DestinationTag": 5, "Flags": flags, "Fee": "12"
            })
        };
        let texts = |tx: &serde_json::Value, meta: &serde_json::Value| -> Vec<String> {
            detail_lines_for(tx, meta)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        let has_delivered = |ls: &[String]| ls.iter().any(|l| l.starts_with("Delivered"));

        for (delivered, shown) in [
            (
                json!({"currency": "USD", "value": "0.01", "issuer": "rI"}),
                "0.01 USD (issuer: rI)",
            ),
            (json!("2500000"), "2.500000 XRP"),
            (json!("unavailable"), "unavailable"),
        ] {
            let meta = json!({"TransactionResult": "tesSUCCESS", "delivered_amount": delivered});
            // tfPartialPayment, alone and with tfLimitQuality
            for flags in [0x0002_0000, 0x0006_0000] {
                let ls = texts(&payment(flags), &meta);
                let amount = ls.iter().position(|l| l.starts_with("Amount: 1000 USD"));
                assert_eq!(
                    ls[amount.expect("Amount") + 1],
                    format!("Delivered (partial payment): {shown}")
                );
            }
            assert!(!has_delivered(&texts(&payment(0x8000_0000), &meta)));
        }
        let failed = json!({"TransactionResult": "tecPATH_DRY"});
        assert!(!has_delivered(&texts(&payment(0x0002_0000), &failed)));

        // The same bit is tfClose on a PaymentChannelClaim.
        let claim = json!({
            "TransactionType": "PaymentChannelClaim", "Account": "rA", "Amount": "1000000",
            "Flags": 0x0002_0000, "Fee": "12"
        });
        let meta = json!({"TransactionResult": "tesSUCCESS", "delivered_amount": "1000000"});
        let ls = texts(&claim, &meta);
        assert!(!ls.iter().any(|l| l.starts_with("Delivered (")), "{ls:?}");
    }

    /// TC-238: hostile `date` / time fields never overflow; huge values saturate and
    /// render as the placeholder instead of panicking (debug) or a wrapped date.
    #[test]
    fn ripple_to_unix_saturates() {
        assert_eq!(ripple_to_unix(0), 946_684_800);
        assert_eq!(ripple_to_unix(u64::MAX), i64::MAX);
        assert_eq!(ripple_to_unix(i64::MAX as u64), i64::MAX);
        assert_eq!(
            crate::components::shared::fmt::fmt_local_datetime(ripple_to_unix(u64::MAX)),
            "----/--/-- --:--:--"
        );
    }

    /// The detail overlay opens, closes and toggles from state and from the toggle action.
    ///
    /// TC-135: TxDetailToggle opens the overlay when a row can supply detail
    /// JSON, and is ignored when there is nothing to open.
    #[test]
    fn tx_detail_open_close_and_toggle() {
        // state open close
        let mut state = TxDetailState::default();
        assert!(!state.visible);
        state.scroll = 5;
        state.open(arc(json!({"hash":"abc"})), arc(json!({})));
        assert!(state.visible);
        assert_eq!(state.scroll, 0, "open resets scroll");
        assert_eq!(state.tx_json.0["hash"], "abc");
        state.scroll = 5;
        state.close();
        assert!(!state.visible);
        assert_eq!(state.scroll, 0, "close resets scroll");

        // toggle opens overlay
        let mut state = TxDetailState::default();
        assert!(!state.handle_panel_action(&Action::TxDetailToggle, None));
        assert!(!state.visible);

        assert!(state.handle_panel_action(
            &Action::TxDetailToggle,
            Some((arc(json!({"hash": "a"})), arc(json!({}))))
        ));
        assert!(state.visible);
        assert_eq!(state.scroll, 0);
        assert_eq!(state.tx_json.0["hash"], "a");
    }

    /// Detail lines: hash and result, the result read from meta, u64 ledger index, compact affected
    /// nodes.
    ///
    /// Ledger index renders comma-separated whether JSON is number or string.
    #[test]
    fn detail_lines_basic_fields_and_meta_fallbacks() {
        // shows hash and result
        // Empty tx/meta: result line is always present.
        let empty = json!({});
        let lines = detail_lines_for(&empty, &empty);
        assert!(lines[0].to_string().contains("Result"));

        // Hash and result values are shown when present.
        let tx = json!({"hash":"DEADBEEF","TransactionResult":"tesSUCCESS"});
        let meta = json!({});
        let lines = detail_lines_for(&tx, &meta);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert!(
            text.iter()
                .any(|s| s.contains("Hash") && s.contains("DEADBEEF"))
        );
        assert!(
            text.iter()
                .any(|s| s.contains("Result") && s.contains("tesSUCCESS"))
        );

        // result from meta fallback
        let tx = json!({});
        let meta = json!({"TransactionResult":"tecPATH_DRY"});
        let lines = detail_lines_for(&tx, &meta);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert!(text.iter().any(|s| s.contains("tecPATH_DRY")));

        // ledger index as u64
        {
            let cases: Vec<serde_json::Value> = vec![
                json!({"ledger_index":12345}),
                json!({"ledger_index":"67890"}),
            ];
            let expected = ["12,345", "67,890"];
            for (tx, exp) in cases.iter().zip(expected) {
                let meta = json!({});
                let lines = detail_lines_for(tx, &meta);
                let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
                assert!(
                    text.iter().any(|s| s.contains("Ledger") && s.contains(exp)),
                    "expected Ledger line with {exp}, got {text:?}"
                );
            }
        }

        // meta affected nodes compact
        let tx = json!({"hash":"abc"});
        let meta = json!({"AffectedNodes":[1,2,3],"TransactionResult":"tesSUCCESS"});
        let lines = detail_lines_for(&tx, &meta);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert!(
            text.iter()
                .any(|s| s.contains("AffectedNodes") && s.contains("[3 nodes]"))
        );
    }

    #[test]
    fn detail_lines_payment_typed_parser_success() {
        // Complete Payment JSON triggers typed parser; known fields are handled by it.
        let tx = json!({
            "TransactionType":"Payment",
            "Account":"rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
            "Destination":"rf1BiGeXwwQoi8Z2ueFYTEXSwuJYfV2Jpn",
            "Amount":"1000000",
            "Sequence":1,
            "Fee":"12"
        });
        let meta = json!({});
        let lines = detail_lines_for(&tx, &meta);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();

        // Typed parser produces Account, Destination, Amount lines
        assert!(
            text.iter()
                .any(|s| s.contains("Account") && s.contains("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh"))
        );
        assert!(
            text.iter()
                .any(|s| s.contains("Destination")
                    && s.contains("rf1BiGeXwwQoi8Z2ueFYTEXSwuJYfV2Jpn"))
        );
        assert!(
            text.iter()
                .any(|s| s.contains("Amount") && s.contains("1.000000"))
        );

        // Sequence and Fee also come from typed parser via push_common_lines
        assert!(text.iter().any(|s| s.contains("Sequence: 1")));
        assert!(
            text.iter()
                .any(|s| s.contains("Fee") && s.contains("0.000012"))
        );

        // Count "Amount:" occurrences — should appear exactly once (typed parser, not fallback)
        let amount_count = text.iter().filter(|s| s.contains("Amount")).count();
        assert_eq!(
            amount_count, 1,
            "Amount should appear exactly once (typed parser), found {}: {:?}",
            amount_count, text
        );
    }

    #[test]
    fn detail_lines_unknown_tx_type_shows_fields_in_other_section() {
        // Unknown TransactionType never matches a typed parser, so all fields fall through to known list + Other fields.
        let tx = json!({"TransactionType":"CustomTx","CustomField":"hello"});
        let meta = json!({});
        let lines = detail_lines_for(&tx, &meta);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();

        assert!(
            text.iter().any(|s| s.contains("Other fields")),
            "Should have Other fields section: {:?}",
            text
        );
        assert!(
            text.iter()
                .any(|s| s.contains("CustomField") && s.contains("hello")),
            "CustomField should be in Other fields: {:?}",
            text
        );
    }

    /// While the detail overlay is open: its cache is rebuilt on open, row-select scrolls it, and
    /// toggle / focus / other actions are handled.
    ///
    /// TC-093: opening a new tx clears cached render lines and shows the new tx on draw.
    ///
    /// TC-134: while open, Select/SelectPrev become scroll +/- and block the
    /// table underneath; while hidden the state lets actions pass through.
    ///
    /// Open overlay consumes interactive actions (Toggle closes, Focus* scroll, Quit is inert)
    /// while letting background updates pass through; scrolling past the end saturates and renders.
    #[test]
    fn tx_detail_overlay_state_contract() {
        // cache invalidated on open
        let mut state = TxDetailState::default();
        let tx1 = json!({"TransactionType":"Payment","Account":"rPaymentOnly","Amount":"1000000"});
        state.open(arc(tx1), arc(json!({})));
        // Simulate a stale draw cache from the first tx.
        let lines = detail_lines_for(&state.tx_json.0, &state.meta_json.0);
        state.cached_paragraph = Some(Paragraph::new(to_static_lines(lines)));

        let tx2 = json!({"TransactionType":"AccountSet","Account":"rAccountSetOnly","SetFlag":8});
        state.open(arc(tx2), arc(json!({})));

        let out = crate::test_support::render_to_string(80, 24, |frame| {
            render_tx_detail(frame, frame.area(), &mut state)
        });
        assert!(out.contains("AccountSet"));
        assert!(out.contains("rAccountSetOnly"));
        assert!(!out.contains("rPaymentOnly"));

        // open consumes row select as scroll
        let mut state = TxDetailState::default();
        assert!(
            !state.handle_action(&Action::SelectNext),
            "hidden overlay must not consume actions"
        );

        state.open(arc(json!({"hash": "a"})), arc(json!({})));
        assert!(state.handle_action(&Action::SelectNext));
        assert_eq!(state.scroll, 1);
        assert!(state.handle_action(&Action::SelectPrev));
        assert_eq!(state.scroll, 0);
        assert!(state.handle_action(&Action::SelectPrev));
        assert_eq!(state.scroll, 0, "scroll saturates at 0");

        state.close();
        assert!(!state.handle_action(&Action::SelectNext));

        // open handles toggle focus and other actions
        let mut state = TxDetailState::default();
        state.open(arc(json!({"hash": "a"})), arc(json!({})));
        assert!(
            state.handle_action(&Action::Quit),
            "Quit consumed while open"
        );
        assert!(state.visible && state.scroll == 0);
        assert!(
            !state.handle_action(&Action::Tick),
            "Tick passes through while open"
        );
        assert!(state.visible && state.scroll == 0);
        assert!(state.handle_action(&Action::FocusNext));
        assert_eq!(state.scroll, 1);
        assert!(state.handle_action(&Action::FocusPrev));
        assert_eq!(state.scroll, 0);

        state.scroll = u16::MAX;
        assert!(state.handle_action(&Action::SelectNext));
        assert_eq!(state.scroll, u16::MAX, "scroll saturates");
        let _ = crate::test_support::render_to_string(80, 24, |frame| {
            render_tx_detail(frame, frame.area(), &mut state)
        });

        state.scroll = 5;
        assert!(state.handle_action(&Action::TxDetailToggle));
        assert!(!state.visible);
        assert_eq!(state.scroll, 0);
    }

    #[test]
    fn wrapped_scroll_reaches_tail_without_overscroll() {
        let mut lines: Vec<Line<'static>> = (0..20)
            .map(|index| Line::from(format!("row {index}")))
            .collect();
        lines.push(Line::from("wrapped row ".repeat(20)));
        lines.push(Line::from("TAIL_MARKER"));
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });
        let popup = centered_popup_rect(Rect::new(0, 0, 40, 12), 40, 12);
        let content_width = popup.width - 3;
        let content_height = popup.height - 2;
        let rendered_rows = paragraph.line_count(content_width);
        let mut state = TxDetailState {
            visible: true,
            scroll: u16::MAX,
            cached_paragraph: Some(paragraph),
            ..Default::default()
        };

        let out = crate::test_support::render_to_string(40, 12, |frame| {
            render_tx_detail(frame, frame.area(), &mut state)
        });
        assert_eq!(
            state.scroll as usize,
            rendered_rows - content_height as usize
        );
        assert!(out.contains("TAIL_MARKER"), "tail must be reachable: {out}");

        state.scroll = u16::MAX;
        let scrolled = crate::test_support::render_to_string(40, 12, |frame| {
            render_tx_detail(frame, frame.area(), &mut state)
        });
        assert_eq!(scrolled, out, "overscroll must clamp to the same tail");
    }

    #[test]
    fn tx_detail_passes_background_updates_and_closes_on_network_change() {
        let mut state = TxDetailState::default();
        state.open(arc(json!({"hash": "a"})), arc(json!({})));

        for bg in [
            Action::Tick,
            Action::Resize(120, 40),
            Action::XrplBookOffers(Vec::new()),
            Action::XrplTxHistory(Vec::new(), None),
        ] {
            assert!(
                !state.handle_action(&bg),
                "{bg:?} must pass through to panels behind the overlay"
            );
            assert!(state.visible);
        }

        for interactive in [
            Action::Quit,
            Action::RefreshAccount,
            Action::RefreshBook,
            Action::RefreshLedgerObjects,
            Action::NftBurnStart,
            Action::TxComposerOpen {
                tx_type: "Payment".into(),
                fields: Vec::new(),
            },
        ] {
            assert!(
                state.handle_action(&interactive),
                "{interactive:?} must be consumed while overlay is open"
            );
            assert!(state.visible);
        }

        assert!(
            !state.handle_action(&Action::NetworkChange(crate::network::Network::Testnet)),
            "NetworkChange must pass through after closing stale detail"
        );
        assert!(!state.visible);
    }
}
