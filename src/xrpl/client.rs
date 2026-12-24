use std::time::Duration;

use serde_json::{Value, json};

use super::dunl::{
    DUNL_RETRY_BACKOFF, XRPLF_DUNL_URL, dunl_cache_get, dunl_cache_mark_failed, dunl_cache_store,
    parse_xrplf_dunl_json,
};
use super::format::drops_to_xrp;
use super::parse::{
    NodeError, SubmitOutcome, book_currency, book_offer_best_price, escrow_offer_sequence_from_tx,
    is_account_not_found, is_not_found, is_rate_limited_error, node_error,
    parse_account_escrows_value, parse_account_lines_value, parse_account_nfts_value,
    parse_account_objects_value, parse_account_offers_value, parse_account_tx_page,
    parse_aggregate_price_value, parse_amm_info_value, parse_amm_lp_token, parse_book_offers_value,
    parse_fee_value, parse_ripple_path_find, parse_server_info_value, parse_simulate_result,
    parse_submit_success,
};
use super::types::{
    AccountOfferRow, AccountSummary, AccountTxPage, AggregatePrice, AmmSummary, BookMidPrice,
    BookPair, DunlSummary, EscrowRow, FeeSummary, LedgerObjectRow, NftRow, OfferRow, OracleId,
    RipplePathFindResult, ServerInfoSummary, SimulateResult, TrustLineRow, TxRow, UnsettledSubmit,
};
use super::util::{json_str, json_u32};

pub(crate) const RPC_TIMEOUT: Duration = Duration::from_secs(20);
/// `account_objects` / `account_offers` page size (rippled's own ceiling is 400).
const ACCOUNT_OBJECTS_PAGE_LIMIT: u32 = 200;
/// ponytail: 50 pages × 200 rows caps a node that keeps returning markers.
const MAX_PAGES: usize = 50;
/// Response-body chars kept in error messages.
const BODY_PREVIEW_CHARS: usize = 120;

fn body_preview(text: &str) -> String {
    text.chars().take(BODY_PREVIEW_CHARS).collect()
}
/// Post-submit `tx` lookups after an ambiguous transport failure (spaced, not retried blindly).
const SUBMIT_LOOKUP_TRIES: usize = 3;
const SUBMIT_LOOKUP_INTERVAL: Duration = Duration::from_secs(3);
/// Hard cap for JSON-RPC / dUNL response bodies (DoS guard).
pub(crate) const MAX_RPC_BODY_BYTES: usize = 16 * 1024 * 1024;

fn retry_delay_ms(attempt: usize, error: &color_eyre::Report) -> u64 {
    // Unit tests retry against local fixtures; skip the real backoff.
    if cfg!(test) {
        return 0;
    }
    let delay = if is_rate_limited_error(&error.to_string()) {
        Duration::from_secs(2 * (attempt + 1) as u64)
    } else if node_error(error).is_some_and(NodeError::is_transient) {
        // A node that is lagging or starting up needs seconds,
        // not milliseconds, to become servable.
        Duration::from_secs((attempt + 1) as u64)
    } else {
        Duration::from_millis(100 * (attempt + 1) as u64)
    };
    delay.as_millis() as u64
}

pub struct RpcClient {
    rpc_url: String,
    http: reqwest::Client,
    network_id: std::sync::atomic::AtomicU32,
}

pub(crate) async fn read_response_text_capped(
    mut resp: reqwest::Response,
    label: &str,
) -> color_eyre::Result<String> {
    if let Some(len) = resp.content_length()
        && len > MAX_RPC_BODY_BYTES as u64
    {
        color_eyre::eyre::bail!(
            "{label}: response Content-Length {len} exceeds cap {MAX_RPC_BODY_BYTES}"
        );
    }
    // Chunked bodies carry no Content-Length: enforce the cap while reading, not after.
    let read = async {
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| color_eyre::eyre::eyre!("{label} response error: {e}"))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RPC_BODY_BYTES {
                color_eyre::eyre::bail!("{label}: response body exceeds cap {MAX_RPC_BODY_BYTES}");
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    };
    let bytes = tokio::time::timeout(RPC_TIMEOUT, read)
        .await
        .map_err(|_| color_eyre::eyre::eyre!("{label} response timeout"))??;
    String::from_utf8(bytes)
        .map_err(|e| color_eyre::eyre::eyre!("{label} response utf8 error: {e}"))
}

