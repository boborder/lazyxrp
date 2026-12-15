use std::borrow::Cow;

use crate::components::shared::theme;
use crate::components::shared::tx_detail::format::{
    format_xrpl_amount_from_value, push_common_lines_from_value,
};
use ratatui::text::{Line, Span};
use serde_json::Value;

fn detail_line(label: impl Into<Cow<'static, str>>, value: String) -> Line<'static> {
    let accent = theme::accent_style();
    Line::from(vec![
        Span::styled(label, accent),
        Span::raw(": "),
        Span::styled(value, accent),
    ])
}

fn ripple_time_line(label: &'static str, secs: u64) -> Line<'static> {
    let unix = super::ripple_to_unix(secs);
    detail_line(
        label,
        crate::components::shared::fmt::fmt_local_datetime(unix),
    )
}

/// Shared preamble for typed parsers: type guard, common lines, then extras.
fn typed_detail<'a>(
    tx: &'a Value,
    tx_type: &str,
    extra: impl FnOnce(&mut Vec<Line<'static>>),
) -> Option<Vec<Line<'a>>> {
    if tx.get("TransactionType")?.as_str() != Some(tx_type) {
        return None;
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    push_common_lines_from_value(&mut lines, tx);
    extra(&mut lines);
    Some(lines)
}

/// Payment detail lines parsed directly from Value (no clone).
fn payment_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "Payment", |lines| {
        if let Some(dest) = tx.get("Destination").and_then(Value::as_str) {
            lines.push(detail_line("Destination", dest.to_string()));
        }

        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }

        if let Some(tag) = tx.get("DestinationTag").and_then(Value::as_u64) {
            lines.push(detail_line("DestinationTag", tag.to_string()));
        }
    })
}

/// AccountSet detail lines parsed directly from Value.
fn account_set_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "AccountSet", |lines| {
        if let Some(set) = tx.get("SetFlag").and_then(Value::as_u64) {
            lines.push(detail_line("SetFlag", set.to_string()));
        }
        if let Some(clear) = tx.get("ClearFlag").and_then(Value::as_u64) {
            lines.push(detail_line("ClearFlag", clear.to_string()));
        }
        if let Some(domain) = tx.get("Domain").and_then(Value::as_str) {
            let text = crate::xrpl::hex_to_ascii(domain).unwrap_or_else(|| domain.to_string());
            lines.push(detail_line("Domain", text));
        }
        if let Some(tick) = tx.get("TickSize").and_then(Value::as_u64) {
            lines.push(detail_line("TickSize", tick.to_string()));
        }
        if let Some(rate) = tx.get("TransferRate").and_then(Value::as_u64) {
            lines.push(detail_line("TransferRate", rate.to_string()));
        }
    })
}

/// TrustSet detail lines parsed directly from Value.
fn trust_set_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "TrustSet", |lines| {
        if let Some(limit) = tx.get("LimitAmount") {
            lines.push(detail_line(
                "LimitAmount",
                format_xrpl_amount_from_value(limit),
            ));
        }

        if let Some(q_in) = tx.get("QualityIn").and_then(Value::as_u64) {
            lines.push(detail_line("QualityIn", q_in.to_string()));
        }
        if let Some(q_out) = tx.get("QualityOut").and_then(Value::as_u64) {
            lines.push(detail_line("QualityOut", q_out.to_string()));
        }
    })
}

/// OfferCreate detail lines parsed directly from Value.
fn offer_create_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "OfferCreate", |lines| {
        if let Some(gets) = tx.get("TakerGets") {
            lines.push(detail_line(
                "TakerGets",
                format_xrpl_amount_from_value(gets),
            ));
        }
        if let Some(pays) = tx.get("TakerPays") {
            lines.push(detail_line(
                "TakerPays",
                format_xrpl_amount_from_value(pays),
            ));
        }

        if let Some(exp) = tx.get("Expiration").and_then(Value::as_u64) {
            lines.push(ripple_time_line("Expiration", exp));
        }
        if let Some(seq) = tx.get("OfferSequence").and_then(Value::as_u64) {
            lines.push(detail_line("OfferSequence", seq.to_string()));
        }
    })
}

