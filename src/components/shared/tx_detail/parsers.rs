use crate::components::shared::theme;
use crate::components::shared::tx_detail::format::{
    detail_line, format_xrpl_amount_from_value, push_common_lines_from_value,
};
use ratatui::text::{Line, Span};
use serde_json::Value;

fn ripple_time_line(label: &'static str, secs: u64) -> Line<'static> {
    let unix = super::ripple_to_unix(secs);
    detail_line(
        label,
        crate::components::shared::fmt::fmt_local_datetime(unix),
    )
}

/// One detail row: which field to read and how to show it. A row whose field is
/// absent, or of a JSON type the row does not read, is omitted.
#[derive(Clone, Copy)]
enum Row {
    /// String, shown as-is.
    Str(&'static str),
    /// Unsigned integer.
    Int(&'static str),
    /// Amount (drops or issued object).
    Amt(&'static str),
    /// Ripple-epoch seconds, shown as local datetime.
    Time(&'static str),
    /// Fee in 1/1000 percent (`500` → `0.500%`).
    Pct(&'static str),
    /// Hex-encoded text, shown decoded when printable, else as the raw hex.
    Hex(&'static str),
    /// Any non-null value: `Amount` as amount, integer `Expiration` as time,
    /// [`HEX_TEXT_FIELDS`] decoded, everything else plain.
    Any(&'static str),
    /// `SettleDelay` seconds as `Ns`.
    SettleDelay,
    /// `SignerEntries` as numbered `Signer N` rows.
    Signers,
    /// `NFTokenOffers` as numbered `Offer N` rows.
    Offers,
    /// `RegularKey`, or a dim `(removed)` when absent.
    RegularKey,
    /// `XChainBridge` in the flat `lockDoor,lockIssue,issueDoor,issueIssue` form.
    Bridge,
}

fn push_row(lines: &mut Vec<Line<'static>>, tx: &Value, row: Row) {
    let str_field = |k: &str| tx.get(k).and_then(Value::as_str);
    let int_field = |k: &str| tx.get(k).and_then(Value::as_u64);
    match row {
        Row::Str(k) => {
            if let Some(v) = str_field(k) {
                lines.push(detail_line(k, v.to_string()));
            }
        }
        Row::Int(k) => {
            if let Some(n) = int_field(k) {
                lines.push(detail_line(k, n.to_string()));
            }
        }
        Row::Amt(k) => {
            if let Some(v) = tx.get(k) {
                lines.push(detail_line(k, format_xrpl_amount_from_value(v)));
            }
        }
        Row::Time(k) => {
            if let Some(secs) = int_field(k) {
                lines.push(ripple_time_line(k, secs));
            }
        }
        Row::Pct(k) => {
            if let Some(fee) = int_field(k) {
                lines.push(detail_line(k, format!("{:.3}%", fee as f64 / 1000.0)));
            }
        }
        Row::Hex(k) => {
            if let Some(s) = str_field(k) {
                lines.push(detail_line(k, hex_text(s)));
            }
        }
        Row::Any(k) => {
            let Some(value) = tx.get(k).filter(|v| !v.is_null()) else {
                return;
            };
            if k == "Expiration"
                && let Some(secs) = value.as_u64()
            {
                lines.push(ripple_time_line(k, secs));
                return;
            }
            let text = match value {
                _ if k == "Amount" => format_xrpl_amount_from_value(value),
                Value::String(s) if HEX_TEXT_FIELDS.contains(&k) => hex_text(s),
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            lines.push(detail_line(k, text));
        }
        Row::SettleDelay => {
            if let Some(delay) = int_field("SettleDelay") {
                lines.push(detail_line("SettleDelay", format!("{}s", delay)));
            }
        }
        Row::Signers => {
            for (i, entry) in tx
                .get("SignerEntries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let entry = entry.get("SignerEntry");
                let account = entry
                    .and_then(|v| v.get("Account"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let weight = entry
                    .and_then(|v| v.get("SignerWeight"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                lines.push(detail_line(
                    format!("Signer {}", i + 1),
                    format!("{} (weight: {})", account, weight),
                ));
            }
        }
        Row::Offers => {
            for (i, offer) in tx
                .get("NFTokenOffers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let val_str = offer.as_str().unwrap_or("?");
                lines.push(detail_line(format!("Offer {}", i + 1), val_str.to_string()));
            }
        }
        Row::RegularKey => match str_field("RegularKey") {
            Some(key) => lines.push(detail_line("RegularKey", key.to_string())),
            None => lines.push(Line::from(vec![
                Span::styled("RegularKey", theme::accent_style()),
                Span::raw(": "),
                Span::styled("(removed)", theme::dim_style()),
            ])),
        },
        Row::Bridge => {
            if let Some(b) = tx.get("XChainBridge") {
                let part = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("?").to_string();
                let issue = |k: &str| b.get(k).map_or_else(|| "?".into(), fmt_issue);
                lines.push(detail_line(
                    "XChainBridge",
                    format!(
                        "{},{},{},{}",
                        part("LockingChainDoor"),
                        issue("LockingChainIssue"),
                        part("IssuingChainDoor"),
                        issue("IssuingChainIssue")
                    ),
                ));
            }
        }
    }
}

fn hex_text(s: &str) -> String {
    crate::xrpl::hex_to_ascii(s).unwrap_or_else(|| s.to_string())
}

/// Issue object (`{"currency": "XRP"}` / `{"currency", "issuer"}`) as `XRP` / `CUR:issuer`.
fn fmt_issue(issue: &Value) -> String {
    let cur = issue.get("currency").and_then(Value::as_str).unwrap_or("?");
    match issue.get("issuer").and_then(Value::as_str) {
        Some(issuer) => format!("{cur}:{issuer}"),
        None => cur.to_string(),
    }
}

/// Every non-AMM type: common lines, then the type's rows in display order.
fn field_detail_lines(tx: &Value) -> Option<Vec<Line<'_>>> {
    use Row::*;
    let rows: &[Row] = match tx.get("TransactionType")?.as_str()? {
        "Payment" => &[Str("Destination"), Amt("Amount"), Int("DestinationTag")],
        "AccountSet" => &[
            Int("SetFlag"),
            Int("ClearFlag"),
            Hex("Domain"),
            Int("TickSize"),
            Int("TransferRate"),
        ],
        "TrustSet" => &[Amt("LimitAmount"), Int("QualityIn"), Int("QualityOut")],
        "OfferCreate" => &[
            Amt("TakerGets"),
            Amt("TakerPays"),
            Time("Expiration"),
            Int("OfferSequence"),
        ],
        "NFTokenMint" => &[
            Int("NFTokenTaxon"),
            Str("Issuer"),
            Pct("TransferFee"),
            Str("URI"),
        ],
        "OfferCancel" => &[Int("OfferSequence")],
        "CheckCreate" => &[
            Str("Destination"),
            Amt("SendMax"),
            Int("DestinationTag"),
            Time("Expiration"),
        ],
        "SignerListSet" => &[Int("SignerQuorum"), Signers],
        "EscrowCreate" => &[
            Str("Destination"),
            Amt("Amount"),
            Int("DestinationTag"),
            Time("FinishAfter"),
            Time("CancelAfter"),
            Str("Condition"),
        ],
        "EscrowFinish" => &[
            Str("Owner"),
            Int("OfferSequence"),
            Str("Condition"),
            Str("Fulfillment"),
        ],
        "EscrowCancel" => &[Str("Owner"), Int("OfferSequence")],
        "PaymentChannelCreate" => &[
            Str("Destination"),
            Amt("Amount"),
            SettleDelay,
            Str("PublicKey"),
            Int("DestinationTag"),
            Time("CancelAfter"),
        ],
        "PaymentChannelFund" => &[Str("Channel"), Amt("Amount"), Time("Expiration")],
        "PaymentChannelClaim" => &[
            Str("Channel"),
            Amt("Balance"),
            Amt("Amount"),
            Str("Signature"),
            Str("PublicKey"),
        ],
        "CheckCash" => &[Str("CheckID"), Amt("Amount"), Amt("DeliverMin")],
        "CheckCancel" => &[Str("CheckID")],
        "DepositPreauth" => &[Str("Authorize"), Str("Unauthorize")],
        "SetRegularKey" => &[RegularKey],
        "NFTokenBurn" => &[Str("NFTokenID"), Str("Owner")],
        "NFTokenCreateOffer" => &[
            Str("NFTokenID"),
            Amt("Amount"),
            Str("Owner"),
            Time("Expiration"),
            Str("Destination"),
        ],
        "NFTokenAcceptOffer" => &[
            Str("NFTokenSellOffer"),
            Str("NFTokenBuyOffer"),
            Amt("NFTokenBrokerFee"),
        ],
        "NFTokenCancelOffer" => &[Offers],
        "TicketCreate" => &[Int("TicketCount")],
        "XChainCreateBridge"
        | "XChainModifyBridge"
        | "XChainCreateClaimID"
        | "XChainCommit"
        | "XChainClaim"
        | "XChainAccountCreateCommit" => &[
            Bridge,
            Str("XChainClaimID"),
            Str("Destination"),
            Str("OtherChainSource"),
            Str("OtherChainDestination"),
            Int("DestinationTag"),
            Amt("Amount"),
            Amt("SignatureReward"),
            Amt("MinAccountCreateAmount"),
        ],
        "Clawback" => &[Any("Amount"), Any("Holder")],
        "MPTokenIssuanceCreate" => &[
            Any("AssetScale"),
            Any("MaximumAmount"),
            Any("TransferFee"),
            Any("MPTokenMetadata"),
        ],
        "MPTokenIssuanceDestroy" | "MPTokenIssuanceSet" | "MPTokenAuthorize" => {
            &[Any("MPTokenIssuanceID"), Any("Holder")]
        }
        "CredentialCreate" => &[
            Any("Subject"),
            Any("CredentialType"),
            Any("Expiration"),
            Any("URI"),
        ],
        "CredentialAccept" | "CredentialDelete" => {
            &[Any("Issuer"), Any("Subject"), Any("CredentialType")]
        }
        "DIDSet" => &[Any("DIDDocument"), Any("URI"), Any("Data")],
        "DIDDelete" => &[],
        "OracleSet" => &[
            Any("OracleDocumentID"),
            Any("Provider"),
            Any("URI"),
            Any("AssetClass"),
            Any("LastUpdateTime"),
            Any("PriceDataSeries"),
        ],
        "OracleDelete" => &[Any("OracleDocumentID")],
        "PermissionedDomainSet" => &[Any("DomainID"), Any("AcceptedCredentials")],
        "PermissionedDomainDelete" => &[Any("DomainID")],
        _ => return None,
    };
    let mut lines = Vec::new();
    push_common_lines_from_value(&mut lines, tx);
    for &row in rows {
        push_row(&mut lines, tx, row);
    }
    Some(lines)
}

/// AMM detail fields in display order; absent fields remain omitted.
fn amm_detail_lines(tx: &Value) -> Option<Vec<Line<'_>>> {
    let tx_type = tx.get("TransactionType")?.as_str()?;
    let amount_fields: &[&str] = match tx_type {
        "AMMCreate" => &["Amount", "Amount2"],
        "AMMDeposit" => &[
            "Asset",
            "Asset2",
            "Amount",
            "Amount2",
            "EPrice",
            "LPTokenOut",
        ],
        "AMMWithdraw" => &[
            "Asset",
            "Asset2",
            "Amount",
            "Amount2",
            "EPrice",
            "LPTokenIn",
        ],
        "AMMVote" | "AMMDelete" => &["Asset", "Asset2"],
        "AMMBid" => &["Asset", "Asset2", "BidMin", "BidMax"],
        _ => return None,
    };
    let mut lines = Vec::new();
    push_common_lines_from_value(&mut lines, tx);
    for &field in amount_fields {
        if let Some(value) = tx.get(field).filter(|v| !v.is_null()) {
            lines.push(detail_line(field, format_xrpl_amount_from_value(value)));
        }
    }
    if matches!(tx_type, "AMMCreate" | "AMMVote") {
        push_row(&mut lines, tx, Row::Pct("TradingFee"));
    }
    Some(lines)
}

/// Hex-encoded text blobs: shown decoded when printable, else as the raw hex.
const HEX_TEXT_FIELDS: &[&str] = &[
    "CredentialType",
    "URI",
    "DIDDocument",
    "Data",
    "MPTokenMetadata",
    "Provider",
    "AssetClass",
];

/// Transaction key a typed-parser line label stands for (numbered list rows → their array).
pub(crate) fn rendered_key(label: &str) -> &str {
    if label.starts_with("Signer ") {
        "SignerEntries"
    } else if label.starts_with("Offer ") {
        "NFTokenOffers"
    } else {
        label
    }
}

/// Parser for one `TransactionType` (see [`TX_DETAIL_PARSERS`]).
pub(crate) type TxDetailParserFn = for<'a> fn(&'a Value) -> Option<Vec<Line<'a>>>;

/// Single registration table for typed TX detail parsers (49 types).
/// Adding a type: add its [`Row`] list to `field_detail_lines`, add a row to this table.
/// Six AMM types share `amm_detail_lines` (ordered fields, explicit `null`,
/// TradingFee formatting on AMMCreate/AMMVote). Shared label/value row:
/// `detail_line`; shared formatting: `format.rs::push_common_lines_from_value`.
pub(crate) const TX_DETAIL_PARSERS: &[(&str, TxDetailParserFn)] = &[
    ("Payment", field_detail_lines),
    ("AccountSet", field_detail_lines),
    ("TrustSet", field_detail_lines),
    ("OfferCreate", field_detail_lines),
    ("NFTokenMint", field_detail_lines),
    ("OfferCancel", field_detail_lines),
    ("CheckCreate", field_detail_lines),
    ("SignerListSet", field_detail_lines),
    ("EscrowCreate", field_detail_lines),
    ("EscrowFinish", field_detail_lines),
    ("EscrowCancel", field_detail_lines),
    ("PaymentChannelCreate", field_detail_lines),
    ("PaymentChannelFund", field_detail_lines),
    ("PaymentChannelClaim", field_detail_lines),
    ("CheckCash", field_detail_lines),
    ("CheckCancel", field_detail_lines),
    ("DepositPreauth", field_detail_lines),
    ("SetRegularKey", field_detail_lines),
    ("NFTokenBurn", field_detail_lines),
    ("NFTokenCreateOffer", field_detail_lines),
    ("NFTokenAcceptOffer", field_detail_lines),
    ("NFTokenCancelOffer", field_detail_lines),
    ("AMMCreate", amm_detail_lines),
    ("AMMDeposit", amm_detail_lines),
    ("AMMWithdraw", amm_detail_lines),
    ("AMMVote", amm_detail_lines),
    ("AMMBid", amm_detail_lines),
    ("AMMDelete", amm_detail_lines),
    ("XChainCreateBridge", field_detail_lines),
    ("XChainModifyBridge", field_detail_lines),
    ("XChainCreateClaimID", field_detail_lines),
    ("XChainCommit", field_detail_lines),
    ("XChainClaim", field_detail_lines),
    ("XChainAccountCreateCommit", field_detail_lines),
    ("Clawback", field_detail_lines),
    ("MPTokenIssuanceCreate", field_detail_lines),
    ("MPTokenIssuanceDestroy", field_detail_lines),
    ("MPTokenIssuanceSet", field_detail_lines),
    ("MPTokenAuthorize", field_detail_lines),
    ("CredentialCreate", field_detail_lines),
    ("CredentialAccept", field_detail_lines),
    ("CredentialDelete", field_detail_lines),
    ("DIDSet", field_detail_lines),
    ("DIDDelete", field_detail_lines),
    ("OracleSet", field_detail_lines),
    ("OracleDelete", field_detail_lines),
    ("PermissionedDomainSet", field_detail_lines),
    ("PermissionedDomainDelete", field_detail_lines),
    ("TicketCreate", field_detail_lines),
];

/// Dispatch `TransactionType` to the registered parser, if any.
pub(crate) fn typed_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    let tx_type = tx.get("TransactionType")?.as_str()?;
    TX_DETAIL_PARSERS
        .iter()
        .find(|(name, _)| *name == tx_type)
        .and_then(|(_, parse)| parse(tx))
}

#[cfg(test)]
mod registry_tests {
    use super::{TX_DETAIL_PARSERS, typed_detail_lines};
    use serde_json::json;

    /// Contract: critical TX types are registered exactly once and dispatch.
    /// TC-094: registry covers required types without duplicates
    #[test]
    fn registry_covers_required_types_without_duplicates() {
        // (type, extra tx fields, label + value only that type's parser emits)
        let required = [
            (
                "Payment",
                json!({"Destination": "rDest"}),
                ("Destination", "rDest"),
            ),
            ("AccountSet", json!({"TickSize": 5}), ("TickSize", "5")),
            (
                "OfferCreate",
                json!({"TakerGets": "1000000"}),
                ("TakerGets", "1.000000"),
            ),
            ("TrustSet", json!({"QualityIn": 9}), ("QualityIn", "9")),
            (
                "EscrowCreate",
                json!({"Condition": "A0B1"}),
                ("Condition", "A0B1"),
            ),
            (
                "NFTokenMint",
                json!({"NFTokenTaxon": 7}),
                ("NFTokenTaxon", "7"),
            ),
            (
                "AMMCreate",
                json!({"TradingFee": 500}),
                ("TradingFee", "0.500%"),
            ),
        ];
        let names: Vec<&str> = TX_DETAIL_PARSERS.iter().map(|(n, _)| *n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        let mut uniq = sorted.clone();
        uniq.dedup();
        assert_eq!(
            sorted.len(),
            uniq.len(),
            "duplicate TransactionType in TX_DETAIL_PARSERS"
        );
        for (req, extra, (label, value)) in required {
            assert!(
                names.contains(&req),
                "missing required TransactionType parser: {req}"
            );
            let mut tx = json!({"TransactionType": req, "Account": "rTest"});
            tx.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let lines = typed_detail_lines(&tx).unwrap_or_else(|| panic!("no dispatch for {req}"));
            assert!(
                lines.iter().any(|l| {
                    let s = l.to_string();
                    s.contains(label) && s.contains(value)
                }),
                "{req} missing {label}={value}: {lines:?}"
            );
        }
    }

    /// TC-329: XChain types show the bridge in the flat `lockDoor,lockIssue,issueDoor,issueIssue`
    /// form plus claim id and amounts.
    #[test]
    fn xchain_detail_shows_flat_bridge() {
        let tx = json!({
            "TransactionType": "XChainCommit", "Account": "rTest",
            "XChainBridge": {
                "LockingChainDoor": "rA", "LockingChainIssue": {"currency": "XRP"},
                "IssuingChainDoor": "rB",
                "IssuingChainIssue": {"currency": "USD", "issuer": "rI"},
            },
            "XChainClaimID": "13f", "Amount": "5000000",
        });
        let text: String = typed_detail_lines(&tx)
            .expect("registered")
            .iter()
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(text.contains("rA,XRP,rB,USD:rI"), "{text}");
        assert!(text.contains("13f"), "{text}");
        assert!(text.contains("5.000000"), "{text}");
    }

    /// TC-094: an unregistered TransactionType has no typed parser (generic fallback).
    #[test]
    fn typed_detail_rejects_unregistered_type() {
        let tx = json!({"TransactionType": "NotARealType", "Account": "rTest"});
        assert!(typed_detail_lines(&tx).is_none());
    }
}