impl RpcClient {
    pub fn connect(rpc_url: &str) -> color_eyre::Result<Self> {
        Ok(Self {
            network_id: std::sync::atomic::AtomicU32::new(0),
            rpc_url: reqwest::Url::parse(rpc_url)?.to_string(),
            // No redirects: an https endpoint must not bounce `submit` (signed blob) elsewhere.
            http: reqwest::Client::builder()
                .http1_only()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    /// One request/response, no retry (a `submit` must not be replayed blindly).
    async fn rpc_once(&self, method: &str, params: &Value) -> color_eyre::Result<Value> {
        let req_json = json!({ "method": method, "params": [params] });
        let resp = tokio::time::timeout(
            RPC_TIMEOUT,
            self.http.post(&self.rpc_url).json(&req_json).send(),
        )
        .await
        .map_err(|_| color_eyre::eyre::eyre!("{method} timeout"))?
        .map_err(|e| color_eyre::eyre::eyre!("{method} request error: {e}"))?;
        let status = resp.status();
        let text = read_response_text_capped(resp, method).await?;
        if status.as_u16() == 429 {
            let preview = body_preview(&text);
            return Err(color_eyre::eyre::eyre!(
                "{method} Rate limited (HTTP 429); body={preview:?}"
            ));
        }
        let value = serde_json::from_str::<Value>(&text).map_err(|e| {
            let preview = body_preview(&text);
            color_eyre::eyre::eyre!(
                "{method} JSON parse error: {e}; status={status}; body={preview:?}"
            )
        })?;
        ensure_no_xrpl_rpc_error(&value)?;
        Ok(value)
    }

    async fn rpc_value(&self, method: &str, params: Value) -> color_eyre::Result<Value> {
        let mut last_error = None;
        for attempt in 0..3 {
            match self.rpc_once(method, &params).await {
                Ok(value) => return Ok(value),
                Err(e) if attempt < 2 && is_retryable_rpc_error(&e) => {
                    let message = format!("{e}");
                    let delay_ms = retry_delay_ms(attempt, &e);
                    last_error = Some(e);
                    tracing::warn!(
                        attempt = attempt + 1,
                        delay_ms,
                        "{method} retry after: {message}"
                    );
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_error.unwrap_or_else(|| color_eyre::eyre::eyre!("{method} failed")))
    }

    /// `rpc_value`, but an account/object/ledger "not found" error is `None` instead of an error.
    async fn rpc_value_or_none(
        &self,
        method: &str,
        params: Value,
    ) -> color_eyre::Result<Option<Value>> {
        match self.rpc_value(method, params).await {
            Ok(value) => Ok(Some(value)),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Follows `marker` for up to `MAX_PAGES` pages. Not-found on the first page is empty;
    /// on a later page (object deleted mid-walk) the rows collected so far are kept.
    async fn rpc_paged<T>(
        &self,
        method: &str,
        params: Value,
        parse: fn(&Value) -> Vec<T>,
    ) -> color_eyre::Result<Vec<T>> {
        self.rpc_pages(method, params, parse, MAX_PAGES).await
    }

    async fn rpc_pages<T>(
        &self,
        method: &str,
        params: Value,
        parse: fn(&Value) -> Vec<T>,
        max_pages: usize,
    ) -> color_eyre::Result<Vec<T>> {
        let mut rows = Vec::new();
        let mut marker: Option<Value> = None;
        for _ in 0..max_pages {
            let mut req = params.clone();
            if let Some(m) = marker.take() {
                req["marker"] = m;
            }
            let Some(value) = self.rpc_value_or_none(method, req).await? else {
                break;
            };
            rows.extend(parse(&value));
            marker = value.get("result").and_then(|r| r.get("marker")).cloned();
            if marker.is_none() {
                break;
            }
        }
        if marker.is_some() && max_pages == MAX_PAGES {
            tracing::warn!(
                method,
                "stopped after {MAX_PAGES} pages; later rows omitted"
            );
        }
        Ok(rows)
    }

    pub async fn server_info(&self) -> color_eyre::Result<ServerInfoSummary> {
        let value = self.rpc_value("server_info", json!({})).await?;
        Ok(parse_server_info_value(&value))
    }

    /// Before signing: the endpoint's `server_info.network_id` must be `network`'s.
    pub async fn ensure_network(
        &self,
        network: &crate::network::Network,
    ) -> color_eyre::Result<()> {
        let value = self.rpc_value("server_info", json!({})).await?;
        let reported = value["result"]["info"]["network_id"]
            .as_u64()
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        network.check_endpoint_network_id(reported)?;
        self.network_id
            .store(network.network_id(), std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// `network_id` of the network last verified by [`Self::ensure_network`] (0 before that);
    /// signing and simulate put it in `NetworkID` when > 1024.
    pub fn network_id(&self) -> u32 {
        self.network_id.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn fetch_xrplf_dunl(&self) -> color_eyre::Result<DunlSummary> {
        // Stale-on-error: a failed refresh keeps serving the cached summary for
        // DUNL_RETRY_BACKOFF instead of erroring / re-hitting the mirror every poll.
        if let Some(cached) = dunl_cache_get() {
            return Ok(cached);
        }
        // ponytail: a first-ever fetch failure has no cache to serve and errors every
        // poll until the first success — acceptable; a failure cache for the empty case
        // would add state for a transient startup window.
        let attempt = async {
            let resp = tokio::time::timeout(RPC_TIMEOUT, self.http.get(XRPLF_DUNL_URL).send())
                .await
                .map_err(|_| color_eyre::eyre::eyre!("dUNL fetch timeout"))?
                .map_err(|e| color_eyre::eyre::eyre!("dUNL fetch error: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(color_eyre::eyre::eyre!("dUNL HTTP {status}"));
            }
            let text = read_response_text_capped(resp, "dUNL").await?;
            parse_xrplf_dunl_json(&text)
        };
        match attempt.await {
            Ok(summary) => {
                dunl_cache_store(summary.clone());
                Ok(summary)
            }
            Err(e) => {
                dunl_cache_mark_failed();
                if let Some(cached) = dunl_cache_get() {
                    tracing::warn!(
                        "dUNL refresh failed ({e}); serving cached manifest for up to {}s",
                        DUNL_RETRY_BACKOFF.as_secs()
                    );
                    return Ok(cached);
                }
                Err(e)
            }
        }
    }

    pub async fn fee(&self) -> color_eyre::Result<FeeSummary> {
        let value = self.rpc_value("fee", json!({})).await?;
        Ok(parse_fee_value(&value))
    }

    pub async fn account_info(&self, account: &str) -> color_eyre::Result<AccountSummary> {
        let value = self
            .rpc_value("account_info", json!({ "account": account }))
            .await?;
        let balance = json_str(&value, &["result", "account_data", "Balance"]);
        let balance_drops = balance.parse::<u64>().map_err(|_| {
            color_eyre::eyre::eyre!("account_info: invalid Balance {balance:?} (expected drops)")
        })?;
        Ok(AccountSummary {
            account: json_str(&value, &["result", "account_data", "Account"]).to_string(),
            balance_xrp: drops_to_xrp(balance),
            balance_drops,
            sequence: json_u32(&value, &["result", "account_data", "Sequence"]),
            owner_count: json_u32(&value, &["result", "account_data", "OwnerCount"]),
            flags: json_u32(&value, &["result", "account_data", "Flags"]),
            regular_key: value
                .pointer("/result/account_data/RegularKey")
                .and_then(|v| v.as_str())
                .map(String::from),
            domain_hex: value
                .pointer("/result/account_data/Domain")
                .and_then(|v| v.as_str())
                .map(String::from),
        })
    }

    pub async fn account_nfts(&self, account: &str) -> color_eyre::Result<Vec<NftRow>> {
        self.rpc_paged(
            "account_nfts",
            json!({ "account": account, "limit": 100 }),
            parse_account_nfts_value,
        )
        .await
    }

    /// First `account_nfts` page only: the TUI poll bounds the whole call by one
    /// `RPC_TIMEOUT`, and a slow page 2+ must not lose page 1.
    pub async fn account_nfts_first_page(&self, account: &str) -> color_eyre::Result<Vec<NftRow>> {
        self.rpc_pages(
            "account_nfts",
            json!({ "account": account, "limit": 100 }),
            parse_account_nfts_value,
            1,
        )
        .await
    }

    /// First `account_lines` page only (see [`Self::account_nfts_first_page`]).
    pub async fn account_lines_first_page(
        &self,
        account: &str,
    ) -> color_eyre::Result<Vec<TrustLineRow>> {
        self.rpc_pages(
            "account_lines",
            json!({ "account": account }),
            parse_account_lines_value,
            1,
        )
        .await
    }

    pub async fn account_lines(&self, account: &str) -> color_eyre::Result<Vec<TrustLineRow>> {
        self.rpc_paged(
            "account_lines",
            json!({ "account": account }),
            parse_account_lines_value,
        )
        .await
    }

    pub async fn amm_info(
        &self,
        asset1_currency: &str,
        asset1_issuer: Option<&str>,
        asset2_currency: &str,
        asset2_issuer: Option<&str>,
    ) -> color_eyre::Result<AmmSummary> {
        let value = self
            .rpc_value(
                "amm_info",
                json!({
                    "asset": book_currency(asset1_currency, asset1_issuer),
                    "asset2": book_currency(asset2_currency, asset2_issuer)
                }),
            )
            .await?;
        Ok(parse_amm_info_value(&value))
    }

    /// LP token `(currency, issuer)` of the pool for `asset`/`asset2` (`XRP` or `CUR:issuer`).
    pub async fn amm_lp_token(
        &self,
        asset: &str,
        asset2: &str,
    ) -> color_eyre::Result<(String, String)> {
        let (c1, i1) = crate::signing::parse_amm_asset(asset)?;
        let (c2, i2) = crate::signing::parse_amm_asset(asset2)?;
        let value = self
            .rpc_value(
                "amm_info",
                json!({
                    "asset": book_currency(&c1, i1.as_deref()),
                    "asset2": book_currency(&c2, i2.as_deref())
                }),
            )
            .await?;
        parse_amm_lp_token(&value)
            .ok_or_else(|| color_eyre::eyre::eyre!("amm_info: no LP token for {asset} / {asset2}"))
    }

    pub async fn account_tx(
        &self,
        account: &str,
        limit: u32,
        marker: Option<serde_json::Value>,
    ) -> color_eyre::Result<AccountTxPage> {
        let mut req = json!({ "account": account, "limit": limit });
        if let Some(m) = marker {
            req["marker"] = m;
        }
        let value = self.rpc_value_or_none("account_tx", req).await?;
        Ok(value.map_or_else(AccountTxPage::default, |value| {
            parse_account_tx_page(value, account)
        }))
    }

    pub async fn account_overview(
        &self,
        account: &str,
    ) -> color_eyre::Result<(
        Option<AccountSummary>,
        Vec<TxRow>,
        Option<serde_json::Value>,
    )> {
        // Each RPC already has a per-attempt timeout and retries; no outer timeout here.
        let (info_res, tx_res) = tokio::join!(
            self.account_info(account),
            self.account_tx(account, 20, None)
        );
        let account = match info_res {
            Ok(acc) => Some(acc),
            Err(e) if is_account_not_found(&e) => None,
            Err(e) => return Err(e),
        };
        let page = tx_res?;
        Ok((account, page.rows, page.marker))
    }

    pub async fn account_objects(&self, account: &str) -> color_eyre::Result<Vec<LedgerObjectRow>> {
        self.rpc_paged(
            "account_objects",
            json!({ "account": account, "limit": ACCOUNT_OBJECTS_PAGE_LIMIT }),
            parse_account_objects_value,
        )
        .await
    }

    pub async fn account_offers(&self, account: &str) -> color_eyre::Result<Vec<AccountOfferRow>> {
        self.rpc_paged(
            "account_offers",
            json!({ "account": account, "limit": ACCOUNT_OBJECTS_PAGE_LIMIT }),
            parse_account_offers_value,
        )
        .await
    }

    /// Escrows the account owns or receives, each with the `OfferSequence` Finish/Cancel needs.
    /// When the object lacks `Sequence`, it is read from the creating tx (`PreviousTxnID`); a
    /// failed lookup leaves `offer_sequence` `None` and the composer refuses that row.
    pub async fn account_escrows(&self, account: &str) -> color_eyre::Result<Vec<EscrowRow>> {
        // ponytail: first 200 escrows, one `tx` lookup each without Sequence; page if needed
        let Some(value) = self
            .rpc_value_or_none(
                "account_objects",
                json!({ "account": account, "type": "escrow", "limit": ACCOUNT_OBJECTS_PAGE_LIMIT }),
            )
            .await?
        else {
            return Ok(vec![]);
        };
        let mut rows = parse_account_escrows_value(&value);
        for row in rows.iter_mut().filter(|r| r.offer_sequence.is_none()) {
            if let Ok(tx) = self.tx(&row.previous_txn_id).await {
                row.offer_sequence = escrow_offer_sequence_from_tx(&tx);
            }
        }
        Ok(rows)
    }

    pub async fn book_offers(
        &self,
        taker_gets_currency: &str,
        taker_gets_issuer: Option<&str>,
        taker_pays_currency: &str,
        taker_pays_issuer: Option<&str>,
        limit: u16,
    ) -> color_eyre::Result<Vec<OfferRow>> {
        let Some(value) = self
            .rpc_value_or_none(
                "book_offers",
                json!({
                    "taker_gets": book_currency(taker_gets_currency, taker_gets_issuer),
                    "taker_pays": book_currency(taker_pays_currency, taker_pays_issuer),
                    "limit": limit
                }),
            )
            .await?
        else {
            return Ok(vec![]);
        };
        Ok(parse_book_offers_value(&value))
    }

    /// Best bid/ask of XRP/`pair.quote`: the RPC uses the wire currency code, the label the
    /// human ticker (a >3-char currency's code is 40-hex).
    pub async fn book_mid_price(&self, pair: &BookPair) -> color_eyre::Result<BookMidPrice> {
        let quote = book_currency(pair.pays_currency(), pair.pays_issuer());
        // Offers selling XRP (taker gets XRP) are the ask; offers buying XRP are the bid.
        let ask_params = json!({
            "taker_gets": book_currency("XRP", None),
            "taker_pays": quote,
            "limit": 1
        });
        let bid_params = json!({
            "taker_gets": quote,
            "taker_pays": book_currency("XRP", None),
            "limit": 1
        });

        let (bid_resp, ask_resp) = tokio::join!(
            self.rpc_value("book_offers", bid_params),
            self.rpc_value("book_offers", ask_params),
        );

        let (bid_value, ask_value) = match (bid_resp, ask_resp) {
            (Err(bid_err), Err(ask_err)) => {
                return Err(color_eyre::eyre::eyre!(
                    "book_offers failed on both sides: bid={bid_err}; ask={ask_err}"
                ));
            }
            (bid_res, ask_res) => (
                bid_res.unwrap_or_else(|e| {
                    tracing::warn!("book_offers bid error: {e}");
                    Value::Null
                }),
                ask_res.unwrap_or_else(|e| {
                    tracing::warn!("book_offers ask error: {e}");
                    Value::Null
                }),
            ),
        };

        let bid_price = book_offer_best_price(&bid_value, true);
        let ask_price = book_offer_best_price(&ask_value, false);

        let bid_str = bid_price
            .map(|p| format!("{:.4}", p))
            .unwrap_or_else(|| "-".into());
        let ask_str = ask_price
            .map(|p| format!("{:.4}", p))
            .unwrap_or_else(|| "-".into());
        let mid_str = match (bid_price, ask_price) {
            (Some(b), Some(a)) => format!("{:.4}", (b + a) / 2.0),
            (Some(p), None) | (None, Some(p)) => format!("{:.4}", p),
            _ => "-".into(),
        };

        Ok(BookMidPrice {
            pair: format!("XRP/{}", pair.quote),
            bid: bid_str,
            ask: ask_str,
            mid: mid_str,
        })
    }

    /// Whether `account` exists on the ledger: a successful `account_info` is activation
    /// (the reserve is not a balance threshold — an account may hold less than the reserve).
    pub async fn fetch_account_activation_status(&self, account: &str) -> color_eyre::Result<bool> {
        match self.account_info(account).await {
            Ok(_) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Look up a validated (or open) transaction by hash via the `tx` RPC.
    pub async fn tx(&self, hash: &str) -> color_eyre::Result<Value> {
        self.rpc_value("tx", json!({ "transaction": hash })).await
    }

    /// Submit a signed blob exactly once; the hash is computed from the blob, not taken from the
    /// node. An engine failure is final only when the node did not keep the transaction
    /// (`accepted: false`); otherwise the error is an [`UnsettledSubmit`]. A transport failure or an
    /// ambiguous node error ([`NodeError::is_submit_ambiguous`]) may hide an applied transaction,
    /// so the locally computed hash is looked up: found → real outcome, not found → an
    /// [`UnsettledSubmit`] too. Other node errors are final.
    pub async fn submit_signed_tx(
        &self,
        signed_tx_blob: &str,
    ) -> color_eyre::Result<SubmitOutcome> {
        let hash = crate::signing::tx_hash_from_blob(signed_tx_blob)?;
        let cause = match self
            .rpc_once("submit", &json!({ "tx_blob": signed_tx_blob }))
            .await
        {
            Ok(value) => {
                return match parse_submit_success(&value) {
                    Ok(accepted) => Ok(SubmitOutcome { hash, ..accepted }),
                    Err(e) if value["result"]["accepted"] == json!(false) => Err(e),
                    Err(e) => Err(UnsettledSubmit::new(hash, &e.to_string()).into()),
                };
            }
            Err(e) if node_error(&e).is_some_and(|n| !n.is_submit_ambiguous()) => return Err(e),
            Err(e) => e,
        };
        for attempt in 0..SUBMIT_LOOKUP_TRIES {
            // Skipped in unit tests for the same reason as in `retry_delay_ms`.
            if attempt > 0 && !cfg!(test) {
                tokio::time::sleep(SUBMIT_LOOKUP_INTERVAL).await;
            }
            let Ok(found) = self.rpc_once("tx", &json!({ "transaction": hash })).await else {
                continue;
            };
            let result = &found["result"];
            return match result["meta"]["TransactionResult"].as_str() {
                Some(code) if !code.starts_with("tes") => Err(color_eyre::eyre::eyre!(
                    "submit reply lost ({cause}); transaction {hash} was applied with {}",
                    super::util::sanitize_remote(code)
                )),
                // Found by hash means applied (open or closed ledger), not terQUEUED; the
                // validated outcome is settled by the caller's wait.
                _ => Ok(SubmitOutcome {
                    hash,
                    queued: false,
                }),
            };
        }
        let cause = format!("outcome unknown, not found on the node yet; {cause}");
        Err(UnsettledSubmit::new(hash, &cause).into())
    }

    /// Dry-run an unsigned transaction via the `simulate` RPC.
    ///
    /// Returns the auto-filled `tx_json` (Fee, Sequence, etc.) and metadata
    /// without committing to the ledger.
    pub async fn simulate_tx(&self, mut tx_json: Value) -> color_eyre::Result<SimulateResult> {
        // xrpl-rust serializes some unset fields (e.g. `Memo.MemoFormat`) as `null`; rippled
        // rejects those as "bad type" (the signed binary omits them).
        drop_nulls(&mut tx_json);
        // Networks with id > 1024 (Xahau) require `NetworkID` in every tx.
        let network_id = self.network_id();
        if network_id > 1024 && tx_json.get("NetworkID").is_none() {
            tx_json["NetworkID"] = json!(network_id);
        }
        let value = self
            .rpc_value("simulate", json!({ "tx_json": tx_json }))
            .await?;
        parse_simulate_result(&value)
    }

    /// `ripple_path_find` – find payment paths between two accounts for a given
    /// destination currency amount.  Use this to preview swap rates before
    /// submitting an IOU payment (especially self-pay → DEX swap).
    ///
    /// `destination_amount` is an IOU object like
    /// `{"currency":"USD","issuer":"r...","value":"100"}` or an XRP drops string.
    /// `source_currencies`: optional `[{"currency":..,"issuer"?:..}]` filter (Payment quote).
    pub async fn ripple_path_find(
        &self,
        source_account: &str,
        destination_account: &str,
        destination_amount: &Value,
        source_currencies: Option<&[Value]>,
    ) -> color_eyre::Result<RipplePathFindResult> {
        let mut params = json!({
            "source_account": source_account,
            "destination_account": destination_account,
            "destination_amount": destination_amount,
        });
        if let Some(currencies) = source_currencies {
            params["source_currencies"] = Value::from(currencies);
        }
        let value = self.rpc_value("ripple_path_find", params).await?;
        parse_ripple_path_find(&value)
    }

    pub async fn get_aggregate_price(
        &self,
        oracles: &[OracleId],
        base_asset: &str,
        quote_asset: &str,
    ) -> color_eyre::Result<AggregatePrice> {
        let oracle_array: Vec<Value> = oracles
            .iter()
            .map(|o| {
                json!({
                    "account": o.account,
                    "oracle_document_id": o.oracle_document_id,
                })
            })
            .collect();
        let params = json!({
            "ledger_index": "current",
            "base_asset": base_asset,
            "quote_asset": quote_asset,
            "oracles": oracle_array,
        });
        let value = self.rpc_value("get_aggregate_price", params).await?;
        let mut price = parse_aggregate_price_value(&value)?;
        price.base_asset = base_asset.to_string();
        price.quote_asset = quote_asset.to_string();
        Ok(price)
    }
}

/// Remove `null` object members at any depth (a JSON null is never a valid XRPL field value).
fn drop_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(drop_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

/// Whether an RPC attempt is worth retrying. Transport/parse/HTTP errors
/// always retry; XRPL-level errors only when the server signals a transient
/// node state (lagging, starting up, overloaded).
fn is_retryable_rpc_error(error: &color_eyre::Report) -> bool {
    node_error(error).is_none_or(NodeError::is_transient)
}

fn ensure_no_xrpl_rpc_error(value: &Value) -> color_eyre::Result<()> {
    if let Some(result) = value.get("result")
        && let Some(error) = result.get("error").and_then(Value::as_str)
    {
        let code = result
            .get("error_code")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let error_message = super::util::sanitize_remote(
            result
                .get("error_message")
                .and_then(Value::as_str)
                .unwrap_or(error),
        );
        return Err(NodeError::new(error, code, error_message).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// TC-179: chunked body over 16 MiB rejected while streaming
    /// A chunked body (no Content-Length) larger than the cap is cut off while reading.
    #[tokio::test]
    async fn chunked_body_over_cap_is_rejected_while_streaming() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = s.read(&mut buf).await;
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            if s.write_all(head).await.is_err() {
                return;
            }
            let chunk = vec![b'x'; 1024 * 1024];
            for _ in 0..(MAX_RPC_BODY_BYTES / (1024 * 1024) + 2) {
                if s.write_all(b"100000\r\n").await.is_err()
                    || s.write_all(&chunk).await.is_err()
                    || s.write_all(b"\r\n").await.is_err()
                {
                    return; // client hung up at the cap
                }
            }
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = http.get(format!("http://{addr}/")).send().await.unwrap();
        assert!(resp.content_length().is_none());
        let err = read_response_text_capped(resp, "test").await.unwrap_err();
        assert!(err.to_string().contains("exceeds cap"), "{err}");
        server.abort();
    }

    /// A declared Content-Length over the cap is rejected before any body is read.
    #[tokio::test]
    async fn content_length_over_cap_is_rejected_up_front() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = s.read(&mut buf).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_RPC_BODY_BYTES + 1
            );
            let _ = s.write_all(head.as_bytes()).await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await; // no body ever sent
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = http.get(format!("http://{addr}/")).send().await.unwrap();
        let err = read_response_text_capped(resp, "test").await.unwrap_err();
        assert!(err.to_string().contains("Content-Length"), "{err}");
        server.abort();
    }

    /// TC-210: an RPC endpoint answering 307 is an error — the request (and the signed blob
    /// in `submit`) is never re-posted to the redirect target, which may be plain `http://`.
    #[tokio::test]
    async fn rpc_redirect_is_not_followed() {
        use crate::test_support::rpc_mock;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let target = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let target_addr = target.local_addr().unwrap();
        let target_srv = tokio::spawn(rpc_mock::serve(target, 1, |_| json!({"info": {}})));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = s.read(&mut buf).await;
            let head = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target_addr}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = s.write_all(head.as_bytes()).await;
        });
        let rpc = RpcClient::connect(&format!("http://{addr}")).unwrap();
        let err = rpc.rpc_once("server_info", &json!({})).await.unwrap_err();
        assert!(err.to_string().contains("307"), "{err}");
        server.abort();
        target_srv.abort();
    }

    /// TC-068: XRPL RPC error — not found is not silently swallowed
    #[test]
    fn ensure_no_xrpl_rpc_error_preserves_not_found_as_error() {
        let err = |result: Value| {
            ensure_no_xrpl_rpc_error(&json!({ "result": result }))
                .expect_err("error result must be Err")
                .to_string()
        };
        assert_eq!(
            err(json!({"error": "actNotFound", "error_code": 19,
                       "error_message": "Account not found."})),
            "[XRPL-NOT_FOUND] Account not found."
        );
        // Other errors carry the numeric code; node-supplied text is control-stripped.
        assert_eq!(
            err(json!({"error": "malformed", "error_code": 12,
                       "error_message": "bad\u{1b}[2J tx"})),
            "[XRPL-12] bad[2J tx"
        );
        // No `error` key: Ok pass-through.
        assert!(ensure_no_xrpl_rpc_error(&json!({"result": {"status": "success"}})).is_ok());
    }

    /// TC-102: transport failures stay retryable; a node reply is retried only when it is
    /// transient, judged by the node's `error` token (a real node's message does not contain it).
    ///
    /// TC-068: "not found" follows the same token, and a transport error is never "not found".
    #[test]
    fn node_errors_are_classified_by_type_and_error_token() {
        use color_eyre::eyre::eyre;
        let node = |token: &str, code, message: &str| {
            color_eyre::Report::new(NodeError::new(token, code, message.into()))
        };

        // retry: transport failures always, permanent node replies never
        assert!(is_retryable_rpc_error(&eyre!(
            "account_info Rate limited (HTTP 429)"
        )));
        assert!(is_retryable_rpc_error(&eyre!(
            "request error: connection reset"
        )));
        assert!(!is_retryable_rpc_error(&node(
            "malformedRequest",
            12,
            "malformed transaction"
        )));
        assert!(!is_retryable_rpc_error(&node(
            "actNotFound",
            19,
            "Account not found."
        )));
        // transient replies, worded as rippled words them
        for (token, code, message) in [
            ("tooBusy", 9, "The server is too busy to help you now."),
            ("noNetwork", 17, "Not synced to the network."),
            ("noCurrent", 18, "Current ledger is unavailable."),
            ("noClosed", 18, "Closed ledger is unavailable."),
            ("failedToForward", 18, "Failed to forward."),
            ("amendmentBlocked", 14, "Amendment blocked."),
            ("InsufficientNetworkMode", 17, "InsufficientNetworkMode"),
        ] {
            assert!(
                is_retryable_rpc_error(&node(token, code, message)),
                "{token}"
            );
        }

        // not found
        for (token, code, message) in [
            ("actNotFound", 19, "Account not found."),
            ("entryNotFound", 21, "Entry not found."),
            ("lgrNotFound", 21, "ledgerNotFound"),
            ("actMalformed", 35, "Account malformed."),
            ("objectNotFound", 21, "Object not found."),
            ("badIssuer", 1, "Bad issuer."),
        ] {
            assert!(is_not_found(&node(token, code, message)), "{token}");
        }
        assert!(!is_not_found(&node(
            "tooBusy",
            9,
            "The server is too busy."
        )));
        assert!(!is_not_found(&eyre!("account not found")), "transport text");
    }

    /// TC-089 (I-7): `account_tx` not-found is converted once, in the client; a malformed
    /// Balance is an RPC data error instead of a zero balance that could refuse a valid payment.
    #[tokio::test]
    async fn account_tx_not_found_and_strict_balance() {
        use crate::test_support::rpc_mock;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(rpc_mock::serve(listener, 1, |_| {
            json!({
                "error": "actNotFound",
                "error_code": 19,
                "error_message": "Account not found."
            })
        }));
        let rpc = RpcClient::connect(&format!("http://{address}")).unwrap();
        let page = rpc.account_tx("rTest", 20, None).await.unwrap();
        assert_eq!(page, AccountTxPage::default());
        server.await.unwrap().unwrap();

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(rpc_mock::serve(
            listener,
            1,
            |_| json!({"account_data": {"Account": "rTest", "Balance": "not-drops"}}),
        ));
        let rpc = RpcClient::connect(&format!("http://{address}")).unwrap();
        let err = rpc.account_info("rTest").await.expect_err("bad balance");
        assert!(err.to_string().contains("invalid Balance"), "{err}");
        server.await.unwrap().unwrap();
    }

    /// `account_overview`: only `actNotFound` means an unactivated account; another not-found
    /// token (here `lgrNotFound`) is an error, not "account missing".
    #[tokio::test]
    async fn account_overview_not_found_only_for_act_not_found() {
        use crate::test_support::rpc_mock;
        for (token, unactivated) in [("actNotFound", true), ("lgrNotFound", false)] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, move |request| {
                if request["method"] == "account_info" {
                    json!({"result": {"error": token, "error_code": 19, "error_message": "x"}})
                } else {
                    json!({"result": {"transactions": []}})
                }
            }));
            let rpc = RpcClient::connect(&format!("http://{address}")).unwrap();
            let res = rpc.account_overview("rTest").await;
            if unactivated {
                assert!(res.unwrap().0.is_none(), "{token}");
            } else {
                assert!(res.is_err(), "{token}");
            }
            server.await.unwrap().unwrap();
        }
    }

    /// Retries: a local HTTP 429 and a transient node error are retried, then it gives up after
    /// three attempts.
    ///
    /// TC-105: local HTTP 429 responses are retried before success
    ///
    /// TC-102: persistent 429 gives up after exactly 3 attempts and returns the rate-limit error.
    ///
    /// TC-102: a transient XRPL error (`tooBusy`, code 9) is retried; success follows.
    #[tokio::test]
    async fn rpc_value_retry_policy() {
        // retries local http 429 then returns success
        use std::time::Duration;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                let mut request = [0_u8; 1024];
                let _ = stream.read(&mut request).await.unwrap();
                let (status, body) = if attempt < 2 {
                    ("429 Too Many Requests", "{}")
                } else {
                    ("200 OK", r#"{"result":{}}"#)
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let rpc = RpcClient::connect(&format!("http://{address}")).unwrap();
        let value = rpc.rpc_value("server_info", json!({})).await.unwrap();
        assert_eq!(value, json!({"result": {}}));
        server.await.unwrap();

        // gives up after three attempts
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut served = 0;
            while let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept()).await
            {
                let mut request = [0_u8; 1024];
                let _ = stream.read(&mut request).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await;
                served += 1;
            }
            served
        });
        let rpc = RpcClient::connect(&format!("http://{address}")).unwrap();
        let err = rpc.rpc_value("server_info", json!({})).await.unwrap_err();
        assert!(err.to_string().contains("Rate limited (HTTP 429)"), "{err}");
        assert_eq!(server.await.unwrap(), 3, "exactly 3 attempts");

        // retries transient xrpl error
        {
            use crate::test_support::rpc_mock;
            use std::sync::Arc;
            use std::sync::atomic::{AtomicUsize, Ordering};
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_srv = Arc::clone(&calls);
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, move |_| {
                if calls_srv.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!({"result": {
                        "error": "tooBusy",
                        "error_code": 9,
                        "error_message": "The server is too busy to help you now."
                    }})
                } else {
                    json!({"result": {"status": "success"}})
                }
            }));
            let rpc = RpcClient::connect(&url).unwrap();
            let value = rpc.rpc_value("server_info", json!({})).await.unwrap();
            assert_eq!(value["result"]["status"], "success");
            server.await.unwrap().unwrap();
        }
    }

    /// TC-229: `account_offers` follows `marker` across pages until the node stops returning one.
    #[tokio::test]
    async fn account_offers_follows_marker_pages() {
        use crate::test_support::rpc_mock;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let offer = |seq: u32| json!({"seq": seq, "taker_gets": "1", "taker_pays": "2"});
        let server = tokio::spawn(rpc_mock::serve_raw(
            listener,
            2,
            move |body| match body["params"][0].get("marker") {
                None => json!({"result": {"offers": [offer(1), offer(2)], "marker": "M1"}}),
                Some(m) => {
                    assert_eq!(m, "M1");
                    json!({"result": {"offers": [offer(3)]}})
                }
            },
        ));
        let rpc = RpcClient::connect(&url).unwrap();
        let seqs: Vec<u32> = rpc
            .account_offers("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh")
            .await
            .unwrap()
            .iter()
            .map(|o| o.seq)
            .collect();
        assert_eq!(seqs, [1, 2, 3]);
        server.await.unwrap().unwrap();
    }

    /// The first-page call never requests page 2 (the mock answers exactly one request).
    #[tokio::test]
    async fn account_lines_first_page_requests_one_page_only() {
        use crate::test_support::rpc_mock;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 1, |_| {
            json!({"result": {"lines": [{"currency": "USD", "account": "rIssuer1",
                "balance": "1", "limit": "2"}], "marker": "M1"}})
        }));
        let rpc = RpcClient::connect(&url).unwrap();
        let rows = tokio::time::timeout(
            Duration::from_secs(3),
            rpc.account_lines_first_page("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh"),
        )
        .await
        .expect("must not wait for page 2")
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].currency, "USD");
        server.await.unwrap().unwrap();
    }

    /// TC-230: `simulate` never sends JSON nulls — xrpl-rust serializes unset `Memo` fields as
    /// `null`, which rippled rejects ("Field 'Memos.Memo.MemoFormat' has bad type").
    #[tokio::test]
    async fn simulate_request_drops_null_fields() {
        use crate::test_support::rpc_mock;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(rpc_mock::serve(listener, 1, |_| {
            json!({"engine_result": "tesSUCCESS", "ledger_index": 1,
                   "tx_json": {"Sequence": 7, "Fee": "12"}})
        }));
        let memo = crate::signing::build_direct_mint_memo_data(
            "0xabcdef0123456789abcdef0123456789abcdef01",
        )
        .unwrap();
        let tx_json = crate::signing::build_payment_tx_json_for_simulate(
            "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
            &crate::signing::PaymentSpec {
                destination: "rJrRMgiRgrU6hDF4pgu5DXQdWyPbY35ErN",
                amount_spec: "1",
                memo_data: Some(&memo),
                ..Default::default()
            },
            7,
        )
        .unwrap();
        let rpc = RpcClient::connect(&url).unwrap();
        rpc.simulate_tx(tx_json).await.unwrap();
        let requests = server.await.unwrap().unwrap();
        let sent = &requests[0]["params"][0]["tx_json"];
        assert!(!sent.to_string().contains("null"), "{sent}");
        assert_eq!(sent["Memos"][0]["Memo"]["MemoData"], json!(memo));
    }

    fn usd_pair() -> BookPair {
        BookPair {
            quote: "USD".into(),
            quote_code: "USD".into(),
            issuer: "rIssuer".into(),
            limit: 10,
        }
    }

    /// A >3-char quote: the label shows the ticker while `book_offers` gets the 40-hex code.
    #[tokio::test]
    async fn book_mid_price_labels_long_currency_by_ticker() {
        use crate::test_support::rpc_mock;

        const RLUSD_HEX: &str = "524C555344000000000000000000000000000000";
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, |body| {
            let p = &body["params"][0];
            let quote = if p["taker_gets"]["currency"] == "XRP" {
                &p["taker_pays"]
            } else {
                &p["taker_gets"]
            };
            assert_eq!(quote["currency"], RLUSD_HEX, "{body}");
            json!({"result": {"offers": []}})
        }));
        let rpc = RpcClient::connect(&url).unwrap();
        let pair = BookPair {
            quote: "RLUSD".into(),
            quote_code: RLUSD_HEX.into(),
            ..usd_pair()
        };
        let price = rpc.book_mid_price(&pair).await.unwrap();
        assert_eq!(price.pair, "XRP/RLUSD");
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn book_mid_price_errors_when_both_sides_fail() {
        use crate::test_support::rpc_mock;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(rpc_mock::serve_raw(
            listener,
            2,
            |_| json!({"result": {"error": "invalidParams", "error_code": 31, "error_message": "bad book"}}),
        ));
        let rpc = RpcClient::connect(&url).unwrap();
        let err = rpc
            .book_mid_price(&usd_pair())
            .await
            .expect_err("dual book_offers failure must error");
        assert!(err.to_string().contains("both sides"), "{err}");
        assert!(err.to_string().contains("bad book"), "{err}");
        server.await.unwrap().unwrap();

        // Partial resilience: if only one side errors, return Ok using the surviving side.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, |body| {
            if body["params"][0]["taker_gets"]["currency"] == "XRP" {
                json!({"result": {"error": "invalidParams", "error_code": 31, "error_message": "ask failed"}})
            } else {
                json!({"result": {"offers": [{"quality": "2000000"}]}})
            }
        }));
        let rpc = RpcClient::connect(&url).unwrap();
        let price = rpc
            .book_mid_price(&usd_pair())
            .await
            .expect("single-side failure keeps partial resilience");
        assert_eq!(price.bid, "0.5000");
        assert_eq!(price.ask, "-");
        assert_eq!(price.mid, "0.5000");
        server.await.unwrap().unwrap();
    }

    /// Ask = cheapest offer selling XRP (taker_gets XRP, quality = USD per drop);
    /// bid = best offer buying XRP (taker_gets USD, quality = drops per USD).
    #[tokio::test]
    async fn book_mid_price_bid_below_ask() {
        use crate::test_support::rpc_mock;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, |body| {
            if body["params"][0]["taker_gets"]["currency"] == "XRP" {
                // sells 1 XRP for 2.1 USD
                json!({"result": {"offers": [{"quality": "0.0000021"}]}})
            } else {
                // pays 2 USD for 1 XRP
                json!({"result": {"offers": [{"quality": "500000"}]}})
            }
        }));
        let rpc = RpcClient::connect(&url).unwrap();
        let price = rpc.book_mid_price(&usd_pair()).await.unwrap();
        assert_eq!(price.bid, "2.0000");
        assert_eq!(price.ask, "2.1000");
        assert_eq!(price.mid, "2.0500");
        server.await.unwrap().unwrap();
    }
}

