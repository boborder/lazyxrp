//! JSON-RPC response parsers for XRPL methods.

use serde_json::{Value, json};

use super::format::{format_amount, format_asset, hex_to_ascii};
use super::types::{
    AccountOfferRow, AccountTxPage, AggregatePrice, AmmSummary, ArcValue, EscrowRow, FeeSummary,
    LedgerObjectRow, NFTOKEN_FLAG_MUTABLE, NftRow, NodeValidatorListSummary, OfferRow,
    PathAlternative, PriceStats, RipplePathFindResult, ServerInfoSummary, SimulateResult,
    TrustLineRow, TxRow,
};
use super::util::{json_str, json_u32};

/// A submit the node accepted: `queued` = `terQUEUED` (held in the open-ledger queue, not yet
/// applied; may still expire or be dropped, so callers confirm via `tx`/`wait_validated`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitOutcome {
    pub hash: String,
    pub queued: bool,
}

pub(crate) fn parse_submit_success(value: &Value) -> color_eyre::Result<SubmitOutcome> {
    let result = value.get("result").unwrap_or(&Value::Null);
    let engine_result = super::util::sanitize_remote(
        result
            .get("engine_result")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let queued = engine_result == "terQUEUED";
    if engine_result != "tesSUCCESS" && !queued {
        let message = super::util::sanitize_remote(
            result
                .get("engine_result_message")
                .and_then(Value::as_str)
                .unwrap_or("transaction submission failed"),
        );
        return Err(color_eyre::eyre::eyre!(
            "submit failed: {engine_result} {message}"
        ));
    }

    let tx_hash = result
        .get("tx_json")
        .and_then(|v| v.get("hash"))
        .and_then(Value::as_str)
        .map(super::util::sanitize_remote)
        .filter(|hash| !hash.is_empty())
        .ok_or_else(|| color_eyre::eyre::eyre!("submit response missing transaction hash"))?;

    Ok(SubmitOutcome {
        hash: tx_hash,
        queued,
    })
}

pub(crate) fn parse_simulate_result(value: &Value) -> color_eyre::Result<SimulateResult> {
    let result = value.get("result").unwrap_or(&Value::Null);
    let mut tx_json = result
        .get("tx_json")
        .cloned()
        .ok_or_else(|| color_eyre::eyre::eyre!("simulate response missing tx_json"))?;

    let engine_result = super::util::sanitize_remote(
        result
            .get("engine_result")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );

    let engine_result_message = super::util::sanitize_remote(
        result
            .get("engine_result_message")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );

    let ledger_index = json_u32(value, &["result", "ledger_index"]);
    // rippled 3.x simulate autofills Fee/Sequence but not LastLedgerSequence; same +20 window as xrpl.js autofill.
    if tx_json.get("LastLedgerSequence").is_none() && ledger_index > 0 {
        tx_json["LastLedgerSequence"] = Value::from(ledger_index.saturating_add(20));
    }
    let meta = result.get("meta").cloned();

    Ok(SimulateResult {
        tx_json,
        engine_result,
        engine_result_message,
        ledger_index,
        meta,
    })
}

/// Widest `LastLedgerSequence` window (ledgers past simulate's `ledger_index`) we sign: ~5 min.
pub(crate) const MAX_LLS_WINDOW: u64 = 100;

/// Bind node-filled signing fields to the request: `Sequence` must be the one we asked for and
/// `LastLedgerSequence` must expire within [`MAX_LLS_WINDOW`] ledgers of simulate's `ledger_index`.
// ponytail: window is relative to the node's own ledger_index; a separate validated-ledger read would close that.
pub(crate) fn check_simulate_bound_to_request(
    request_tx: &Value,
    sim: &SimulateResult,
) -> Result<(), String> {
    let num = |v: &Value, k: &str| {
        v.get(k)
            .and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok()))
    };
    let (asked, got) = (num(request_tx, "Sequence"), num(&sim.tx_json, "Sequence"));
    if asked.is_some() && asked != got {
        return Err(format!(
            "refusing to sign: simulate Sequence {got:?} differs from requested {asked:?}"
        ));
    }
    let ledger = u64::from(sim.ledger_index);
    match num(&sim.tx_json, "LastLedgerSequence") {
        Some(lls) if ledger > 0 && lls > ledger && lls <= ledger + MAX_LLS_WINDOW => Ok(()),
        lls => Err(format!(
            "refusing to sign: LastLedgerSequence {lls:?} outside ledger {ledger} + {MAX_LLS_WINDOW}"
        )),
    }
}

pub(crate) fn parse_ripple_path_find(value: &Value) -> color_eyre::Result<RipplePathFindResult> {
    let result = value.get("result").unwrap_or(&Value::Null);

    let alternatives = result
        .get("alternatives")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|alt| PathAlternative {
                    paths_computed: alt.get("paths_computed").cloned().unwrap_or(Value::Null),
                    source_amount: alt.get("source_amount").cloned().unwrap_or(Value::Null),
                })
                .collect()
        })
        .unwrap_or_default();

    let destination_account = json_str(value, &["result", "destination_account"]).to_string();
    let destination_amount = result
        .get("destination_amount")
        .cloned()
        .unwrap_or(Value::Null);
    let source_account = json_str(value, &["result", "source_account"]).to_string();

    Ok(RipplePathFindResult {
        alternatives,
        destination_account,
        destination_amount,
        source_account,
    })
}

pub(crate) fn parse_aggregate_price_value(value: &Value) -> color_eyre::Result<AggregatePrice> {
    let result = value.get("result").unwrap_or(&Value::Null);

    let entire_set = result
        .get("entire_set")
        .ok_or_else(|| color_eyre::eyre::eyre!("get_aggregate_price: missing entire_set"))?;
    let entire = parse_price_stats(entire_set);
    let trimmed_set = result.get("trimmed_set").map(parse_price_stats);
    let time = result.get("time").and_then(Value::as_u64).unwrap_or(0);

    Ok(AggregatePrice {
        entire_set: entire,
        trimmed_set,
        time_unix_secs: time,
        base_asset: String::new(),
        quote_asset: String::new(),
    })
}