/// NFTokenMint detail lines parsed directly from Value.
fn nftoken_mint_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "NFTokenMint", |lines| {
        if let Some(taxon) = tx.get("NFTokenTaxon").and_then(Value::as_u64) {
            lines.push(detail_line("NFTokenTaxon", taxon.to_string()));
        }

        if let Some(issuer) = tx.get("Issuer").and_then(Value::as_str) {
            lines.push(detail_line("Issuer", issuer.to_string()));
        }
        if let Some(fee) = tx.get("TransferFee").and_then(Value::as_u64) {
            lines.push(detail_line(
                "TransferFee",
                format!("{:.3}%", fee as f64 / 1000.0),
            ));
        }
        if let Some(uri) = tx.get("URI").and_then(Value::as_str) {
            lines.push(detail_line("URI", uri.to_string()));
        }
    })
}

/// OfferCancel detail lines parsed directly from Value.
fn offer_cancel_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "OfferCancel", |lines| {
        if let Some(seq) = tx.get("OfferSequence").and_then(Value::as_u64) {
            lines.push(detail_line("OfferSequence", seq.to_string()));
        }
    })
}

/// CheckCreate detail lines parsed directly from Value.
fn check_create_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "CheckCreate", |lines| {
        if let Some(dest) = tx.get("Destination").and_then(Value::as_str) {
            lines.push(detail_line("Destination", dest.to_string()));
        }
        if let Some(send_max) = tx.get("SendMax") {
            lines.push(detail_line(
                "SendMax",
                format_xrpl_amount_from_value(send_max),
            ));
        }

        if let Some(tag) = tx.get("DestinationTag").and_then(Value::as_u64) {
            lines.push(detail_line("DestinationTag", tag.to_string()));
        }
        if let Some(exp) = tx.get("Expiration").and_then(Value::as_u64) {
            lines.push(ripple_time_line("Expiration", exp));
        }
    })
}

/// SignerListSet detail lines parsed directly from Value.
fn signer_list_set_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "SignerListSet", |lines| {
        if let Some(quorum) = tx.get("SignerQuorum").and_then(Value::as_u64) {
            lines.push(detail_line("SignerQuorum", quorum.to_string()));
        }

        if let Some(entries) = tx.get("SignerEntries").and_then(Value::as_array) {
            for (i, entry) in entries.iter().enumerate() {
                let account = entry
                    .get("SignerEntry")
                    .and_then(|v| v.get("Account"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let weight = entry
                    .get("SignerEntry")
                    .and_then(|v| v.get("SignerWeight"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                lines.push(detail_line(
                    format!("Signer {}", i + 1),
                    format!("{} (weight: {})", account, weight),
                ));
            }
        }
    })
}

/// EscrowCreate detail lines parsed directly from Value.
fn escrow_create_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "EscrowCreate", |lines| {
        if let Some(dest) = tx.get("Destination").and_then(Value::as_str) {
            lines.push(detail_line("Destination", dest.to_string()));
        }
        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }

        if let Some(tag) = tx.get("DestinationTag").and_then(Value::as_u64) {
            lines.push(detail_line("DestinationTag", tag.to_string()));
        }
        if let Some(finish) = tx.get("FinishAfter").and_then(Value::as_u64) {
            lines.push(ripple_time_line("FinishAfter", finish));
        }
        if let Some(cancel) = tx.get("CancelAfter").and_then(Value::as_u64) {
            lines.push(ripple_time_line("CancelAfter", cancel));
        }
        if let Some(cond) = tx.get("Condition").and_then(Value::as_str) {
            lines.push(detail_line("Condition", cond.to_string()));
        }
    })
}