#[cfg(test)]
mod submit_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Local node: `submit` connections are dropped without a reply (lost response), `tx` gets
    /// `tx_reply`; every received method is recorded.
    async fn lossy_node(
        tx_reply: Value,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = vec![0_u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                let method = if text.contains("\"submit\"") {
                    "submit"
                } else {
                    "tx"
                };
                log.lock().unwrap().push(method.to_string());
                if method == "tx" {
                    let body = json!({"result": tx_reply}).to_string();
                    let _ = stream
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                }
            }
        });
        (url, server, seen)
    }

    /// TC-352: NetworkID only above 1024
    /// `NetworkID` is carried only when the network id is > 1024: mainnet/testnet omit it,
    /// Xahau / Xahau-testnet sign 21337 / 21338 into the blob and into the simulate request.
    #[tokio::test]
    async fn network_id_is_set_only_above_1024() {
        use crate::network::Network;
        use crate::test_support::rpc_mock;
        let cred = crate::signing::credential_from_secrets(
            None,
            Some(&secrecy::SecretString::from(
                "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            )),
        )
        .unwrap()
        .unwrap();
        let wallet = cred.wallet().unwrap();
        for (net, expect) in [
            (Network::Mainnet, None),
            (Network::Testnet, None),
            (Network::Xahau, Some(21337)),
            (Network::XahauTest, Some(21338)),
        ] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let id = net.network_id();
            let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, move |req| {
                json!({"result": match req["method"].as_str() {
                    Some("server_info") => json!({"info": {"network_id": id}}),
                    _ => json!({"engine_result": "tesSUCCESS", "tx_json": {}}),
                }})
            }));
            let rpc = RpcClient::connect(&url).unwrap();
            rpc.ensure_network(&net).await.unwrap();
            rpc.simulate_tx(json!({"TransactionType": "OfferCancel", "OfferSequence": 1}))
                .await
                .unwrap();
            let requests = server.await.unwrap().unwrap();
            assert_eq!(
                requests[1]["params"][0]["tx_json"].get("NetworkID"),
                expect.map(|n: u32| json!(n)).as_ref(),
                "{net:?} simulate"
            );
            let blob = crate::signing::with_network_id(rpc.network_id(), || {
                crate::signing::create_and_sign_offer_cancel(
                    &wallet,
                    &wallet.classic_address,
                    1,
                    crate::signing::SimulatedFill {
                        sequence: 2,
                        fee_drops: 12,
                        last_ledger_sequence: 99,
                    },
                )
            })
            .unwrap();
            let decoded = xrpl::core::binarycodec::decode(&blob).unwrap();
            assert_eq!(
                decoded.get("NetworkID").cloned(),
                expect.map(|n: u32| json!(n)),
                "{net:?} blob"
            );
        }
    }

    /// A lost submit reply is resolved through a `tx` lookup of the local hash: found, applied-
    /// with-failure, or an explicit unknown; never replayed.
    ///
    /// TC-351: lost submit reply → tx lookup, no replay
    /// Lost submit reply: one submit attempt only, then the local hash is looked up and the
    /// real outcome reported.
    ///
    /// TC-351: lost submit reply → applied failure
    /// Applied with a failure code after the reply was lost → error naming the code.
    ///
    /// TC-351: lost submit reply → explicit unknown
    /// Not found after the lookups → explicit unknown-outcome error carrying the hash.
    #[tokio::test]
    async fn lost_submit_reply_resolution() {
        // resolves via tx lookup without replaying
        let (url, server, seen) = lossy_node(json!({"validated": true,
            "meta": {"TransactionResult": "tesSUCCESS"}}))
        .await;
        let rpc = RpcClient::connect(&url).unwrap();
        let out = rpc.submit_signed_tx("120000").await.unwrap();
        assert_eq!(
            out.hash,
            "DC71B939905587CDF8410B02ACA9CC5E2BED966CC46C2D524EA08B62E2437A7D"
        );
        assert!(!out.queued);
        assert_eq!(*seen.lock().unwrap(), ["submit", "tx"]);
        server.abort();

        // reports applied failure
        let (url, server, _) = lossy_node(json!({"validated": true,
            "meta": {"TransactionResult": "tecUNFUNDED_PAYMENT"}}))
        .await;
        let rpc = RpcClient::connect(&url).unwrap();
        let err = rpc
            .submit_signed_tx("120000")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("tecUNFUNDED_PAYMENT"), "{err}");
        server.abort();

        // not found is explicit unknown
        let (url, server, seen) = lossy_node(json!({"error": "txnNotFound", "error_code": 29,
                "error_message": "Transaction not found."}))
        .await;
        let rpc = RpcClient::connect(&url).unwrap();
        let err = rpc
            .submit_signed_tx("120000")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("outcome unknown"), "{err}");
        assert!(err.contains("DC71B939905587CD"), "{err}");
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|m| *m == "submit")
                .count(),
            1
        );
        server.abort();
    }

    /// Submit `120000` to a node that answers `submit` with `submit_reply` and `tx` with
    /// `tx_reply`; returns the outcome and the methods it received.
    async fn submit_against(
        submit_reply: Value,
        tx_reply: Value,
    ) -> (color_eyre::Result<SubmitOutcome>, Vec<String>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let server = tokio::spawn(crate::test_support::rpc_mock::serve_raw(
            listener,
            16,
            move |req| {
                let method = req["method"].as_str().unwrap_or_default();
                log.lock().unwrap().push(method.to_string());
                let reply = if method == "submit" {
                    &submit_reply
                } else {
                    &tx_reply
                };
                json!({ "result": reply })
            },
        ));
        let out = RpcClient::connect(&url)
            .unwrap()
            .submit_signed_tx("120000")
            .await;
        server.abort();
        let seen = seen.lock().unwrap().clone();
        (out, seen)
    }

    /// TC-382: a submit reply that does not settle the outcome is not reported as final
    /// An engine failure the node kept (`accepted`) names the hash and warns before a resend; one
    /// it dropped stays a plain failure. A forwarding, internal or overload error is resolved like a lost
    /// reply, through one `tx` lookup of the local hash; other node errors stay final.
    #[tokio::test]
    async fn unsettled_submit_reply_is_not_final() {
        const HASH: &str = "DC71B939905587CDF8410B02ACA9CC5E2BED966CC46C2D524EA08B62E2437A7D";
        let not_found = json!({"error": "txnNotFound", "error_code": 29,
            "error_message": "Transaction not found."});
        let applied = json!({"validated": true, "meta": {"TransactionResult": "tesSUCCESS"}});

        for (code, accepted, warns) in [
            ("tecPATH_DRY", json!(true), true),
            ("terPRE_SEQ", json!(true), true),
            ("tefALREADY", json!(true), true),
            ("tecPATH_DRY", Value::Null, true),
            ("temBAD_AMOUNT", json!(false), false),
        ] {
            let reply = json!({"engine_result": code, "accepted": accepted});
            let (out, seen) = submit_against(reply, not_found.clone()).await;
            let err = out.unwrap_err().to_string();
            assert!(err.contains(&format!("submit failed: {code}")), "{err}");
            assert_eq!(err.contains(HASH), warns, "{code}: {err}");
            assert_eq!(err.contains("before resending"), warns, "{code}: {err}");
            assert_eq!(seen, ["submit"], "{code}");
        }

        for token in [
            "connectionError",
            "requestError",
            "timeout",
            "invalidResponse",
            "failedToForward",
            "internalSubmit",
            "internalJson",
            "tooBusy",
            "slowDown",
            "noNetwork",
            "noCurrent",
            "notSynced",
            "amendmentBlocked",
        ] {
            let reply = json!({"error": token, "error_message": "m"});
            let (out, seen) = submit_against(reply.clone(), applied.clone()).await;
            assert_eq!(out.expect(token).hash, HASH);
            assert_eq!(seen, ["submit", "tx"], "{token}");

            let (out, seen) = submit_against(reply, not_found.clone()).await;
            let err = out.unwrap_err().to_string();
            assert!(err.contains("outcome unknown"), "{token}: {err}");
            assert!(err.contains(HASH), "{token}: {err}");
            assert_eq!(seen.iter().filter(|m| *m == "submit").count(), 1);
        }

        // An unusable HTTP reply: the error is typed and carries no part of the body.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0_u8; 8192]).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 14\r\nConnection: close\r\n\r\n<html>gateway<")
                    .await;
            }
        });
        let rpc = RpcClient::connect(&url).unwrap();
        let err = rpc.submit_signed_tx("120000").await.unwrap_err();
        server.abort();
        let unsettled = err.downcast_ref::<UnsettledSubmit>().expect("typed");
        assert_eq!(unsettled.hash, HASH);
        assert!(unsettled.cause.contains("502"), "{err}");
        assert!(!unsettled.cause.contains("gateway<"), "{err}");

        let reply = json!({"error": "invalidTransaction", "error_message": "m"});
        let (out, seen) = submit_against(reply, applied).await;
        assert!(out.is_err());
        assert_eq!(seen, ["submit"]);
    }
}