fn parse_price_stats(set: &Value) -> PriceStats {
    PriceStats {
        mean: set
            .get("mean")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        size: set
            .get("size")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        standard_deviation: set
            .get("standard_deviation")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

pub(crate) fn parse_server_info_value(value: &Value) -> ServerInfoSummary {
    let info_json = value.get("result").and_then(|v| v.get("info"));
    let quorum = info_json
        .and_then(|i| i.get("validation_quorum"))
        .and_then(Value::as_u64)
        .map(|v| v.min(u32::MAX as u64) as u32);
    let validator_list = info_json
        .and_then(|i| i.get("validator_list"))
        .and_then(parse_node_validator_list);
    ServerInfoSummary {
        ledger_index: json_u32(value, &["result", "info", "validated_ledger", "seq"]),
        hostid: json_str(value, &["result", "info", "hostid"]).to_string(),
        build_version: json_str(value, &["result", "info", "build_version"]).to_string(),
        validation_quorum: quorum,
        validator_list,
    }
}

pub(crate) fn parse_node_validator_list(value: &Value) -> Option<NodeValidatorListSummary> {
    let count = value.get("count").and_then(Value::as_u64)?;
    Some(NodeValidatorListSummary {
        count: count.min(u32::MAX as u64) as u32,
        status: value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("-")
            .to_string(),
        expiration: value
            .get("expiration")
            .and_then(Value::as_str)
            .unwrap_or("-")
            .to_string(),
    })
}

pub(crate) fn parse_fee_value(value: &Value) -> FeeSummary {
    FeeSummary {
        open_ledger_fee_drops: json_u32(value, &["result", "drops", "open_ledger_fee"]),
    }
}

pub(crate) fn parse_account_nfts_value(value: &Value) -> Vec<NftRow> {
    let nfts = value
        .get("result")
        .and_then(|v| v.get("account_nfts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    nfts.into_iter()
        .map(|n| {
            let flags = json_u32(&n, &["Flags"]);
            NftRow {
                nft_id: json_str(&n, &["NFTokenID"]).to_string(),
                taxon: json_u32(&n, &["NFTokenTaxon"]),
                serial: json_u32(&n, &["nft_serial"]),
                transfer_fee: u16::try_from(json_u32(&n, &["TransferFee"])).unwrap_or(u16::MAX),
                uri: {
                    let uri = json_str(&n, &["URI"]);
                    hex_to_ascii(uri).unwrap_or_else(|| uri.to_string())
                },
                is_mutable: (flags & NFTOKEN_FLAG_MUTABLE) != 0,
                raw_json: ArcValue::new(n),
            }
        })
        .collect()
}

pub(crate) fn parse_account_lines_value(value: &Value) -> Vec<TrustLineRow> {
    let lines = value
        .get("result")
        .and_then(|v| v.get("lines"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    lines
        .into_iter()
        .map(|l| TrustLineRow {
            currency: json_str(&l, &["currency"]).to_string(),
            account: json_str(&l, &["account"]).to_string(),
            balance: json_str(&l, &["balance"]).to_string(),
            limit: json_str(&l, &["limit"]).to_string(),
            raw_json: ArcValue::new(l),
        })
        .collect()
}

/// rippled `amm_info` (snake_case; the pool assets are implied by `amount` / `amount2`).
pub(crate) fn parse_amm_info_value(value: &Value) -> AmmSummary {
    let amm = value
        .get("result")
        .and_then(|v| v.get("amm"))
        .unwrap_or(&Value::Null);
    let lp = |k: &str| {
        amm.get("lp_token")
            .and_then(|t| t.get(k))
            .and_then(Value::as_str)
    };
    AmmSummary {
        asset1: format_asset(amm.get("amount")),
        asset2: format_asset(amm.get("amount2")),
        lp_token: format!(
            "{} {}",
            lp("value").unwrap_or("0"),
            lp("currency").unwrap_or("?")
        ),
        trading_fee: u16::try_from(amm.get("trading_fee").and_then(Value::as_u64).unwrap_or(0))
            .unwrap_or(u16::MAX),
        pool1: format_amount(amm.get("amount")),
        pool2: format_amount(amm.get("amount2")),
    }
}

/// The pool's LP token `(currency, issuer = AMM account)` — `LPTokenIn` for AMMWithdraw.
/// rippled `amm_info` names it `lp_token`; `LPToken` (ledger-object casing) is accepted too.
pub(crate) fn parse_amm_lp_token(value: &Value) -> Option<(String, String)> {
    let amm = value.get("result")?.get("amm")?;
    let lp = amm.get("lp_token").or_else(|| amm.get("LPToken"))?;
    let field = |k: &str| lp.get(k).and_then(Value::as_str).map(str::to_string);
    Some((field("currency")?, field("issuer")?))
}

/// Consume the RPC `Value` and move `tx`/`meta` into `ArcValue` (no deep clone).
pub(crate) fn parse_account_tx_page(mut value: Value, watch_address: &str) -> AccountTxPage {
    let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) else {
        return AccountTxPage {
            rows: vec![],
            marker: None,
        };
    };
    let marker = result.remove("marker");
    let txns = match result.remove("transactions") {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };

    let rows: Vec<TxRow> = txns
        .into_iter()
        .map(|mut entry| {
            let hash_outer = entry
                .get("hash")
                .and_then(Value::as_str)
                .map(str::to_string);
            let ledger_outer = entry.get("ledger_index").and_then(Value::as_u64);

            let tx = entry
                .as_object_mut()
                .and_then(|o| o.remove("tx").or_else(|| o.remove("tx_json")))
                .unwrap_or(Value::Null);
            let meta = entry
                .as_object_mut()
                .and_then(|o| o.remove("meta"))
                .unwrap_or(Value::Null);

            let account = tx.get("Account").and_then(Value::as_str).unwrap_or("");
            let destination = tx.get("Destination").and_then(Value::as_str);
            let direction = if account.eq_ignore_ascii_case(watch_address) {
                if destination.is_some_and(|d| d.eq_ignore_ascii_case(watch_address)) {
                    "·"
                } else {
                    "▼"
                }
            } else if destination.is_some_and(|d| d.eq_ignore_ascii_case(watch_address)) {
                "▲"
            } else {
                "·"
            }
            .to_string();

            let hash = hash_outer
                .or_else(|| tx.get("hash").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| "-".into());
            let ledger_index = ledger_outer
                .or_else(|| tx.get("ledger_index").and_then(Value::as_u64))
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0);

            TxRow {
                hash,
                tx_type: tx
                    .get("TransactionType")
                    .and_then(Value::as_str)
                    .unwrap_or("-")
                    .to_string(),
                ledger_index,
                result: meta
                    .get("TransactionResult")
                    .and_then(Value::as_str)
                    .unwrap_or("-")
                    .to_string(),
                direction,
                tx_json: ArcValue::new(tx),
                meta_json: ArcValue::new(meta),
            }
        })
        .collect();

    AccountTxPage { rows, marker }
}

pub(crate) fn parse_book_offers_value(value: &Value) -> Vec<OfferRow> {
    let offers = value
        .get("result")
        .and_then(|v| v.get("offers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    offers
        .into_iter()
        .map(|offer| {
            let quality = offer
                .get("quality")
                .and_then(Value::as_str)
                .unwrap_or("-")
                .to_string();
            let is_drops = |side: &str| offer.get(side).is_some_and(Value::is_string);
            // quality = TakerPays/TakerGets in raw units (XRP in drops); an XRP book's price
            // is IOU per XRP whichever side the offer sells (as `book_offer_best_price`).
            let price = match quality.parse::<f64>() {
                Ok(q) if q.is_finite() && q > 0.0 => {
                    let scaled = match (is_drops("TakerGets"), is_drops("TakerPays")) {
                        (true, false) => q * 1_000_000.0,
                        (false, true) => 1_000_000.0 / q,
                        _ => q,
                    };
                    if scaled.is_finite() {
                        format!("{scaled:.6}")
                    } else {
                        "-".to_string()
                    }
                }
                _ => "-".to_string(),
            };
            OfferRow {
                quality,
                price,
                taker_gets: format_amount(offer.get("TakerGets")),
                taker_pays: format_amount(offer.get("TakerPays")),
                raw_json: ArcValue::new(offer),
            }
        })
        .collect()
}

/// `account_offers` → rows (lowercase `seq`/`taker_gets`/`taker_pays`); entries without a u32 `seq` are skipped.
pub(crate) fn parse_account_offers_value(value: &Value) -> Vec<AccountOfferRow> {
    value
        .get("result")
        .and_then(|v| v.get("offers"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|offer| {
            let seq = u32::try_from(offer.get("seq")?.as_u64()?).ok()?;
            Some(AccountOfferRow {
                seq,
                taker_gets: format_amount(offer.get("taker_gets")),
                taker_pays: format_amount(offer.get("taker_pays")),
            })
        })
        .collect()
}

/// `account_objects` (type `escrow`) → rows. `offer_sequence` comes from the object's `Sequence`
/// when the node includes it; otherwise the caller resolves it from `PreviousTxnID`.
pub(crate) fn parse_account_escrows_value(value: &Value) -> Vec<EscrowRow> {
    let u32_field = |o: &Value, k: &str| {
        o.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let str_field = |o: &Value, k: &str| {
        o.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    value
        .get("result")
        .and_then(|r| r.get("account_objects"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| o.get("LedgerEntryType").and_then(Value::as_str) == Some("Escrow"))
        .map(|o| EscrowRow {
            owner: str_field(o, "Account"),
            destination: str_field(o, "Destination"),
            amount: format_amount(o.get("Amount")),
            finish_after: u32_field(o, "FinishAfter"),
            cancel_after: u32_field(o, "CancelAfter"),
            has_condition: o.get("Condition").is_some(),
            offer_sequence: u32_field(o, "Sequence"),
            previous_txn_id: str_field(o, "PreviousTxnID"),
        })
        .collect()
}

/// `tx` response → the sequence an Escrow is addressed by: `Sequence`, or `TicketSequence` when
/// the EscrowCreate used a ticket (`Sequence` 0). API v2 nests fields under `tx_json`.
pub(crate) fn escrow_offer_sequence_from_tx(value: &Value) -> Option<u32> {
    let result = value.get("result")?;
    let tx = result.get("tx_json").unwrap_or(result);
    let field = |k: &str| {
        tx.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    match field("Sequence") {
        Some(seq) if seq != 0 => Some(seq),
        _ => field("TicketSequence"),
    }
}

pub(crate) fn is_not_found_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("actnotfound")
        || lower.contains("actmalformed")
        || lower.contains("entrynotfound")
        || lower.contains("lgrnotfound")
        || lower.contains("object not found")
        || lower.contains("bad issuer")
        || lower.contains("account not found")
}

/// HTTP/RPC rate-limit / overload signals (case-insensitive).
pub(crate) fn is_rate_limited_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("rate limited")
        || lower.contains("too many requests")
        || lower.contains("http 429")
        || lower.contains("status 429")
        || lower.contains("(429)")
}

/// Transient XRPL server-side errors: the node is starting up, lagging behind
/// the network, or overloaded. Retrying (possibly against another node in a
/// cluster) can succeed, so these should not fail the request immediately.
pub(crate) fn is_transient_xrpl_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "insufficientnetworkmode",
        "nonetwork",
        "noclosed",
        "nocurrent",
        "toobusy",
        "failedtoforward",
        "amendmentblocked",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

/// An error reply from the node (`result.error`). Its own type, so callers tell it from a
/// transport failure (timeout, HTTP 429, bad JSON) by type rather than by parsing the message,
/// and so the node's stable `error` token is classified as well as the free-text message: the
/// message of `tooBusy` or `entryNotFound` does not contain the token.
///
/// Displays as `[XRPL-<kind>] <message>`; `kind` is `NOT_FOUND` or the numeric `error_code`.
#[derive(Debug)]
pub(crate) struct NodeError {
    token: String,
    kind: String,
    message: String,
}

impl NodeError {
    pub(crate) fn new(token: &str, code: u64, message: String) -> Self {
        let kind = if is_not_found_error(token) {
            "NOT_FOUND".to_string()
        } else {
            code.to_string()
        };
        Self {
            token: token.to_string(),
            kind,
            message,
        }
    }

    /// Account / object / ledger not found (see [`is_not_found_error`]).
    pub(crate) fn is_not_found(&self) -> bool {
        is_not_found_error(&self.token) || is_not_found_error(&self.message)
    }

    /// The node is starting up, lagging or overloaded (see [`is_transient_xrpl_error`]).
    pub(crate) fn is_transient(&self) -> bool {
        is_transient_xrpl_error(&self.token) || is_transient_xrpl_error(&self.message)
    }
}

impl std::fmt::Display for NodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[XRPL-{}] {}", self.kind, self.message)
    }
}

impl std::error::Error for NodeError {}

/// The node's own error reply behind `e`, if that is what it is (not a transport failure).
pub(crate) fn node_error(e: &color_eyre::Report) -> Option<&NodeError> {
    e.downcast_ref()
}

/// `e` is the node saying the account, object or ledger does not exist.
pub(crate) fn is_not_found(e: &color_eyre::Report) -> bool {
    node_error(e).is_some_and(NodeError::is_not_found)
}

/// `e` is the node saying the account is not activated (`actNotFound`). Narrower than
/// [`is_not_found`]: a missing ledger or malformed address is an error, not an unfunded account.
pub(crate) fn is_account_not_found(e: &color_eyre::Report) -> bool {
    node_error(e).is_some_and(|n| n.token == "actNotFound")
}

/// Best XRP-quoted price (IOU per 1 XRP) from the first `book_offers` entry. `quality` is
/// TakerPays/TakerGets: the ask book (taker gets XRP drops, pays IOU) is IOU/drop → ×1e6; the
/// bid book (taker gets IOU, pays XRP drops) is drops/IOU, so `invert` gives IOU per XRP =
/// 1e6/quality.
pub(crate) fn book_offer_best_price(value: &Value, invert: bool) -> Option<f64> {
    let offers = value
        .get("result")
        .and_then(|v| v.get("offers"))
        .and_then(Value::as_array)?;
    let first = offers.first()?;
    let quality = first
        .get("quality")
        .and_then(|v| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        .or_else(|| first.get("quality").and_then(Value::as_f64))?;
    if !quality.is_finite() || quality <= 0.0 {
        return None;
    }
    let price = if invert {
        1_000_000.0 / quality
    } else {
        quality * 1_000_000.0
    };
    price.is_finite().then_some(price)
}

/// `mpt_issuance_id` when the node supplies it, else Sequence (u32 BE) ‖ Issuer AccountID.
fn mpt_issuance_id(issuance: &Value) -> Option<String> {
    if let Some(id) = issuance.get("mpt_issuance_id").and_then(Value::as_str) {
        return Some(id.to_string());
    }
    let seq = u32::try_from(issuance.get("Sequence")?.as_u64()?).ok()?;
    let account =
        xrpl::core::addresscodec::decode_classic_address(issuance.get("Issuer")?.as_str()?).ok()?;
    let mut id = seq.to_be_bytes().to_vec();
    id.extend(account);
    Some(hex::encode_upper(id))
}

pub(crate) fn book_currency(currency: &str, issuer: Option<&str>) -> Value {
    if currency.eq_ignore_ascii_case("XRP") {
        json!({ "currency": "XRP" })
    } else {
        json!({
            // Same normalisation as Amount specs (`usd` → `USD`); a padded code stays raw so
            // the node refuses it instead of it silently becoming a different currency.
            "currency": if currency.trim() == currency {
                super::util::iou_currency_from_input(currency)
            } else {
                currency.to_string()
            },
            "issuer": issuer.unwrap_or("")
        })
    }
}

pub(crate) fn parse_account_objects_value(value: &Value) -> Vec<LedgerObjectRow> {
    let Some(arr) = value
        .get("result")
        .and_then(|r| r.get("account_objects"))
        .and_then(Value::as_array)
    else {
        return vec![];
    };
    arr.iter().filter_map(parse_one_ledger_object_row).collect()
}

fn parse_one_ledger_object_row(ledger_object_json: &Value) -> Option<LedgerObjectRow> {
    let ledger_type = ledger_object_json
        .get("LedgerEntryType")?
        .as_str()?
        .to_string();
    let index = ledger_object_json
        .get("index")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            ledger_object_json
                .get("hash")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let detail = summarize_ledger_object(ledger_object_json);
    Some(LedgerObjectRow {
        ledger_type,
        index,
        detail,
        raw_json: ArcValue::new(ledger_object_json.clone()),
    })
}

fn summarize_ledger_object(ledger_object_json: &Value) -> String {
    let ledger_entry_type = json_str(ledger_object_json, &["LedgerEntryType"]);
    let destination = json_str(ledger_object_json, &["Destination"]);
    match ledger_entry_type {
        "Check" => {
            let amt = format_amount(ledger_object_json.get("SendMax"));
            if destination.is_empty() {
                format!("Check · {amt}")
            } else {
                format!("→ {destination} · {amt}")
            }
        }
        "Ticket" => format!("seq {}", json_u32(ledger_object_json, &["TicketSequence"])),
        "MPToken" => format!(
            "MPT · {} · {}",
            json_str(ledger_object_json, &["MPTokenIssuanceID"]),
            json_str(ledger_object_json, &["MPTAmount"]).max("0") // absent = 0
        ),
        "MPTokenIssuance" => format!(
            "MPT · {} · {}",
            mpt_issuance_id(ledger_object_json).unwrap_or_default(),
            json_str(ledger_object_json, &["OutstandingAmount"]).max("0") // absent = 0
        ),
        "PayChannel" => {
            let amt = format_amount(ledger_object_json.get("Amount"));
            if destination.is_empty() {
                format!("PayChan · {amt}")
            } else {
                format!("→ {destination} · {amt}")
            }
        }
        "Escrow" => {
            let amt = format_amount(ledger_object_json.get("Amount"));
            if destination.is_empty() {
                format!("Escrow · {amt}")
            } else {
                format!("→ {destination} · {amt}")
            }
        }
        "DepositPreauth" => {
            let authorized_account = json_str(ledger_object_json, &["Authorize"]);
            format!("auth {authorized_account}")
        }
        "SignerList" => format!("quorum {}", json_u32(ledger_object_json, &["SignerQuorum"])),
        _ => {
            let raw_json = ledger_object_json.to_string();
            let truncated_json = raw_json.chars().take(88).collect::<String>();
            if raw_json.chars().nth(88).is_some() {
                format!("{truncated_json}…")
            } else {
                truncated_json
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// TC-180: control chars stripped from submit error and hash
    /// Remote text in CLI-visible errors/hashes carries no terminal control characters.
    #[test]
    fn submit_response_strings_are_stripped_of_control_chars() {
        let failed = json!({"result": {
            "engine_result": "tec\u{1b}[2JFAIL",
            "engine_result_message": "bad\u{1b}]52;c;AAAA\u{7}msg"
        }});
        let err = parse_submit_success(&failed).unwrap_err().to_string();
        assert!(!err.chars().any(char::is_control), "{err:?}");
        let ok = json!({"result": {
            "engine_result": "tesSUCCESS",
            "tx_json": {"hash": "AB\u{1b}[31mCD"}
        }});
        let summary = parse_submit_success(&ok).unwrap();
        assert_eq!(summary.hash, "AB[31mCD");
    }

    /// TC-013/TC-074: account_nfts — result wrapper maps to rows (id/taxon/serial/fee/URI decode);
    /// NFTOKEN_FLAG_MUTABLE in Flags sets is_mutable (dNFT).
    #[test]
    fn parse_account_nfts() {
        let v = json!({
            "result": {
                "account_nfts": [
                    {
                        "NFTokenID": "000B013ADCD5",
                        "NFTokenTaxon": 7,
                        "nft_serial": 3,
                        "TransferFee": 100,
                        "URI": "48656C6C6F"
                    },
                    {
                        "NFTokenID": "abc",
                        "NFTokenTaxon": 0,
                        "nft_serial": 0,
                        "TransferFee": 0,
                        "URI": "",
                        "Flags": 16
                    }
                ]
            }
        });
        let rows = parse_account_nfts_value(&v);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].nft_id, "000B013ADCD5");
        assert_eq!(rows[0].taxon, 7);
        assert_eq!(rows[0].serial, 3);
        assert_eq!(rows[0].transfer_fee, 100);
        assert_eq!(rows[0].uri, "Hello");
        assert!(!rows[0].is_mutable);
        assert!(rows[1].is_mutable);
    }

    /// TC-014: account_lines response → TrustLineRow vec
    #[test]
    fn parse_account_lines_maps_lines_to_trust_rows() {
        let v = json!({
            "result": {
                "lines": [{
                    "currency": "USD",
                    "account": "rIssuer1",
                    "balance": "10",
                    "limit": "1000"
                }]
            }
        });
        let rows = parse_account_lines_value(&v);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].currency, "USD");
        assert_eq!(rows[0].account, "rIssuer1");
        assert_eq!(rows[0].balance, "10");
        assert_eq!(rows[0].limit, "1000");
    }

    /// `amm_info` parses assets, pools, LP token and fee; the LP token reads currency and issuer.
    ///
    /// TC-015: real rippled `amm_info` shape (snake_case, assets implied by the amounts).
    ///
    /// TC-224: LP token identity for AMMWithdraw from `amm_info` (`lp_token`, or `LPToken`).
    #[test]
    fn parse_amm_info_contract() {
        // info extracts assets pools lp token and fee
        let v = json!({
            "result": {
                "amm": {
                    "lp_token": {"value": "42", "currency": "03", "issuer": "rAMM"},
                    "trading_fee": 12,
                    "amount": "2000000",
                    "amount2": {"currency": "USD", "value": "3", "issuer": "rIssuer2"}
                }
            }
        });
        let s = parse_amm_info_value(&v);
        assert_eq!(s.asset1, "XRP");
        assert_eq!(s.asset2, "USD");
        assert_eq!(s.lp_token, "42 03");
        assert_eq!(s.trading_fee, 12);
        assert_eq!(s.pool1, "2.000000");
        assert_eq!(s.pool2, "3 USD");

        // lp token reads currency and issuer
        let lp = json!({"currency": "03AB", "issuer": "rAMM", "value": "10"});
        for key in ["lp_token", "LPToken"] {
            let v = json!({"result": {"amm": {key: lp.clone()}}});
            assert_eq!(
                parse_amm_lp_token(&v),
                Some(("03AB".to_string(), "rAMM".to_string())),
                "{key}"
            );
        }
        assert_eq!(parse_amm_lp_token(&json!({"result": {"amm": {}}})), None);
    }

    /// `account_tx` pages: rows and direction, and the paging marker (also on a page with no rows).
    ///
    /// TC-016
    ///
    /// TC-104: account_tx marker survives parsing for next-page requests
    #[test]
    fn parse_account_tx_contract() {
        // parse account tx maps transactions and classifies direction
        let v = json!({
            "result": {
                "transactions": [
                    {
                        "tx": {
                            "TransactionType": "Payment",
                            "hash": "ABC123",
                            "ledger_index": 55,
                            "Account": "rWatch",
                            "Destination": "rDest"
                        },
                        "meta": {"TransactionResult": "tesSUCCESS"},
                        "validated": true
                    },
                    {
                        "tx": {
                            "TransactionType": "Payment",
                            "hash": "DEF456",
                            "ledger_index": 56,
                            "Account": "rSrc",
                            "Destination": "rWatch"
                        },
                        "meta": {"TransactionResult": "tesSUCCESS"},
                        "validated": true
                    },
                    {
                        "tx": {
                            "TransactionType": "OfferCreate",
                            "hash": "GHI789",
                            "ledger_index": 57,
                            "Account": "rOther"
                        },
                        "meta": {"TransactionResult": "tesSUCCESS"},
                        "validated": true
                    }
                ]
            }
        });
        let rows = parse_account_tx_page(v, "rWatch").rows;
        assert_eq!(rows[0].ledger_index, 55);
        assert_eq!(rows[1].ledger_index, 56);
        assert_eq!(rows[2].ledger_index, 57);

        // API v2: hash/ledger_index outside, body under tx_json
        let v2 = parse_account_tx_page(
            json!({"result": {"transactions": [{
                "hash": "V2HASH",
                "ledger_index": 99,
                "tx_json": {"TransactionType": "Payment", "Account": "rSrc", "Destination": "rWatch"},
                "meta": {"TransactionResult": "tesSUCCESS"}
            }]}}),
            "rWatch",
        )
        .rows;
        assert_eq!(v2[0].hash, "V2HASH");
        assert_eq!(v2[0].ledger_index, 99);
        assert_eq!(v2[0].tx_type, "Payment");
        assert_eq!(v2[0].direction, "▲");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].hash, "ABC123");
        assert_eq!(rows[0].tx_type, "Payment");
        assert_eq!(rows[0].direction, "▼");
        assert_eq!(rows[1].hash, "DEF456");
        assert_eq!(rows[1].direction, "▲");
        assert_eq!(rows[2].hash, "GHI789");
        assert_eq!(rows[2].direction, "·");

        // parse account tx page preserves marker for next request
        let page = parse_account_tx_page(
            json!({
                "result": {
                    "transactions": [],
                    "marker": {"ledger": 55, "seq": 2}
                }
            }),
            "rWatch",
        );
        assert_eq!(page.rows.len(), 0);
        assert_eq!(page.marker, Some(json!({"ledger": 55, "seq": 2})));
    }

    /// TC-017, TC-140: numeric quality maps to price; a non-numeric quality
    /// entry mixed into the book renders price as "-" while numeric entries
    /// still parse.
    #[test]
    fn parse_book_offers_maps_offers_to_rows() {
        let v = json!({
            "result": {
                "offers": [
                    {
                        "quality": "0.5",
                        "TakerGets": "1000000",
                        "TakerPays": {"currency": "USD", "value": "2", "issuer": "rI"}
                    },
                    { "quality": "0.5", "TakerGets": "1000000" },
                    {
                        "quality": "2000000",
                        "TakerGets": {"currency": "USD", "value": "1", "issuer": "rI"},
                        "TakerPays": "2000000"
                    },
                    {
                        "quality": "0.5",
                        "TakerGets": {"currency": "USD", "value": "2", "issuer": "rI"},
                        "TakerPays": {"currency": "EUR", "value": "1", "issuer": "rI"}
                    },
                    { "quality": "oops" },
                    { "quality": "0" },
                    { "quality": "NaN" },
                    { "quality": "inf" },
                    { "quality": "-1" }
                ]
            }
        });
        let rows = parse_book_offers_value(&v);
        assert_eq!(rows.len(), 9);
        assert_eq!(rows[0].quality, "0.5");
        assert_eq!(rows[0].price, "500000.000000");
        assert_eq!(rows[0].taker_gets, "1.000000");
        assert_eq!(rows[0].taker_pays, "2 USD");
        assert_eq!(rows[1].price, "500000.000000");
        // Gets IOU, pays drops: drops/IOU, inverted to IOU per XRP like the other side.
        assert_eq!(rows[2].price, "0.500000");
        // IOU/IOU: no drops scaling.
        assert_eq!(rows[3].price, "0.500000");
        assert_eq!(rows[4].quality, "oops");
        assert_eq!(rows[4].price, "-");
        for row in &rows[5..9] {
            assert_eq!(row.price, "-", "quality={}", row.quality);
        }
    }

    /// TC-218: escrow rows keep owner/destination/times/condition; `Sequence` is used when present.
    /// The creating tx yields `Sequence`, or `TicketSequence` when Sequence is 0 (v1 and v2 shapes).
    #[test]
    fn parse_account_escrows_and_offer_sequence() {
        let v = json!({"result": {"account_objects": [
            {"LedgerEntryType": "Escrow", "Account": "rOwner", "Destination": "rDest",
             "Amount": "1500000", "FinishAfter": 800, "CancelAfter": 900,
             "PreviousTxnID": "AB", "Sequence": 7},
            {"LedgerEntryType": "Escrow", "Account": "rOwner", "Destination": "rDest",
             "Amount": "1", "Condition": "A0", "PreviousTxnID": "CD"},
            {"LedgerEntryType": "Check", "Account": "rOwner"}
        ]}});
        let rows = parse_account_escrows_value(&v);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (
                rows[0].finish_after,
                rows[0].cancel_after,
                rows[0].offer_sequence
            ),
            (Some(800), Some(900), Some(7))
        );
        assert_eq!(rows[0].amount, "1.500000");
        assert!(!rows[0].has_condition && rows[1].has_condition);
        assert_eq!(
            (rows[1].offer_sequence, rows[1].previous_txn_id.as_str()),
            (None, "CD")
        );

        let v1 = json!({"result": {"Sequence": 12}});
        let v2 = json!({"result": {"tx_json": {"Sequence": 0, "TicketSequence": 30}}});
        assert_eq!(escrow_offer_sequence_from_tx(&v1), Some(12));
        assert_eq!(escrow_offer_sequence_from_tx(&v2), Some(30));
        assert_eq!(escrow_offer_sequence_from_tx(&json!({"result": {}})), None);
    }

    /// TC-183: account_offers rows use lowercase keys; entries without a u32 `seq` are skipped.
    #[test]
    fn parse_account_offers_maps_seq_and_amounts() {
        let v = json!({
            "result": {
                "offers": [
                    {
                        "seq": 6577664,
                        "taker_gets": "33687728098",
                        "taker_pays": {"currency": "EUR", "issuer": "rI", "value": "1.5"}
                    },
                    { "taker_gets": "1", "taker_pays": "1" },
                    { "seq": 99999999999u64, "taker_gets": "1", "taker_pays": "1" }
                ]
            }
        });
        let rows = parse_account_offers_value(&v);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].seq, 6577664);
        assert_eq!(rows[0].taker_pays, "1.5 EUR");
        assert_eq!(rows[0].taker_gets, "33687.728098");
    }

    /// TC-137: book_offer_best_price — string quality is not inverted,
    /// invert=true (bid book: drops per IOU) returns IOU per XRP = 1e6/quality, non-numeric quality falls back to None,
    /// and missing/empty offers yield None.
    #[test]
    fn book_offer_best_price_branches() {
        let book = |quality: Value| {
            json!({
                "result": { "offers": [{ "quality": quality }] }
            })
        };
        assert_eq!(
            book_offer_best_price(&book(json!("0.5")), false),
            Some(500_000.0)
        );
        assert_eq!(
            book_offer_best_price(&book(json!("0.5")), true),
            Some(2_000_000.0)
        );
        assert_eq!(book_offer_best_price(&book(json!("abc")), false), None);
        for bad in ["0", "NaN", "inf", "-1"] {
            assert_eq!(
                book_offer_best_price(&book(json!(bad)), false),
                None,
                "{bad}"
            );
            assert_eq!(
                book_offer_best_price(&book(json!(bad)), true),
                None,
                "{bad}"
            );
        }
        assert_eq!(book_offer_best_price(&json!({ "result": {} }), false), None);
        assert_eq!(
            book_offer_best_price(&json!({ "result": { "offers": [] } }), false),
            None
        );
    }

    /// TC-018
    #[test]
    fn parse_server_info_and_fee_extracts_metrics() {
        let si = json!({
            "result": {
                "info": {
                    "validated_ledger": {"seq": 80000000},
                    "hostid": "test-host",
                    "build_version": "2.5.0"
                }
            }
        });
        let sum = parse_server_info_value(&si);
        assert_eq!(sum.ledger_index, 80000000);
        assert_eq!(sum.hostid, "test-host");
        assert_eq!(sum.build_version, "2.5.0");
        assert_eq!(sum.validation_quorum, None);

        let si_vl = json!({
            "result": {
                "info": {
                    "validated_ledger": {"seq": 1},
                    "hostid": "v",
                    "validation_quorum": 28,
                    "validator_list": {
                        "count": 35,
                        "status": "active",
                        "expiration": "01012026000000+00:00"
                    }
                }
            }
        });
        let with_vl = parse_server_info_value(&si_vl);
        assert_eq!(with_vl.validation_quorum, Some(28));
        assert!(with_vl.build_version.is_empty());
        let vl = with_vl.validator_list.as_ref().expect("validator_list");
        assert_eq!(vl.count, 35);
        assert_eq!(vl.status, "active");

        let fee = json!({"result": {"drops": {"open_ledger_fee": 15}}});
        let fs = parse_fee_value(&fee);
        assert_eq!(fs.open_ledger_fee_drops, 15);
    }

    /// `book_currency` maps XRP, issued 3-letter codes and long symbols.
    ///
    /// TC-001-003: `book_currency` — XRP uppercase/case-insensitive vs issued with issuer
    ///
    /// TC-368: CLI book / AMM assets accept a symbol like the TUI config does — `RLUSD`
    /// goes on the wire as its 160-bit code; 3-letter and 40-hex codes pass unchanged, and
    /// input that is not plain alphanumeric is never encoded into a lookalike code.
    #[test]
    fn book_currency_encoding() {
        // xrp and issued
        let cases = [
            ("XRP", None, "XRP", None),
            ("xrp", Some("rIssuer"), "XRP", None),
            ("USD", Some("rIssuer"), "USD", Some("rIssuer")),
        ];
        for (currency, issuer, want_currency, want_issuer) in cases {
            let v = book_currency(currency, issuer);
            assert_eq!(v["currency"], want_currency);
            assert_eq!(v.get("issuer").and_then(Value::as_str), want_issuer);
        }

        // encodes long symbols
        let rlusd = "524C555344000000000000000000000000000000";
        assert_eq!(book_currency("RLUSD", Some("rI"))["currency"], rlusd);
        assert_eq!(book_currency(rlusd, Some("rI"))["currency"], rlusd);
        assert_eq!(book_currency("USD", Some("rI"))["currency"], "USD");
        assert_eq!(book_currency("xrp", None), json!({ "currency": "XRP" }));
        assert_eq!(book_currency("usd", Some("rI"))["currency"], "USD");
        for raw in ["USD ", "US D", "RL-USD", "USD\u{a0}"] {
            assert_eq!(book_currency(raw, Some("rI"))["currency"], raw, "{raw:?}");
        }
    }

    /// Rate-limit, transient node-state and not-found messages are classified from their text.
    #[test]
    fn rpc_error_classification_matches_known_signals() {
        // rate limited error matches common signals
        assert!(is_rate_limited_error("Rate limited"));
        assert!(is_rate_limited_error("HTTP 429 from upstream"));
        assert!(is_rate_limited_error("Error: Too Many Requests"));
        assert!(!is_rate_limited_error("timeout"));
        assert!(!is_rate_limited_error("actNotFound"));

        // transient xrpl error matches node state signals
        assert!(is_transient_xrpl_error("[XRPL-17] InsufficientNetworkMode"));
        assert!(is_transient_xrpl_error("[XRPL-18] noNetwork"));
        assert!(is_transient_xrpl_error("noClosed"));
        assert!(is_transient_xrpl_error("noCurrent"));
        assert!(is_transient_xrpl_error("tooBusy"));
        assert!(is_transient_xrpl_error("failedToForward"));
        assert!(!is_transient_xrpl_error("[XRPL-19] actNotFound"));
        assert!(!is_transient_xrpl_error("[XRPL-5] malformedRequest"));
        assert!(!is_transient_xrpl_error("timeout"));

        // not found error matches skill substrings
        assert!(is_not_found_error("actNotFound"));
        assert!(is_not_found_error("entryNotFound"));
        assert!(is_not_found_error("lgrNotFound"));
        assert!(is_not_found_error("Object not found"));
        assert!(is_not_found_error("Account not found."));
        assert!(!is_not_found_error("tecUNFUNDED_PAYMENT"));
    }

    /// A submit reply counts as accepted only with tesSUCCESS (or terQUEUED, reported as queued)
    /// and a hash.
    ///
    /// TC-353: terQUEUED is queued success
    /// `terQUEUED` is provisional success: reported queued with the hash; other `ter*` still fail.
    ///
    /// TC-069
    #[test]
    fn parse_submit_success_contract() {
        // treats terqueued as queued
        let submit =
            |code: &str| json!({"result": {"engine_result": code, "tx_json": {"hash": "H1"}}});
        let queued = parse_submit_success(&submit("terQUEUED")).expect("queued is accepted");
        assert_eq!((queued.hash.as_str(), queued.queued), ("H1", true));
        assert!(!parse_submit_success(&submit("tesSUCCESS")).unwrap().queued);
        assert!(parse_submit_success(&submit("terPRE_SEQ")).is_err());

        // requires tes success and hash
        let value = json!({
            "result": {
                "engine_result": "tesSUCCESS",
                "tx_json": {"hash": "ABC123"}
            }
        });
        let summary = parse_submit_success(&value).expect("submit should parse");
        assert_eq!(summary.hash, "ABC123");

        let failed = json!({
            "result": {
                "engine_result": "tecNO_DST_INSUF_XRP",
                "engine_result_message": "Destination does not exist."
            }
        });
        let err = parse_submit_success(&failed).expect_err("tec must fail");
        assert!(format!("{err}").contains("tecNO_DST_INSUF_XRP"));

        for no_hash in [
            json!({"result": {"engine_result": "tesSUCCESS", "tx_json": {}}}),
            json!({"result": {"engine_result": "tesSUCCESS", "tx_json": {"hash": ""}}}),
            json!({"result": {"engine_result": "tesSUCCESS"}}),
        ] {
            let err = parse_submit_success(&no_hash).expect_err("tesSUCCESS without hash");
            assert!(
                format!("{err}").contains("missing transaction hash"),
                "{err}"
            );
        }
    }

    /// `parse_simulate_result` tolerates absent meta, fills LastLedgerSequence and sanitizes result
    /// strings.
    ///
    /// `parse_simulate_result`: parses tx_json/engine result with meta present,
    /// still parses when a non-TEC result omits meta, and errors when tx_json
    /// is missing.
    ///
    /// TC-200: rippled 3.x `simulate` omits `LastLedgerSequence` (testnet 3.4.1) → filled from
    /// `ledger_index` + window so every sign path gets one; a server-provided value is kept.
    ///
    /// TC-208: simulate engine_result(_message) control chars stripped
    /// Node-supplied simulate result strings are stripped of control chars at parse time.
    #[test]
    fn parse_simulate_result_contract() {
        // meta absent ok and missing tx json err
        let value = json!({
            "result": {
                "tx_json": {
                    "Account": "rf1BiGeXwwQoi8Z2ueFYTEXSwuJYfV2Jpn",
                    "Fee": "10",
                    "Sequence": 360,
                    "TransactionType": "Payment"
                },
                "engine_result": "tesSUCCESS",
                "engine_result_message": "The simulated transaction would have been applied.",
                "ledger_index": 3,
                "meta": { "TransactionResult": "tesSUCCESS" }
            }
        });
        let sim = parse_simulate_result(&value).expect("simulate should parse");
        assert_eq!(sim.engine_result, "tesSUCCESS");
        assert_eq!(sim.ledger_index, 3);
        assert_eq!(
            sim.meta.as_ref().and_then(|m| m.get("TransactionResult")),
            Some(&json!("tesSUCCESS"))
        );
        assert_eq!(sim.tx_json["Fee"], "10");
        assert_eq!(sim.tx_json["Sequence"], 360);

        // Non-TEC failures omit meta per XRPL spec
        let no_meta = json!({
            "result": {
                "tx_json": { "Account": "rTest" },
                "engine_result": "terNO_LINE",
                "engine_result_message": "No such line.",
                "ledger_index": 5
            }
        });
        let sim = parse_simulate_result(&no_meta).expect("ter result should still parse");
        assert_eq!(sim.engine_result, "terNO_LINE");
        assert_eq!(sim.ledger_index, 5);
        assert!(sim.meta.is_none());

        let missing = json!({"result": {"engine_result": "tesSUCCESS"}});
        let err = parse_simulate_result(&missing).expect_err("missing tx_json should fail");
        assert!(format!("{err}").contains("tx_json"));

        // fills missing last ledger sequence
        let live_shape = json!({"result": {
            "applied": false,
            "engine_result": "tesSUCCESS",
            "ledger_index": 21_430_162,
            "tx_json": {"Fee": "10", "Sequence": 21_430_113, "TransactionType": "OfferCancel"}
        }});
        let sim = parse_simulate_result(&live_shape).expect("simulate should parse");
        let fill = crate::signing::sequence_fee_ledger_from_simulate(&sim.tx_json)
            .expect("signing inputs present");
        assert_eq!(
            fill,
            crate::signing::SimulatedFill {
                sequence: 21_430_113,
                fee_drops: 10,
                last_ledger_sequence: 21_430_162 + 20
            }
        );

        let mut server_filled = live_shape;
        server_filled["result"]["tx_json"]["LastLedgerSequence"] = json!(21_430_170);
        let sim = parse_simulate_result(&server_filled).expect("simulate should parse");
        assert_eq!(sim.tx_json["LastLedgerSequence"], 21_430_170);

        // sanitizes result strings
        let v = json!({"result": {
            "engine_result": "tec\u{1b}[2J",
            "engine_result_message": "bad\u{1b}]52;c;eA==\u{7}",
            "ledger_index": 10,
            "tx_json": {"Sequence": 1, "Fee": "10", "Memo": "keep\u{1b}raw"}
        }});
        let sim = parse_simulate_result(&v).expect("simulate should parse");
        assert_eq!(sim.engine_result, "tec[2J");
        assert_eq!(sim.engine_result_message, "bad]52;c;eA==");
        assert_eq!(sim.tx_json["Memo"], "keep\u{1b}raw");
    }

    /// TC-204: simulate Sequence / LastLedgerSequence bound to request
    /// Simulate Sequence must equal the requested one and LastLedgerSequence must sit
    /// in (ledger_index, ledger_index + MAX_LLS_WINDOW].
    #[test]
    fn check_simulate_bound_to_request_rejects_foreign_sequence_and_far_lls() {
        let sim = |seq: u64, lls: Option<u64>, ledger: u64| {
            let mut tx = json!({"Sequence": seq, "Fee": "10"});
            if let Some(l) = lls {
                tx["LastLedgerSequence"] = json!(l);
            }
            parse_simulate_result(&json!({"result": {
                "engine_result": "tesSUCCESS", "ledger_index": ledger, "tx_json": tx
            }}))
            .expect("parse")
        };
        let req = json!({"Sequence": 7});
        assert!(check_simulate_bound_to_request(&req, &sim(7, None, 100)).is_ok());
        assert!(
            check_simulate_bound_to_request(&req, &sim(7, Some(100 + MAX_LLS_WINDOW), 100)).is_ok()
        );
        let e = check_simulate_bound_to_request(&req, &sim(8, None, 100)).unwrap_err();
        assert!(e.contains("Sequence"), "{e}");
        let e =
            check_simulate_bound_to_request(&req, &sim(7, Some(u32::MAX as u64), 100)).unwrap_err();
        assert!(e.contains("LastLedgerSequence"), "{e}");
        assert!(check_simulate_bound_to_request(&req, &sim(7, Some(100), 100)).is_err());
        assert!(check_simulate_bound_to_request(&req, &sim(7, Some(50), 0)).is_err());
    }

    /// TC-071, TC-072: empty account_objects yields no rows; mixed ledger
    /// entry types map to rows with type/index/detail.
    #[test]
    fn parse_account_objects_mixed_types() {
        let empty = json!({ "result": { "account_objects": [] } });
        assert!(parse_account_objects_value(&empty).is_empty());

        let v = json!({
            "result": {
                "account_objects": [
                    {
                        "LedgerEntryType": "Check",
                        "index": "CHK1",
                        "Destination": "rDest1",
                        "SendMax": "2000000"
                    },
                    {
                        "LedgerEntryType": "Ticket",
                        "index": "TIK1",
                        "TicketSequence": 7
                    },
                    {
                        "LedgerEntryType": "MPToken",
                        "index": "MPT1",
                        "MPTokenIssuanceID": "001122",
                        "MPTAmount": "99"
                    },
                    {
                        "LedgerEntryType": "MPTokenIssuance",
                        "index": "MPI1",
                        "Issuer": "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
                        "Sequence": 5,
                        "OutstandingAmount": "1000"
                    },
                    {
                        "LedgerEntryType": "PayChannel",
                        "index": "PC1",
                        "Destination": "rDestPC",
                        "Amount": "5000000"
                    },
                    {
                        "LedgerEntryType": "Escrow",
                        "index": "ES1",
                        "Destination": "rDestE",
                        "Amount": "1000000"
                    }
                ]
            }
        });
        let rows = parse_account_objects_value(&v);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].ledger_type, "Check");
        assert_eq!(rows[0].index, "CHK1");
        assert_eq!(rows[0].detail, "→ rDest1 · 2.000000");

        assert_eq!(rows[1].ledger_type, "Ticket");
        assert_eq!(rows[1].index, "TIK1");
        assert_eq!(rows[1].detail, "seq 7");

        assert_eq!(rows[2].ledger_type, "MPToken");
        assert_eq!(rows[2].index, "MPT1");
        assert_eq!(rows[2].detail, "MPT · 001122 · 99");

        // Issuance ID = Sequence 5 (BE) ‖ genesis AccountID.
        assert_eq!(
            rows[3].detail,
            "MPT · 00000005B5F762798A53D543A014CAF8B297CFF8F2F937E8 · 1000"
        );

        assert_eq!(rows[4].ledger_type, "PayChannel");
        assert_eq!(rows[4].index, "PC1");
        assert_eq!(rows[4].detail, "→ rDestPC · 5.000000");

        assert_eq!(rows[5].ledger_type, "Escrow");
        assert_eq!(rows[5].index, "ES1");
        assert_eq!(rows[5].detail, "→ rDestE · 1.000000");
    }

    /// TC-080, TC-081, TC-082: `parse_ripple_path_find` — alternatives with
    /// object amounts parse, empty alternatives yield no rows, and a string
    /// `source_amount` (XRP drops) is preserved as-is.
    #[test]
    fn parse_ripple_path_find_alternatives_empty_and_string_source_amount() {
        let value = json!({
            "result": {
                "alternatives": [
                    {
                        "paths_computed": [[
                            {"currency": "USD", "issuer": "rIssuer1", "type": 48},
                            {"currency": "USD", "issuer": "rIssuer2", "type": 48}
                        ]],
                        "source_amount": {
                            "currency": "USD",
                            "issuer": "rSourceIssuer",
                            "value": "105.5"
                        }
                    }
                ],
                "destination_account": "rDest11111111111111111111111111111111",
                "destination_amount": {
                    "currency": "USD",
                    "issuer": "rDestIssuer",
                    "value": "100"
                },
                "source_account": "rSrc111111111111111111111111111111111"
            }
        });
        let paths = parse_ripple_path_find(&value).expect("path find should parse");
        assert_eq!(paths.alternatives.len(), 1);
        assert_eq!(
            paths.destination_account,
            "rDest11111111111111111111111111111111"
        );
        assert_eq!(
            paths.source_account,
            "rSrc111111111111111111111111111111111"
        );
        let alt = &paths.alternatives[0];
        assert_eq!(alt.source_amount["value"], "105.5");

        let empty = json!({
            "result": {
                "alternatives": [],
                "destination_account": "rDest",
                "destination_amount": { "currency": "XRP" },
                "source_account": "rSrc"
            }
        });
        let paths = parse_ripple_path_find(&empty).expect("empty alternatives should parse");
        assert!(paths.alternatives.is_empty());

        let drops = json!({
            "result": {
                "alternatives": [
                    {
                        "paths_computed": [],
                        "source_amount": "256987"
                    }
                ],
                "destination_account": "rDest",
                "destination_amount": { "currency": "USD", "issuer": "rIssuer", "value": "10" },
                "source_account": "rSrc"
            }
        });
        let paths = parse_ripple_path_find(&drops).expect("string source_amount should parse");
        assert_eq!(paths.alternatives.len(), 1);
        assert_eq!(paths.alternatives[0].source_amount, json!("256987"));
    }

    /// TC-096, TC-097: `parse_aggregate_price_value` — full response with
    /// trimmed_set, and a response where trimmed_set is omitted.
    #[test]
    fn parse_aggregate_price_full_and_no_trim() {
        let value = json!({
            "result": {
                "entire_set": {
                    "mean": "0.5234",
                    "size": 3,
                    "standard_deviation": "0.0012"
                },
                "trimmed_set": {
                    "mean": "0.5233",
                    "size": 2,
                    "standard_deviation": "0.0008"
                },
                "time": 1715779200
            }
        });
        let price = parse_aggregate_price_value(&value).expect("should parse");
        assert_eq!(price.entire_set.mean, "0.5234");
        assert_eq!(price.entire_set.size, 3);
        assert_eq!(price.entire_set.standard_deviation, "0.0012");
        assert_eq!(price.trimmed_set.as_ref().unwrap().mean, "0.5233");
        assert_eq!(price.trimmed_set.as_ref().unwrap().size, 2);
        assert_eq!(price.time_unix_secs, 1715779200);

        let no_trim = json!({
            "result": {
                "entire_set": {
                    "mean": "1.0",
                    "size": 1,
                    "standard_deviation": "0"
                },
                "time": 0
            }
        });
        let price = parse_aggregate_price_value(&no_trim).expect("should parse without trim");
        assert_eq!(price.entire_set.mean, "1.0");
        assert!(price.trimmed_set.is_none());
        assert_eq!(price.time_unix_secs, 0);
    }
}