/// EscrowFinish detail lines parsed directly from Value.
fn escrow_finish_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "EscrowFinish", |lines| {
        if let Some(owner) = tx.get("Owner").and_then(Value::as_str) {
            lines.push(detail_line("Owner", owner.to_string()));
        }
        if let Some(seq) = tx.get("OfferSequence").and_then(Value::as_u64) {
            lines.push(detail_line("OfferSequence", seq.to_string()));
        }

        if let Some(cond) = tx.get("Condition").and_then(Value::as_str) {
            lines.push(detail_line("Condition", cond.to_string()));
        }
        if let Some(ful) = tx.get("Fulfillment").and_then(Value::as_str) {
            lines.push(detail_line("Fulfillment", ful.to_string()));
        }
    })
}

/// EscrowCancel detail lines parsed directly from Value.
fn escrow_cancel_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "EscrowCancel", |lines| {
        if let Some(owner) = tx.get("Owner").and_then(Value::as_str) {
            lines.push(detail_line("Owner", owner.to_string()));
        }
        if let Some(seq) = tx.get("OfferSequence").and_then(Value::as_u64) {
            lines.push(detail_line("OfferSequence", seq.to_string()));
        }
    })
}

/// PaymentChannelCreate detail lines parsed directly from Value.
fn payment_channel_create_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "PaymentChannelCreate", |lines| {
        if let Some(dest) = tx.get("Destination").and_then(Value::as_str) {
            lines.push(detail_line("Destination", dest.to_string()));
        }
        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }
        if let Some(delay) = tx.get("SettleDelay").and_then(Value::as_u64) {
            lines.push(detail_line("SettleDelay", format!("{}s", delay)));
        }
        if let Some(pk) = tx.get("PublicKey").and_then(Value::as_str) {
            lines.push(detail_line("PublicKey", pk.to_string()));
        }

        if let Some(tag) = tx.get("DestinationTag").and_then(Value::as_u64) {
            lines.push(detail_line("DestinationTag", tag.to_string()));
        }
        if let Some(cancel) = tx.get("CancelAfter").and_then(Value::as_u64) {
            lines.push(ripple_time_line("CancelAfter", cancel));
        }
    })
}

/// PaymentChannelFund detail lines parsed directly from Value.
fn payment_channel_fund_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "PaymentChannelFund", |lines| {
        if let Some(channel) = tx.get("Channel").and_then(Value::as_str) {
            lines.push(detail_line("Channel", channel.to_string()));
        }
        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }

        if let Some(exp) = tx.get("Expiration").and_then(Value::as_u64) {
            lines.push(ripple_time_line("Expiration", exp));
        }
    })
}

/// PaymentChannelClaim detail lines parsed directly from Value.
fn payment_channel_claim_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "PaymentChannelClaim", |lines| {
        if let Some(channel) = tx.get("Channel").and_then(Value::as_str) {
            lines.push(detail_line("Channel", channel.to_string()));
        }

        if let Some(balance) = tx.get("Balance") {
            lines.push(detail_line(
                "Balance",
                format_xrpl_amount_from_value(balance),
            ));
        }
        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }
        if let Some(sig) = tx.get("Signature").and_then(Value::as_str) {
            lines.push(detail_line("Signature", sig.to_string()));
        }
        if let Some(pk) = tx.get("PublicKey").and_then(Value::as_str) {
            lines.push(detail_line("PublicKey", pk.to_string()));
        }
    })
}

/// CheckCash detail lines parsed directly from Value.
fn check_cash_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "CheckCash", |lines| {
        if let Some(check_id) = tx.get("CheckID").and_then(Value::as_str) {
            lines.push(detail_line("CheckID", check_id.to_string()));
        }

        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }
        if let Some(min) = tx.get("DeliverMin") {
            lines.push(detail_line(
                "DeliverMin",
                format_xrpl_amount_from_value(min),
            ));
        }
    })
}

/// CheckCancel detail lines parsed directly from Value.
fn check_cancel_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "CheckCancel", |lines| {
        if let Some(check_id) = tx.get("CheckID").and_then(Value::as_str) {
            lines.push(detail_line("CheckID", check_id.to_string()));
        }
    })
}

/// DepositPreauth detail lines parsed directly from Value.
fn deposit_preauth_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "DepositPreauth", |lines| {
        if let Some(auth) = tx.get("Authorize").and_then(Value::as_str) {
            lines.push(detail_line("Authorize", auth.to_string()));
        }
        if let Some(unauth) = tx.get("Unauthorize").and_then(Value::as_str) {
            lines.push(detail_line("Unauthorize", unauth.to_string()));
        }
    })
}

/// SetRegularKey detail lines parsed directly from Value.
fn set_regular_key_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "SetRegularKey", |lines| {
        if let Some(key) = tx.get("RegularKey").and_then(Value::as_str) {
            lines.push(detail_line("RegularKey", key.to_string()));
        } else {
            lines.push(Line::from(vec![
                Span::styled("RegularKey", theme::accent_style()),
                Span::raw(": "),
                Span::styled("(removed)", theme::dim_style()),
            ]));
        }
    })
}

/// NFTokenBurn detail lines parsed directly from Value.
fn nftoken_burn_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "NFTokenBurn", |lines| {
        if let Some(id) = tx.get("NFTokenID").and_then(Value::as_str) {
            lines.push(detail_line("NFTokenID", id.to_string()));
        }

        if let Some(owner) = tx.get("Owner").and_then(Value::as_str) {
            lines.push(detail_line("Owner", owner.to_string()));
        }
    })
}

/// NFTokenCreateOffer detail lines parsed directly from Value.
fn nftoken_create_offer_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "NFTokenCreateOffer", |lines| {
        if let Some(id) = tx.get("NFTokenID").and_then(Value::as_str) {
            lines.push(detail_line("NFTokenID", id.to_string()));
        }
        if let Some(amount) = tx.get("Amount") {
            lines.push(detail_line("Amount", format_xrpl_amount_from_value(amount)));
        }

        if let Some(owner) = tx.get("Owner").and_then(Value::as_str) {
            lines.push(detail_line("Owner", owner.to_string()));
        }
        if let Some(exp) = tx.get("Expiration").and_then(Value::as_u64) {
            lines.push(ripple_time_line("Expiration", exp));
        }
        if let Some(dest) = tx.get("Destination").and_then(Value::as_str) {
            lines.push(detail_line("Destination", dest.to_string()));
        }
    })
}

/// NFTokenAcceptOffer detail lines parsed directly from Value.
fn nftoken_accept_offer_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "NFTokenAcceptOffer", |lines| {
        if let Some(sell) = tx.get("NFTokenSellOffer").and_then(Value::as_str) {
            lines.push(detail_line("NFTokenSellOffer", sell.to_string()));
        }
        if let Some(buy) = tx.get("NFTokenBuyOffer").and_then(Value::as_str) {
            lines.push(detail_line("NFTokenBuyOffer", buy.to_string()));
        }
        if let Some(fee) = tx.get("NFTokenBrokerFee") {
            lines.push(detail_line(
                "NFTokenBrokerFee",
                format_xrpl_amount_from_value(fee),
            ));
        }
    })
}

/// NFTokenCancelOffer detail lines parsed directly from Value.
fn nftoken_cancel_offer_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "NFTokenCancelOffer", |lines| {
        if let Some(offers) = tx.get("NFTokenOffers").and_then(Value::as_array) {
            for (i, offer) in offers.iter().enumerate() {
                let val_str = offer.as_str().unwrap_or("?");
                lines.push(detail_line(format!("Offer {}", i + 1), val_str.to_string()));
            }
        }
    })
}

/// TicketCreate detail lines parsed directly from Value.
fn ticket_create_detail_lines<'a>(tx: &'a Value) -> Option<Vec<Line<'a>>> {
    typed_detail(tx, "TicketCreate", |lines| {
        if let Some(count) = tx.get("TicketCount").and_then(Value::as_u64) {
            lines.push(detail_line("TicketCount", count.to_string()));
        }
    })
}

/// Issue object (`{"currency": "XRP"}` / `{"currency", "issuer"}`) as `XRP` / `CUR:issuer`.
fn fmt_issue(issue: &Value) -> String {
    let cur = issue.get("currency").and_then(Value::as_str).unwrap_or("?");
    match issue.get("issuer").and_then(Value::as_str) {
        Some(issuer) => format!("{cur}:{issuer}"),
        None => cur.to_string(),
    }
}

/// Cross-chain bridge types share one parser (bridge as the flat `lockDoor,lockIssue,issueDoor,issueIssue`).
fn xchain_detail_lines(tx: &Value) -> Option<Vec<Line<'_>>> {
    let tx_type = tx.get("TransactionType")?.as_str()?;
    if !tx_type.starts_with("XChain") {
        return None;
    }
    let mut lines = Vec::new();
    push_common_lines_from_value(&mut lines, tx);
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
    for field in [
        "XChainClaimID",
        "Destination",
        "OtherChainSource",
        "OtherChainDestination",
    ] {
        if let Some(v) = tx.get(field).and_then(Value::as_str) {
            lines.push(detail_line(field, v.to_string()));
        }
    }
    if let Some(tag) = tx.get("DestinationTag").and_then(Value::as_u64) {
        lines.push(detail_line("DestinationTag", tag.to_string()));
    }
    for field in ["Amount", "SignatureReward", "MinAccountCreateAmount"] {
        if let Some(v) = tx.get(field) {
            lines.push(detail_line(field, format_xrpl_amount_from_value(v)));
        }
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
    if matches!(tx_type, "AMMCreate" | "AMMVote")
        && let Some(fee) = tx.get("TradingFee").and_then(Value::as_u64)
    {
        lines.push(detail_line(
            "TradingFee",
            format!("{:.3}%", fee as f64 / 1000.0),
        ));
    }
    Some(lines)
}

/// Clawback, MPT, Credential, DID, Oracle and PermissionedDomain share one field-list parser:
/// the fields below, in display order, formatted as amounts (`Amount`) or plain values.
fn misc_detail_lines(tx: &Value) -> Option<Vec<Line<'_>>> {
    let fields: &[&str] = match tx.get("TransactionType")?.as_str()? {
        "Clawback" => &["Amount", "Holder"],
        "MPTokenIssuanceCreate" => &[
            "AssetScale",
            "MaximumAmount",
            "TransferFee",
            "MPTokenMetadata",
        ],
        "MPTokenIssuanceDestroy" | "MPTokenIssuanceSet" | "MPTokenAuthorize" => {
            &["MPTokenIssuanceID", "Holder"]
        }
        "CredentialCreate" => &["Subject", "CredentialType", "Expiration", "URI"],
        "CredentialAccept" | "CredentialDelete" => &["Issuer", "Subject", "CredentialType"],
        "DIDSet" => &["DIDDocument", "URI", "Data"],
        "DIDDelete" => &[],
        "OracleSet" => &[
            "OracleDocumentID",
            "Provider",
            "URI",
            "AssetClass",
            "LastUpdateTime",
            "PriceDataSeries",
        ],
        "OracleDelete" => &["OracleDocumentID"],
        "PermissionedDomainSet" => &["DomainID", "AcceptedCredentials"],
        "PermissionedDomainDelete" => &["DomainID"],
        _ => return None,
    };
    let mut lines = Vec::new();
    push_common_lines_from_value(&mut lines, tx);
    for &field in fields {
        let Some(value) = tx.get(field).filter(|v| !v.is_null()) else {
            continue;
        };
        if field == "Expiration"
            && let Some(secs) = value.as_u64()
        {
            lines.push(ripple_time_line("Expiration", secs));
            continue;
        }
        let text = match value {
            _ if field == "Amount" => format_xrpl_amount_from_value(value),
            Value::String(s) if HEX_TEXT_FIELDS.contains(&field) => {
                crate::xrpl::hex_to_ascii(s).unwrap_or_else(|| s.clone())
            }
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            other => other.to_string(),
        };
        lines.push(detail_line(field, text));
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
/// Adding a type: write a `*_detail_lines` fn here, add a row to this table.
/// Six AMM types share `amm_detail_lines` (ordered fields, explicit `null`,
/// TradingFee formatting on AMMCreate/AMMVote). Shared label/value row:
/// `detail_line`; shared formatting: `format.rs::push_common_lines_from_value`.
pub(crate) const TX_DETAIL_PARSERS: &[(&str, TxDetailParserFn)] = &[
    ("Payment", payment_detail_lines),
    ("AccountSet", account_set_detail_lines),
    ("TrustSet", trust_set_detail_lines),
    ("OfferCreate", offer_create_detail_lines),
    ("NFTokenMint", nftoken_mint_detail_lines),
    ("OfferCancel", offer_cancel_detail_lines),
    ("CheckCreate", check_create_detail_lines),
    ("SignerListSet", signer_list_set_detail_lines),
    ("EscrowCreate", escrow_create_detail_lines),
    ("EscrowFinish", escrow_finish_detail_lines),
    ("EscrowCancel", escrow_cancel_detail_lines),
    ("PaymentChannelCreate", payment_channel_create_detail_lines),
    ("PaymentChannelFund", payment_channel_fund_detail_lines),
    ("PaymentChannelClaim", payment_channel_claim_detail_lines),
    ("CheckCash", check_cash_detail_lines),
    ("CheckCancel", check_cancel_detail_lines),
    ("DepositPreauth", deposit_preauth_detail_lines),
    ("SetRegularKey", set_regular_key_detail_lines),
    ("NFTokenBurn", nftoken_burn_detail_lines),
    ("NFTokenCreateOffer", nftoken_create_offer_detail_lines),
    ("NFTokenAcceptOffer", nftoken_accept_offer_detail_lines),
    ("NFTokenCancelOffer", nftoken_cancel_offer_detail_lines),
    ("AMMCreate", amm_detail_lines),
    ("AMMDeposit", amm_detail_lines),
    ("AMMWithdraw", amm_detail_lines),
    ("AMMVote", amm_detail_lines),
    ("AMMBid", amm_detail_lines),
    ("AMMDelete", amm_detail_lines),
    ("XChainCreateBridge", xchain_detail_lines),
    ("XChainModifyBridge", xchain_detail_lines),
    ("XChainCreateClaimID", xchain_detail_lines),
    ("XChainCommit", xchain_detail_lines),
    ("XChainClaim", xchain_detail_lines),
    ("XChainAccountCreateCommit", xchain_detail_lines),
    ("Clawback", misc_detail_lines),
    ("MPTokenIssuanceCreate", misc_detail_lines),
    ("MPTokenIssuanceDestroy", misc_detail_lines),
    ("MPTokenIssuanceSet", misc_detail_lines),
    ("MPTokenAuthorize", misc_detail_lines),
    ("CredentialCreate", misc_detail_lines),
    ("CredentialAccept", misc_detail_lines),
    ("CredentialDelete", misc_detail_lines),
    ("DIDSet", misc_detail_lines),
    ("DIDDelete", misc_detail_lines),
    ("OracleSet", misc_detail_lines),
    ("OracleDelete", misc_detail_lines),
    ("PermissionedDomainSet", misc_detail_lines),
    ("PermissionedDomainDelete", misc_detail_lines),
    ("TicketCreate", ticket_create_detail_lines),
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
    use super::{
        TX_DETAIL_PARSERS, account_set_detail_lines, payment_detail_lines, typed_detail_lines,
    };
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

    /// TC-094: typed parsers reject a mismatched TransactionType.
    #[test]
    fn typed_detail_rejects_mismatched_type() {
        let tx = json!({"TransactionType": "AccountSet", "Account": "rTest"});
        assert!(payment_detail_lines(&tx).is_none());
        assert!(account_set_detail_lines(&tx).is_some());
    }
}
