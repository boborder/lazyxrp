use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use tracing::warn;

use crate::action::Action;
use crate::network::Network;

use super::client::{RPC_TIMEOUT, RpcClient};
use super::format::path_find_snapshot;
use super::submit::*;
use super::types::{BookPair, OracleId, PollCommand, PollContext};
use super::util::next_backoff_secs;

pub fn start_poll_task(
    ctx: PollContext,
    refresh_rx: UnboundedReceiver<PollCommand>,
    poll_trigger_rx: UnboundedReceiver<()>,
    action_tx: UnboundedSender<Action>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(drive_poll_loop(
        ctx,
        refresh_rx,
        poll_trigger_rx,
        action_tx,
        cancel,
    ))
}

const MIN_POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Floor for the configured poll interval: a 0/tiny value must not hammer the node.
const MIN_TICK_INTERVAL: Duration = Duration::from_millis(500);
/// Status-bar price refresh; slow because it is a glanceable figure, not the order book.
const PRICE_POLL_INTERVAL: Duration = Duration::from_secs(90);

/// Tab indices mirrored from `app::TAB_TITLES` (Overview, Account, Market, Assets).
pub(crate) const TAB_OVERVIEW: usize = 0;
pub(crate) const TAB_ACCOUNT: usize = 1;
pub(crate) const TAB_MARKET: usize = 2;
pub(crate) const TAB_ASSETS: usize = 3;

/// Failed-poll backoff: the escalating delay and the instant its window closes.
/// The XRPL poll and the Flare batch each keep their own, on the same schedule.
#[derive(Default)]
struct Backoff {
    secs: u64,
    until: Option<Instant>,
}

impl Backoff {
    /// Reset on success; on failure escalate via [`next_backoff_secs`] and arm a window
    /// observed by [`Backoff::is_active`].
    fn record(&mut self, succeeded: bool) {
        if succeeded {
            *self = Self::default();
        } else {
            self.secs = next_backoff_secs(self.secs);
            self.until = Some(Instant::now() + Duration::from_secs(self.secs));
        }
    }

    fn is_active(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() < until)
    }
}

fn drain_poll_trigger_burst(rx: &mut UnboundedReceiver<()>) {
    while rx.try_recv().is_ok() {}
}

pub(crate) fn action_from_account_tx_result(
    result: Result<crate::xrpl::types::AccountTxPage, color_eyre::Report>,
    append: bool,
) -> Action {
    let history = |page: crate::xrpl::types::AccountTxPage| {
        if append {
            Action::XrplTxHistoryAppend(page.rows, page.marker)
        } else {
            Action::XrplTxHistory(page.rows, page.marker)
        }
    };
    match result {
        Ok(page) => history(page),
        // `RpcClient::account_tx` already maps not-found to an empty page.
        Err(e) => Action::XrplError(format!("account_tx: {e}")),
    }
}

/// `account_tx` page fetch with the shared timeout/error handling; used by the
/// `TxHistory` and `TxHistoryMore` poll commands.
async fn dispatch_account_tx(
    rpc: &RpcClient,
    watch_address: &str,
    marker: Option<serde_json::Value>,
    append: bool,
    action_tx: &UnboundedSender<Action>,
) {
    match tokio::time::timeout(RPC_TIMEOUT, rpc.account_tx(watch_address, 20, marker)).await {
        Ok(result) => {
            send_action(action_tx, action_from_account_tx_result(result, append));
        }
        Err(_) => {
            send_action(action_tx, Action::XrplError("account_tx: timeout".into()));
        }
    }
}

struct PollBatchInputs<'a> {
    rpc: &'a RpcClient,
    watch_address: &'a str,
    book_pair: &'a BookPair,
    oracles: &'a [OracleId],
    oracle_pairs: &'a [crate::xrpl::OraclePricePair],
    flare_rpc_url: Option<&'a str>,
    flare_feeds: &'a [String],
    /// `[flare] display` — Off skips FTSO/FXRP read fetches.
    flare_display: crate::config::FlareDisplay,
    flare_wallet_address: Option<&'a str>,
    /// XRPL account whose Smart Account is read: the signing account, else the watched one.
    smart_account_owner: &'a str,
    flare_fassets_execute: bool,
    flare_evm_key_set: bool,
    /// When the signing seed matches `watch_address`, `poll_wallet_overview` fetches `account_tx` once.
    skip_account_tx: bool,
    active_tab: usize,
}

/// `amm_info` for the configured book pair (`Market` tab AMM panel). No pool for the pair
/// (`actNotFound`) is `Ok(None)`, not an error: it must not flag the status bar every poll.
async fn fetch_amm_info(
    rpc: &RpcClient,
    book_pair: &BookPair,
) -> Result<color_eyre::Result<Option<crate::xrpl::types::AmmSummary>>, tokio::time::error::Elapsed>
{
    let res = tokio::time::timeout(
        RPC_TIMEOUT,
        rpc.amm_info(
            "XRP",
            None,
            book_pair.pays_currency(),
            book_pair.pays_issuer(),
        ),
    )
    .await?;
    Ok(match res {
        Ok(s) => Ok(Some(s)),
        Err(e) if super::parse::is_not_found(&e) => Ok(None),
        Err(e) => Err(e),
    })
}

/// `None` when `skip`, else the future bounded by [`RPC_TIMEOUT`].
async fn maybe_timed<F: std::future::Future>(
    skip: bool,
    fut: F,
) -> Option<Result<F::Output, tokio::time::error::Elapsed>> {
    if skip {
        return None;
    }
    Some(tokio::time::timeout(RPC_TIMEOUT, fut).await)
}

async fn poll_batch(
    inputs: PollBatchInputs<'_>,
    action_tx: &UnboundedSender<Action>,
    flare_backoff: &mut Backoff,
) -> bool {
    // Concurrent groups: a batch occupies the loop for at most one RPC_TIMEOUT.
    let (xrpl_succeeded, oracle_succeeded, ()) = tokio::join!(
        poll_xrpl(&inputs, action_tx),
        poll_oracle_prices(&inputs, action_tx),
        poll_flare(&inputs, action_tx, flare_backoff),
    );
    xrpl_succeeded || oracle_succeeded
}

/// The XRPL reads for the active tab, fetched together; true when any of them succeeded.
async fn poll_xrpl(inputs: &PollBatchInputs<'_>, action_tx: &UnboundedSender<Action>) -> bool {
    let PollBatchInputs {
        rpc,
        watch_address,
        book_pair,
        skip_account_tx,
        active_tab,
        ..
    } = *inputs;
    let skip_market = active_tab != TAB_MARKET;
    let skip_account_tx = skip_account_tx || active_tab != TAB_ACCOUNT;
    let skip_assets = active_tab != TAB_ASSETS;
    let skip_lines = active_tab != TAB_MARKET;
    let dest_amount = (!skip_market).then(|| book_pair.path_find_destination_amount_preview());
    let (
        server_info_result,
        dunl_result,
        fee_result,
        account_info_result,
        book_offers_result,
        path_find_result,
        amm_info_result,
        account_nfts_result,
        trust_lines_result,
        account_tx_result,
    ) = tokio::join!(
        tokio::time::timeout(RPC_TIMEOUT, rpc.server_info()),
        tokio::time::timeout(RPC_TIMEOUT, rpc.fetch_xrplf_dunl()),
        tokio::time::timeout(RPC_TIMEOUT, rpc.fee()),
        tokio::time::timeout(RPC_TIMEOUT, rpc.account_info(watch_address)),
        maybe_timed(
            skip_market,
            rpc.book_offers(
                "XRP",
                None,
                book_pair.pays_currency(),
                book_pair.pays_issuer(),
                book_pair.limit,
            ),
        ),
        async {
            // `dest_amount` is `None` exactly when the market is skipped.
            let dest_amount = dest_amount.as_ref()?;
            Some(
                tokio::time::timeout(
                    RPC_TIMEOUT,
                    rpc.ripple_path_find(watch_address, watch_address, dest_amount, None),
                )
                .await,
            )
        },
        async {
            if skip_market {
                None
            } else {
                Some(fetch_amm_info(rpc, book_pair).await)
            }
        },
        maybe_timed(skip_assets, rpc.account_nfts_first_page(watch_address)),
        maybe_timed(skip_lines, rpc.account_lines_first_page(watch_address)),
        maybe_timed(skip_account_tx, rpc.account_tx(watch_address, 20, None)),
    );
    let mut any_rpc_succeeded = false;
    macro_rules! send_rpc_outcome {
        ($result:expr, $ok_action:expr, $label:literal) => {
            any_rpc_succeeded |= send_timed(action_tx, $label, $result, $ok_action)
        };
    }
    send_rpc_outcome!(
        server_info_result,
        |v| Action::XrplServerInfo(Box::new(v)),
        "server_info"
    );
    // dUNL is a different host (unl.xrplf.org): its outcome must not key the
    // XRPL RPC backoff below — excluded from `any_rpc_succeeded`.
    send_timed(action_tx, "dUNL", dunl_result, Action::XrplDunl);
    send_rpc_outcome!(fee_result, Action::XrplFee, "fee");
    any_rpc_succeeded |= send_account_info(action_tx, account_info_result);
    if let Some(book_offers_result) = book_offers_result {
        send_rpc_outcome!(book_offers_result, Action::XrplBookOffers, "book_offers");
    }
    if let Some(path_find_result) = path_find_result {
        send_rpc_outcome!(
            path_find_result,
            |v| Action::XrplPathFind(path_find_snapshot(&v, &book_pair.quote)),
            "ripple_path_find"
        );
    }
    if let Some(amm_info_result) = amm_info_result {
        send_rpc_outcome!(
            amm_info_result,
            |v| Action::XrplAmmInfo(v.map(Box::new)),
            "amm_info"
        );
    }
    if let Some(account_nfts_result) = account_nfts_result {
        send_rpc_outcome!(account_nfts_result, Action::XrplAccountNfts, "account_nfts");
    }
    if let Some(trust_lines_result) = trust_lines_result {
        send_rpc_outcome!(trust_lines_result, Action::XrplTrustLines, "account_lines");
    }
    if let Some(account_tx_result) = account_tx_result {
        match account_tx_result {
            Ok(result) => {
                let action = action_from_account_tx_result(result, false);
                if matches!(
                    action,
                    Action::XrplTxHistory(_, _) | Action::XrplTxHistoryAppend(_, _)
                ) {
                    any_rpc_succeeded = true;
                }
                send_action(action_tx, action);
            }
            Err(_) => {
                send_action(action_tx, Action::XrplError("account_tx: timeout".into()));
            }
        }
    }
    any_rpc_succeeded
}

/// Opt-in `get_aggregate_price` for each configured pair; true when at least one price arrived.
async fn poll_oracle_prices(
    inputs: &PollBatchInputs<'_>,
    action_tx: &UnboundedSender<Action>,
) -> bool {
    let PollBatchInputs {
        rpc,
        oracles,
        oracle_pairs,
        ..
    } = *inputs;
    if oracles.is_empty() || oracle_pairs.is_empty() {
        return false;
    }
    let futs: Vec<_> = oracle_pairs
        .iter()
        .map(|pair| async move {
            let result = tokio::time::timeout(
                RPC_TIMEOUT,
                rpc.get_aggregate_price(oracles, &pair.base_asset, &pair.quote_asset),
            )
            .await;
            (pair, result)
        })
        .collect();
    let results = futures::future::join_all(futs).await;
    let mut prices = Vec::new();
    for (pair, result) in results {
        let label = format!(
            "get_aggregate_price({}/{})",
            pair.base_asset, pair.quote_asset
        );
        match result {
            Ok(Ok(price)) => {
                prices.push(price);
            }
            Ok(Err(e)) => send_action(action_tx, Action::XrplError(format!("{label}: {e}"))),
            Err(_) => send_action(action_tx, Action::XrplError(format!("{label}: timeout"))),
        }
    }
    let any_succeeded = !prices.is_empty();
    if any_succeeded {
        send_action(action_tx, Action::XrplOraclePrices(prices));
    }

    any_succeeded
}

/// FTSO + FXRP AssetManager are shown on Overview; skip when another tab is
/// focused or a flare-specific backoff window is open. Failures stay
/// non-fatal (warn only) so XRPL polling continues; flare health never
/// feeds the XRPL backoff decision.
async fn poll_flare(
    inputs: &PollBatchInputs<'_>,
    action_tx: &UnboundedSender<Action>,
    flare_backoff: &mut Backoff,
) {
    let PollBatchInputs {
        flare_rpc_url,
        flare_feeds,
        flare_display,
        flare_wallet_address,
        smart_account_owner,
        flare_fassets_execute,
        flare_evm_key_set,
        active_tab,
        ..
    } = *inputs;
    if active_tab != TAB_OVERVIEW
        || flare_display == crate::config::FlareDisplay::Off
        || flare_backoff.is_active()
    {
        return;
    }
    let Some(flare_rpc) = flare_rpc_url else {
        return;
    };
    // Concurrent: worst-case arm occupancy is one RPC_TIMEOUT, not four.
    let (ftso_result, mint_result, smart_result, wallet_result) = tokio::join!(
        tokio::time::timeout(
            RPC_TIMEOUT,
            crate::flare::fetch_ftso_prices(flare_rpc, flare_feeds),
        ),
        tokio::time::timeout(
            RPC_TIMEOUT,
            crate::flare::fetch_fxrp_direct_mint_info(flare_rpc),
        ),
        maybe_timed(
            smart_account_owner.trim().is_empty(),
            crate::flare::fetch_smart_account_info(flare_rpc, smart_account_owner),
        ),
        async {
            let wallet_addr = flare_wallet_address?;
            Some(
                tokio::time::timeout(
                    RPC_TIMEOUT,
                    crate::flare::fetch_flare_wallet_balance(
                        flare_rpc,
                        wallet_addr,
                        flare_fassets_execute,
                        flare_evm_key_set,
                    ),
                )
                .await,
            )
        },
    );

    let mut flare_ok = false;
    match ftso_result {
        Ok(Ok(prices)) if !prices.is_empty() => {
            flare_ok = true;
            send_action(action_tx, Action::FlareOraclePrices(prices));
        }
        Ok(Ok(_)) => warn!("flare ftso fetch returned no feeds (non-fatal)"),
        Ok(Err(e)) => warn!(?e, "flare ftso fetch failed (non-fatal)"),
        Err(_) => warn!("flare ftso fetch timed out (non-fatal)"),
    }
    match mint_result {
        Ok(Ok(info)) => {
            flare_ok = true;
            send_action(action_tx, Action::FxrpDirectMintInfo(Box::new(info)));
        }
        Ok(Err(e)) => warn!(?e, "fxrp direct mint fetch failed (non-fatal)"),
        Err(_) => warn!("fxrp direct mint fetch timed out (non-fatal)"),
    }
    match smart_result {
        Some(Ok(Ok(info))) => {
            flare_ok = true;
            send_action(action_tx, Action::SmartAccountInfo(Box::new(info)));
        }
        Some(Ok(Err(e))) => warn!(?e, "smart account fetch failed (non-fatal)"),
        Some(Err(_)) => warn!("smart account fetch timed out (non-fatal)"),
        None => {}
    }
    match wallet_result {
        Some(Ok(Ok(summary))) => {
            flare_ok = true;
            send_action(action_tx, Action::FlareWalletBalance(Box::new(summary)));
        }
        Some(Ok(Err(e))) => warn!(?e, "flare wallet fetch failed (non-fatal)"),
        Some(Err(_)) => warn!("flare wallet fetch timed out (non-fatal)"),
        None => {}
    }

    // Flare-only cooldown: escalate on total failure, reset on any success.
    // Independent state from the XRPL backoff (same schedule).
    flare_backoff.record(flare_ok);
    // Health visibility: a total flare failure arms the status-bar flare
    // dot; the next successful flare fetch clears it.
    if !flare_ok {
        send_action(action_tx, Action::FlareFetchFailed);
    }
}

async fn poll_wallet_overview(
    rpc: &RpcClient,
    seed_address: &str,
    include_tx_history: bool,
    action_tx: &UnboundedSender<Action>,
) -> bool {
    if !include_tx_history {
        return match tokio::time::timeout(RPC_TIMEOUT, rpc.account_info(seed_address)).await {
            Ok(Ok(acc)) => {
                send_action(action_tx, Action::XrplWalletOverview(Some(acc)));
                true
            }
            Ok(Err(e)) if super::parse::is_account_not_found(&e) => {
                send_action(action_tx, Action::XrplWalletOverview(None));
                true
            }
            Ok(Err(e)) => {
                send_action(
                    action_tx,
                    Action::XrplError(format!("wallet_overview: {e}")),
                );
                false
            }
            Err(_) => {
                send_action(
                    action_tx,
                    Action::XrplError("wallet_overview: timeout".into()),
                );
                false
            }
        };
    }
    match tokio::time::timeout(RPC_TIMEOUT, rpc.account_overview(seed_address)).await {
        Ok(Ok((acc, txs, marker))) => {
            let page = crate::xrpl::types::AccountTxPage { rows: txs, marker };
            let tx_action = action_from_account_tx_result(Ok(page), false);
            send_action(action_tx, Action::XrplWalletOverview(acc));
            send_action(action_tx, tx_action);
            true
        }
        Ok(Err(e)) => {
            send_action(
                action_tx,
                Action::XrplError(format!("wallet_overview: {e}")),
            );
            false
        }
        Err(_) => {
            send_action(
                action_tx,
                Action::XrplError("wallet_overview: timeout".into()),
            );
            false
        }
    }
}

/// Build an error action with typed connectivity variants where the app/status bar need them.
fn xrpl_error(label: &str, detail: impl std::fmt::Display) -> Action {
    let message = format!("{label}: {detail}");
    match label {
        "server_info" => Action::XrplServerInfoError(message),
        "rpc init failed" => Action::XrplRpcInitError(message),
        _ => Action::XrplError(message),
    }
}

/// `account_info` outcome; an unfunded account (`actNotFound`) is `XrplAccountNotFound`,
/// not an error, so the panel can say so instead of loading forever.
fn send_account_info(
    action_tx: &UnboundedSender<Action>,
    result: Result<
        color_eyre::Result<crate::xrpl::types::AccountSummary>,
        tokio::time::error::Elapsed,
    >,
) -> bool {
    if let Ok(Err(e)) = &result
        && super::parse::is_account_not_found(e)
    {
        send_action(action_tx, Action::XrplAccountNotFound);
        return true;
    }
    send_timed(action_tx, "account_info", result, |v| {
        Action::XrplAccount(Box::new(v))
    })
}

/// Sends the outcome of a timed RPC as an action; returns whether it succeeded.
fn send_timed<T, F>(
    action_tx: &UnboundedSender<Action>,
    label: &str,
    result: Result<color_eyre::Result<T>, tokio::time::error::Elapsed>,
    ok_action: F,
) -> bool
where
    F: FnOnce(T) -> Action,
{
    let (action, ok) = match result {
        Ok(Ok(value)) => (ok_action(value), true),
        Ok(Err(e)) => (xrpl_error(label, e), false),
        Err(_) => (xrpl_error(label, "timeout"), false),
    };
    send_action(action_tx, action);
    ok
}

async fn execute_scheduled_poll(
    rpc: &RpcClient,
    inputs: PollBatchInputs<'_>,
    seed_address: Option<&str>,
    active_tab: usize,
    action_tx: &UnboundedSender<Action>,
    backoff: &mut Backoff,
    flare_backoff: &mut Backoff,
) -> Instant {
    // Overlap wallet overview with the main batch (same RpcClient, independent RPCs).
    let include_tx_history = seed_address == Some(inputs.watch_address);
    let wallet_fut = async {
        match seed_address {
            Some(addr) if active_tab == TAB_ACCOUNT => {
                poll_wallet_overview(rpc, addr, include_tx_history, action_tx).await
            }
            _ => false,
        }
    };
    let (batch_succeeded, wallet_overview_succeeded) =
        tokio::join!(poll_batch(inputs, action_tx, flare_backoff), wallet_fut);
    backoff.record(batch_succeeded || wallet_overview_succeeded);
    Instant::now()
}

/// A write carries the XRPL network it was composed on. A network switch rebinds the RPC client
/// while the command may still be queued, so a write dequeued after one would be signed for a
/// different network than the user saw: refuse it with the command's own error (nothing signed).
fn stale_write_refusal(cmd: &PollCommand, active: Network) -> Option<Action> {
    let (composed, err): (Network, fn(String) -> Action) = match cmd {
        PollCommand::AccountSetSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "AccountSet",
            msg,
        }),
        PollCommand::PaymentSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "Payment",
            msg,
        }),
        PollCommand::FxrpDirectMintPayment(p) => (p.network, |msg| Action::SubmitErr {
            label: "FXRP Mint",
            msg,
        }),
        PollCommand::FxrpExecuteDirectMint(p) => (p.network, |msg| Action::SubmitErr {
            label: "FXRP Execute",
            msg,
        }),
        PollCommand::SmartAccountInstruction(p) => (p.network, |msg| Action::SubmitErr {
            label: "Smart Account",
            msg,
        }),
        PollCommand::SetRegularKeySubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "SetRegularKey",
            msg,
        }),
        PollCommand::EscrowCreateSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "EscrowCreate",
            msg,
        }),
        PollCommand::EscrowCloseSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "Escrow",
            msg,
        }),
        PollCommand::AmmDepositSubmit(p) => {
            (p.network, |msg| Action::SubmitErr { label: "AMM", msg })
        }
        PollCommand::AmmWithdrawSubmit(p) => {
            (p.network, |msg| Action::SubmitErr { label: "AMM", msg })
        }
        PollCommand::AccountDeleteSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "AccountDelete",
            msg,
        }),
        PollCommand::GenericTx(p) => (p.network, |msg| Action::SubmitErr {
            label: "Transaction",
            msg,
        }),
        PollCommand::OfferCreateSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "OfferCreate",
            msg,
        }),
        PollCommand::OfferCancelSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "OfferCancel",
            msg,
        }),
        PollCommand::TrustSetSubmit(p) => (p.network, |msg| Action::SubmitErr {
            label: "TrustSet",
            msg,
        }),
        // Exhaustive on purpose: a new command must pick a side. These sign nothing.
        PollCommand::Account
        | PollCommand::Book
        | PollCommand::Nfts
        | PollCommand::Lines
        | PollCommand::LedgerObjects
        | PollCommand::TxHistory
        | PollCommand::TxHistoryMore(_)
        | PollCommand::AccountOffers
        | PollCommand::AccountEscrows
        | PollCommand::PaymentQuote(_)
        | PollCommand::GenerateWalletKeys => return None,
    };
    (composed != active).then(|| {
        err(format!(
            "network changed from {} to {} since this was composed; nothing was signed, reopen the form",
            composed.display_name(),
            active.display_name()
        ))
    })
}

/// Drive `work` (which must own the sender of `rx`, so `rx` closes when it finishes) and forward
/// each action as it arrives, dropping it once the network moved off `network`: a read against the
/// old network must not overwrite the new network's panels, and one slow RPC must not hold back
/// the rest of the results.
async fn forward_if_current<F: std::future::Future>(
    network_watch: &tokio::sync::watch::Receiver<Network>,
    network: Network,
    action_tx: &UnboundedSender<Action>,
    mut rx: UnboundedReceiver<Action>,
    work: F,
) -> F::Output {
    let forward = async {
        while let Some(action) = rx.recv().await {
            if *network_watch.borrow() == network {
                send_action(action_tx, action);
            }
        }
    };
    tokio::join!(work, forward).0
}

/// Commands that only read network state for a panel; their results are dropped after a network
/// switch. Writes always report their outcome, and a quote or key generation answers a form.
fn is_panel_read(cmd: &PollCommand) -> bool {
    // Exhaustive on purpose: a new command must pick a side.
    match cmd {
        PollCommand::Account
        | PollCommand::Book
        | PollCommand::Nfts
        | PollCommand::Lines
        | PollCommand::LedgerObjects
        | PollCommand::TxHistory
        | PollCommand::TxHistoryMore(_)
        | PollCommand::AccountOffers
        | PollCommand::AccountEscrows => true,
        PollCommand::AccountSetSubmit(_)
        | PollCommand::PaymentSubmit(_)
        | PollCommand::FxrpDirectMintPayment(_)
        | PollCommand::FxrpExecuteDirectMint(_)
        | PollCommand::SmartAccountInstruction(_)
        | PollCommand::SetRegularKeySubmit(_)
        | PollCommand::EscrowCreateSubmit(_)
        | PollCommand::EscrowCloseSubmit(_)
        | PollCommand::AmmDepositSubmit(_)
        | PollCommand::AmmWithdrawSubmit(_)
        | PollCommand::AccountDeleteSubmit(_)
        | PollCommand::GenericTx(_)
        | PollCommand::OfferCreateSubmit(_)
        | PollCommand::OfferCancelSubmit(_)
        | PollCommand::PaymentQuote(_)
        | PollCommand::TrustSetSubmit(_)
        | PollCommand::GenerateWalletKeys => false,
    }
}

/// What one scheduled poll reads, taken from the task's settings for the active tab.
fn batch_inputs<'a>(
    ctx: &'a PollContext,
    rpc: &'a RpcClient,
    active_tab: usize,
) -> PollBatchInputs<'a> {
    PollBatchInputs {
        rpc,
        watch_address: &ctx.watch_address,
        book_pair: &ctx.book_pair,
        oracles: &ctx.oracles,
        oracle_pairs: &ctx.oracle_pairs,
        flare_rpc_url: ctx.flare_rpc_url.as_deref(),
        flare_feeds: &ctx.flare_feeds,
        flare_display: ctx.flare_display,
        flare_wallet_address: ctx.flare_wallet_address.as_deref(),
        smart_account_owner: ctx.seed_address.as_deref().unwrap_or(&ctx.watch_address),
        flare_fassets_execute: ctx.flare_fassets_execute,
        flare_evm_key_set: ctx.flare_evm_key.is_some(),
        skip_account_tx: ctx.seed_address.as_deref() == Some(ctx.watch_address.as_str()),
        active_tab,
    }
}

async fn drive_poll_loop(
    mut ctx: PollContext,
    mut refresh_rx: UnboundedReceiver<PollCommand>,
    mut poll_trigger_rx: UnboundedReceiver<()>,
    action_tx: UnboundedSender<Action>,
    cancel: CancellationToken,
) {
    // Wrapped in an async RwLock so the network-switch arm can swap the client
    // mid-loop; read guards are Send and safe across awaits.
    let rpc_cell = tokio::sync::RwLock::new(match RpcClient::connect(&ctx.rpc_url) {
        Ok(rpc) => rpc,
        Err(err) => {
            send_action(
                &action_tx,
                Action::XrplRpcInitError(format!("rpc init failed: {err}")),
            );
            return;
        }
    });
    let mut current_network = *ctx.network_watch.borrow();
    let mut backoff = Backoff::default();
    let mut flare_backoff = Backoff::default();
    let mut tick = tokio::time::interval(ctx.poll_interval.max(MIN_TICK_INTERVAL));
    let mut price_tick = tokio::time::interval(PRICE_POLL_INTERVAL);
    // A slow poll must push the next one back, not trigger a catch-up burst of RPC calls.
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    price_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_poll: Option<Instant> = None;
    // `watch::Receiver::changed()` returns Err immediately and forever once the sender is
    // dropped: without this gate the arm below would spin the loop at 100% CPU (ws.rs has
    // the same guard).
    let mut watching_network = true;
    // Shared by the interval and trigger arms: one scheduled poll against the live client.
    // Results are forwarded as they arrive (see `forward_if_current`). Quit aborts it: only
    // in-flight commands get the shutdown grace.
    macro_rules! scheduled_poll {
        () => {{
            let rpc = &*rpc_cell.read().await;
            let active_tab = *ctx.tab_watch.borrow();
            let (batch_tx, batch_rx) = tokio::sync::mpsc::unbounded_channel();
            // Boxed (here and for `run_command` below): inlined, these futures overflow a
            // 2 MiB tokio worker stack in debug builds.
            let poll = async {
                let batch_tx = batch_tx;
                Box::pin(execute_scheduled_poll(
                    rpc,
                    batch_inputs(&ctx, rpc, active_tab),
                    ctx.seed_address.as_deref(),
                    active_tab,
                    &batch_tx,
                    &mut backoff,
                    &mut flare_backoff,
                ))
                .await
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                finished = forward_if_current(
                    &ctx.network_watch,
                    current_network,
                    &action_tx,
                    batch_rx,
                    poll,
                ) => last_poll = Some(finished),
            }
        }};
    }
    loop {
        tokio::select! {
            // Checked first so a queued submit never starts after quit.
            biased;
            _ = cancel.cancelled() => return,
            network_res = ctx.network_watch.changed(), if watching_network => {
                if network_res.is_err() {
                    watching_network = false;
                    continue;
                }
                let new_network = *ctx.network_watch.borrow();
                if new_network == current_network {
                    continue;
                }
                // A custom RPC stays bound; only the panels NetworkChange cleared need reloading.
                if !ctx.custom_rpc {
                    match RpcClient::connect(new_network.rpc_url()) {
                        Ok(new_rpc) => {
                            *rpc_cell.write().await = new_rpc;
                            backoff = Backoff::default();
                            warn!(network = ?new_network, "rpc client rebound");
                        }
                        Err(err) => {
                            warn!(?err, "rpc reconnect after network switch failed");
                            send_action(
                                &action_tx,
                                Action::XrplRpcInitError(format!(
                                    "rpc reconnect to {} failed: {err}",
                                    new_network.display_name()
                                )),
                            );
                            continue;
                        }
                    }
                }
                current_network = new_network;
                last_poll = None;
                // NetworkChange cleared the status-bar price; refetch it now, not in 90 s.
                price_tick.reset_immediately();
                send_action(&action_tx, Action::RefreshAccount);
                send_action(&action_tx, Action::RefreshBook);
                send_action(&action_tx, Action::RefreshNfts);
                send_action(&action_tx, Action::RefreshLines);
                send_action(&action_tx, Action::RefreshTxHistory);
                send_action(&action_tx, Action::RefreshLedgerObjects);
            }
            // Before the poll arms: with `MissedTickBehavior::Delay` a poll slower than the
            // interval leaves `tick` always ready, which would starve submits and quotes.
            Some(cmd) = refresh_rx.recv() => {
                // The network the client is bound to, not the watch value: a switch whose
                // arm has not run yet (or whose rebind failed) must still refuse the write.
                if let Some(refusal) = stale_write_refusal(&cmd, current_network) {
                    send_action(&action_tx, refusal);
                    continue;
                }
                if is_panel_read(&cmd) {
                    let (read_tx, read_rx) = tokio::sync::mpsc::unbounded_channel();
                    let read = async {
                        let read_tx = read_tx;
                        Box::pin(run_command(cmd, current_network, &ctx, &rpc_cell, &read_tx)).await
                    };
                    forward_if_current(&ctx.network_watch, current_network, &action_tx, read_rx, read)
                        .await;
                } else {
                    Box::pin(run_command(cmd, current_network, &ctx, &rpc_cell, &action_tx)).await;
                }
            }
            _ = tick.tick() => {
                if backoff.is_active() {
                    continue;
                }
                scheduled_poll!();
            }
            Some(()) = poll_trigger_rx.recv() => {
                drain_poll_trigger_burst(&mut poll_trigger_rx);
                if backoff.is_active() || last_poll.is_some_and(|last| last.elapsed() < MIN_POLL_INTERVAL) {
                    continue;
                }
                scheduled_poll!();
            }
            _ = price_tick.tick() => {
                if backoff.is_active() {
                    continue;
                }
                let price = tokio::time::timeout(
                    RPC_TIMEOUT,
                    rpc_cell.read().await.book_mid_price(&ctx.book_pair),
                )
                .await;
                if *ctx.network_watch.borrow() != current_network {
                    continue;
                }
                match price {
                    Ok(Ok(p)) => send_action(&action_tx, Action::BookMidPrice(p)),
                    Ok(Err(e)) => send_action(&action_tx, Action::XrplError(format!("price: {e}"))),
                    Err(_) => send_action(&action_tx, Action::XrplError("price: timeout".into())),
                };
            }
        }
    }
}

/// Run one queued command against the live client. A write holds `submit_lock` for its whole
/// account_info → simulate → sign → submit sequence so two writes never share a sequence number.
async fn run_command(
    cmd: PollCommand,
    network: Network,
    ctx: &PollContext,
    rpc_cell: &tokio::sync::RwLock<RpcClient>,
    action_tx: &UnboundedSender<Action>,
) {
    let watch_address = &ctx.watch_address;
    let signing_credential = ctx.signing_credential.as_ref();
    // One bounded read against the live client, reported as `ctor(value)` or an error action.
    macro_rules! read {
        ($label:literal, $call:expr, $ctor:expr) => {{
            send_timed(
                action_tx,
                $label,
                tokio::time::timeout(RPC_TIMEOUT, $call).await,
                $ctor,
            );
        }};
    }
    // A signing-account read, refused when no credential is configured.
    macro_rules! read_signer {
        ($label:literal, $call:ident, $ctor:expr) => {
            match ctx.seed_address.as_deref() {
                Some(addr) => read!($label, rpc_cell.read().await.$call(addr), $ctor),
                None => {
                    let reason = concat!($label, ": no signing credential");
                    send_action(action_tx, Action::XrplError(reason.into()));
                }
            }
        };
    }
    macro_rules! submit {
        ($submit_fn:ident, $params:expr) => {{
            let _guard = ctx.submit_lock.lock().await;
            $submit_fn(
                &*rpc_cell.read().await,
                &network,
                $params,
                action_tx,
                signing_credential,
            )
            .await
        }};
    }
    match cmd {
        PollCommand::Account => {
            let result = tokio::time::timeout(
                RPC_TIMEOUT,
                rpc_cell.read().await.account_info(watch_address),
            )
            .await;
            send_account_info(action_tx, result);
        }
        PollCommand::Book => read!(
            "book_offers",
            rpc_cell.read().await.book_offers(
                "XRP",
                None,
                ctx.book_pair.pays_currency(),
                ctx.book_pair.pays_issuer(),
                ctx.book_pair.limit,
            ),
            Action::XrplBookOffers
        ),
        PollCommand::Nfts => read!(
            "account_nfts",
            rpc_cell.read().await.account_nfts_first_page(watch_address),
            Action::XrplAccountNfts
        ),
        PollCommand::Lines => read!(
            "account_lines",
            rpc_cell
                .read()
                .await
                .account_lines_first_page(watch_address),
            Action::XrplTrustLines
        ),
        PollCommand::LedgerObjects => read!(
            "account_objects",
            rpc_cell.read().await.account_objects(watch_address),
            Action::XrplLedgerObjects
        ),
        PollCommand::TxHistory => {
            let rpc = rpc_cell.read().await;
            dispatch_account_tx(&rpc, watch_address, None, false, action_tx).await;
        }
        PollCommand::TxHistoryMore(marker) => {
            let rpc = rpc_cell.read().await;
            dispatch_account_tx(&rpc, watch_address, marker, true, action_tx).await;
        }
        PollCommand::AccountOffers => {
            read_signer!("account_offers", account_offers, Action::XrplAccountOffers)
        }
        PollCommand::AccountEscrows => {
            read_signer!(
                "account_escrows",
                account_escrows,
                Action::XrplAccountEscrows
            )
        }
        PollCommand::PaymentQuote(params) => {
            run_payment_quote(params, ctx.seed_address.as_deref(), rpc_cell, action_tx).await;
        }
        PollCommand::GenerateWalletKeys => {
            let action = match crate::signing::generate_wallet_keys_local() {
                Ok(result) => Action::GenerateWalletKeysOk(result),
                Err(e) => Action::SubmitErr {
                    label: "Keygen",
                    msg: format!("{e}"),
                },
            };
            send_action(action_tx, action);
        }
        PollCommand::FxrpDirectMintPayment(params) => {
            run_fxrp_direct_mint_payment(params, network, ctx, rpc_cell, action_tx).await;
        }
        PollCommand::SmartAccountInstruction(params) => {
            poll_smart_account_instruction(params, network, ctx, rpc_cell, action_tx).await;
        }
        PollCommand::FxrpExecuteDirectMint(params) => {
            submit_fxrp_execute_direct_mint(
                ctx.flare_rpc_url.as_deref(),
                ctx.flare_fassets_execute,
                ctx.flare_network,
                &ctx.flare_evm_key_env,
                ctx.flare_evm_key.as_ref(),
                params,
                action_tx,
            )
            .await;
        }
        PollCommand::AccountSetSubmit(params) => submit!(submit_account_set_transaction, params),
        PollCommand::PaymentSubmit(params) => submit!(submit_payment_transaction, params),
        PollCommand::SetRegularKeySubmit(params) => {
            submit!(submit_set_regular_key_transaction, params)
        }
        PollCommand::OfferCreateSubmit(params) => submit!(submit_offer_create_transaction, params),
        PollCommand::OfferCancelSubmit(params) => submit!(submit_offer_cancel_transaction, params),
        PollCommand::TrustSetSubmit(params) => submit!(submit_trust_set_transaction, params),
        PollCommand::EscrowCreateSubmit(params) => {
            submit!(submit_escrow_create_transaction, params)
        }
        PollCommand::EscrowCloseSubmit(params) => submit!(submit_escrow_close_transaction, params),
        PollCommand::AmmDepositSubmit(params) => submit!(submit_amm_deposit_transaction, params),
        PollCommand::AmmWithdrawSubmit(params) => submit!(submit_amm_withdraw_transaction, params),
        PollCommand::AccountDeleteSubmit(params) => {
            submit!(submit_account_delete_transaction, params)
        }
        PollCommand::GenericTx(params) => submit!(submit_generic_transaction, params),
    }
}

/// `ripple_path_find` quote for the Payment composer; the signing account is the source.
async fn run_payment_quote(
    params: crate::xrpl::PaymentQuoteParams,
    source: Option<&str>,
    rpc_cell: &tokio::sync::RwLock<RpcClient>,
    action_tx: &UnboundedSender<Action>,
) {
    let quote = match source {
        None => Err("no signing credential".into()),
        Some(source) => quote_payment(&*rpc_cell.read().await, source, params).await,
    };
    let action = match quote {
        Ok(spec) => Action::PaymentQuoteOk(spec),
        Err(e) => Action::PaymentQuoteErr(e),
    };
    send_action(action_tx, action);
}

/// FXRP Direct Mint Payment: re-verify the pinned terms on Flare, then sign and submit on XRPL.
async fn run_fxrp_direct_mint_payment(
    params: crate::xrpl::FxrpDirectMintPaymentParams,
    network: Network,
    ctx: &PollContext,
    rpc_cell: &tokio::sync::RwLock<RpcClient>,
    action_tx: &UnboundedSender<Action>,
) {
    let (flare_network, signing_credential) = (ctx.flare_network, ctx.signing_credential.as_ref());
    let PollContext {
        flare_rpc_url,
        flare_expected_core_vault,
        submit_lock,
        ..
    } = ctx;
    let _guard = submit_lock.lock().await;
    let fresh = match flare_rpc_url.as_deref() {
        Some(url) => tokio::time::timeout(
            RPC_TIMEOUT,
            crate::flare::verify_direct_mint_terms(url, &params),
        )
        .await
        .unwrap_or_else(|_| Err("Flare re-check before signing timed out".into())),
        None => Err("flare RPC URL not configured".into()),
    };
    match fresh {
        Err(e) => {
            send_action(
                action_tx,
                Action::SubmitErr {
                    label: "FXRP Mint",
                    msg: e,
                },
            );
        }
        Ok(()) => {
            submit_fxrp_direct_mint_payment(
                &*rpc_cell.read().await,
                &network,
                flare_network,
                params,
                flare_expected_core_vault.as_deref(),
                action_tx,
                signing_credential,
            )
            .await;
        }
    }
}

/// Smart Account instruction: re-verify the pinned terms on Flare, then sign and submit on XRPL.
async fn poll_smart_account_instruction(
    params: crate::xrpl::SmartAccountInstructionParams,
    network: Network,
    ctx: &PollContext,
    rpc_cell: &tokio::sync::RwLock<RpcClient>,
    action_tx: &UnboundedSender<Action>,
) {
    let (flare_network, signing_credential) = (ctx.flare_network, ctx.signing_credential.as_ref());
    let PollContext {
        flare_rpc_url,
        flare_expected_operator,
        submit_lock,
        ..
    } = ctx;
    let _guard = submit_lock.lock().await;
    let owner = signing_credential.and_then(|c| c.address().ok());
    let fresh = match (flare_rpc_url.as_deref(), owner) {
        (Some(url), Some(owner)) => tokio::time::timeout(
            RPC_TIMEOUT,
            crate::flare::verify_smart_account_terms(url, &owner, &params),
        )
        .await
        .unwrap_or_else(|_| Err("Flare re-check before signing timed out".into())),
        _ => Err("flare RPC URL or signing key not configured".into()),
    };
    match fresh {
        Err(e) => {
            send_action(
                action_tx,
                Action::SubmitErr {
                    label: "Smart Account",
                    msg: e,
                },
            );
        }
        Ok(()) => {
            submit_smart_account_instruction(
                &*rpc_cell.read().await,
                &network,
                flare_network,
                params,
                flare_expected_operator.as_deref(),
                action_tx,
                signing_credential,
            )
            .await;
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use super::*;

    /// TC-087: poll trigger burst drain
    #[test]
    fn drain_poll_trigger_burst_coalesces_pending_triggers() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        for _ in 0..3 {
            tx.send(()).expect("send trigger");
        }
        assert!(rx.try_recv().is_ok());
        drain_poll_trigger_burst(&mut rx);
        assert!(rx.try_recv().is_err());
    }

    /// Every command that signs, with the label of its error action.
    pub(crate) fn every_write(network: Network) -> [(&'static str, PollCommand); 15] {
        use crate::xrpl::types::*;
        let skip_mainnet_prompt = true;
        let s = String::new;
        [
            (
                "AccountSet",
                PollCommand::AccountSetSubmit(AccountSetSubmitParams {
                    set_flag: None,
                    clear_flag: None,
                    domain_ascii: s(),
                    tick_size: s(),
                    transfer_rate: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "Payment",
                PollCommand::PaymentSubmit(PaymentSubmitParams {
                    destination: s(),
                    amount: s(),
                    iou: None,
                    send_max: None,
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "FXRP Mint",
                PollCommand::FxrpDirectMintPayment(FxrpDirectMintPaymentParams {
                    core_vault_xrpl: s(),
                    min_fee_uba: 0,
                    fee_bips: 0,
                    executor_fee_uba: 0,
                    flare_recipient: s(),
                    amount_xrp: s(),
                    custom_memo: None,
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "FXRP Execute",
                PollCommand::FxrpExecuteDirectMint(FxrpExecuteDirectMintParams {
                    proof_json: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "Smart Account",
                PollCommand::SmartAccountInstruction(SmartAccountInstructionParams {
                    op: SmartAccountOp::Redeem { lots: 1 },
                    operator_xrpl: s(),
                    fee_drops: 0,
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "SetRegularKey",
                PollCommand::SetRegularKeySubmit(SetRegularKeySubmitParams {
                    regular_key: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "EscrowCreate",
                PollCommand::EscrowCreateSubmit(EscrowCreateSubmitParams {
                    destination: s(),
                    amount_xrp: s(),
                    finish_after: s(),
                    cancel_after: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "Escrow",
                PollCommand::EscrowCloseSubmit(EscrowCloseSubmitParams {
                    owner: s(),
                    offer_sequence: 1,
                    cancel: false,
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "AMM",
                PollCommand::AmmDepositSubmit(AmmDepositSubmitParams {
                    amount: s(),
                    amount2: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "AMM",
                PollCommand::AmmWithdrawSubmit(AmmWithdrawSubmitParams {
                    asset: s(),
                    asset2: s(),
                    lp_amount: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "AccountDelete",
                PollCommand::AccountDeleteSubmit(AccountDeleteSubmitParams {
                    destination: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "Transaction",
                PollCommand::GenericTx(GenericTxSubmitParams {
                    tx_type: s(),
                    fields: Default::default(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "OfferCreate",
                PollCommand::OfferCreateSubmit(OfferCreateSubmitParams {
                    taker_gets: s(),
                    taker_pays: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "OfferCancel",
                PollCommand::OfferCancelSubmit(OfferCancelSubmitParams {
                    offer_sequence: 1,
                    skip_mainnet_prompt,
                    network,
                }),
            ),
            (
                "TrustSet",
                PollCommand::TrustSetSubmit(TrustSetSubmitParams {
                    currency: s(),
                    issuer: s(),
                    limit: s(),
                    skip_mainnet_prompt,
                    network,
                }),
            ),
        ]
    }

    /// TC-350: stale write refused after network switch. Every write composed on one network is
    /// refused (nothing signed) when another is active at dequeue; the refusal is the command's
    /// own error action. Reads pass.
    #[test]
    fn stale_write_refusal_on_network_switch() {
        let network = Network::Testnet;
        for (expected, write) in &every_write(network) {
            assert!(
                stale_write_refusal(write, network).is_none(),
                "{expected}: same network"
            );
            match stale_write_refusal(write, Network::Mainnet) {
                Some(Action::SubmitErr { label, msg }) => {
                    assert_eq!(label, *expected);
                    assert!(msg.contains("TESTNET") && msg.contains("MAINNET"), "{msg}");
                }
                other => panic!("{expected} not refused: {other:?}"),
            }
        }
        assert!(stale_write_refusal(&PollCommand::Account, network).is_none());
    }

    /// Only `actNotFound` means an unactivated account; another not-found token is an error.
    #[test]
    fn account_info_not_found_only_for_act_not_found() {
        use crate::xrpl::parse::NodeError;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let node = |token: &str| {
            Ok(Err(color_eyre::Report::new(NodeError::new(
                token,
                19,
                format!("{token}."),
            ))))
        };
        send_account_info(&tx, node("actNotFound"));
        assert!(matches!(rx.try_recv(), Ok(Action::XrplAccountNotFound)));
        send_account_info(&tx, node("lgrNotFound"));
        assert!(matches!(rx.try_recv(), Ok(Action::XrplError(_))));
    }

    /// Scheduled polls slower than the interval keep `tick` ready forever; a queued command must
    /// still run (the command arm comes before the tick arm).
    /// Also guards the default 2 MiB worker stack: the poll loop's futures must stay boxed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queued_command_runs_while_scheduled_polls_are_slow() {
        use crate::test_support::rpc_mock;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        // Sequential and slow: every poll outlasts the 500 ms tick, yet succeeds
        // (an unactivated account), so no backoff skips a tick.
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 1000, |_| {
            std::thread::sleep(Duration::from_millis(300));
            serde_json::json!({"result": {"error": "actNotFound", "error_code": 19, "error_message": "x"}})
        }));
        let (_net_tx, network_watch) = tokio::sync::watch::channel(Network::Testnet);
        let (_tab_tx, tab_watch) = tokio::sync::watch::channel(TAB_ACCOUNT);
        let ctx = PollContext {
            rpc_url: url,
            custom_rpc: true,
            watch_address: "rWatch".into(),
            book_pair: BookPair {
                quote: "rIss".into(),
                quote_code: "USD".into(),
                issuer: "rIss".into(),
                limit: 10,
            },
            poll_interval: Duration::ZERO,
            seed_address: None,
            signing_credential: None,
            network_watch,
            tab_watch,
            oracles: vec![],
            oracle_pairs: vec![],
            flare_rpc_url: None,
            flare_feeds: vec![],
            flare_expected_core_vault: None,
            flare_fassets_execute: false,
            flare_network: Default::default(),
            flare_expected_operator: None,
            flare_display: Default::default(),
            flare_evm_key_env: crate::config::DEFAULT_FLARE_EVM_KEY_ENV.into(),
            flare_evm_key: None,
            flare_wallet_address: None,
            submit_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        };
        let (refresh_tx, refresh_rx) = mpsc::unbounded_channel();
        let (_trigger_tx, trigger_rx) = mpsc::unbounded_channel();
        let (action_tx, mut action_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(drive_poll_loop(
            ctx,
            refresh_rx,
            trigger_rx,
            action_tx,
            cancel.clone(),
        ));
        // Let the first poll start so the command is queued behind a running poll.
        tokio::time::sleep(Duration::from_millis(100)).await;
        refresh_tx.send(PollCommand::GenerateWalletKeys).unwrap();
        let ran = tokio::time::timeout(Duration::from_secs(8), async {
            while let Some(action) = action_rx.recv().await {
                if matches!(action, Action::GenerateWalletKeysOk(_)) {
                    return true;
                }
            }
            false
        })
        .await;
        cancel.cancel();
        task.await.unwrap();
        server.abort();
        assert_eq!(
            ran,
            Ok(true),
            "queued command starved by slow scheduled polls"
        );
    }

    /// Connectivity errors use typed variants; unrelated RPC failures stay generic.
    #[test]
    fn connectivity_errors_are_typed_not_string_matched() {
        assert!(matches!(
            xrpl_error("server_info", "connection refused"),
            Action::XrplServerInfoError(_)
        ));
        assert!(matches!(
            xrpl_error("rpc init failed", "bad url"),
            Action::XrplRpcInitError(_)
        ));
        assert!(matches!(
            xrpl_error("account_tx", "timeout"),
            Action::XrplError(_)
        ));
    }

    /// TC-089/TC-144: the client maps not-found to an empty page (I-7); this action mapper
    /// receives only real errors and follows the append flag for successful pages.
    #[test]
    fn action_from_account_tx_result_maps_all_outcomes() {
        use crate::xrpl::types::AccountTxPage;

        #[derive(Debug)]
        enum Expect {
            History {
                append: bool,
                marker: Option<serde_json::Value>,
            },
            Error(&'static str),
        }
        let page = AccountTxPage {
            rows: Vec::new(),
            marker: Some(serde_json::json!({"ledger_index": 1})),
        };
        let marker_expected = page.marker.clone();
        let cases: Vec<(
            &str,
            Result<AccountTxPage, color_eyre::Report>,
            bool,
            Expect,
        )> = vec![
            (
                "not-found reaches the action layer as an error (the client converts it)",
                Err(color_eyre::Report::new(crate::xrpl::parse::NodeError::new(
                    "actNotFound",
                    19,
                    "Account not found.".into(),
                ))),
                false,
                Expect::Error("Account not found"),
            ),
            (
                "non-not-found error without append is an XrplError",
                Err(color_eyre::eyre::eyre!("timeout")),
                false,
                Expect::Error("account_tx"),
            ),
            (
                "success without append follows the flag as XrplTxHistory",
                Ok(page.clone()),
                false,
                Expect::History {
                    append: false,
                    marker: marker_expected.clone(),
                },
            ),
            (
                "success with append follows the flag as XrplTxHistoryAppend",
                Ok(page.clone()),
                true,
                Expect::History {
                    append: true,
                    marker: marker_expected,
                },
            ),
            (
                "not-found with append also stays an error at the action layer",
                Err(color_eyre::Report::new(crate::xrpl::parse::NodeError::new(
                    "actNotFound",
                    19,
                    "Account not found.".into(),
                ))),
                true,
                Expect::Error("Account not found"),
            ),
        ];
        for (name, result, append, expected) in cases {
            let action = action_from_account_tx_result(result, append);
            match (action, expected) {
                (
                    Action::XrplTxHistory(rows, marker),
                    Expect::History {
                        append: false,
                        marker: want,
                    },
                ) => {
                    assert!(rows.is_empty(), "{name}");
                    assert_eq!(marker, want, "{name}");
                }
                (
                    Action::XrplTxHistoryAppend(rows, marker),
                    Expect::History {
                        append: true,
                        marker: want,
                    },
                ) => {
                    assert!(rows.is_empty(), "{name}");
                    assert_eq!(marker, want, "{name}");
                }
                (Action::XrplError(msg), Expect::Error(needle)) => {
                    assert!(msg.contains(needle), "{name}: {msg}");
                }
                (other, expected) => {
                    panic!("{name}: unexpected action {other:?} for expectation {expected:?}")
                }
            }
        }
    }

    /// TC-145: a failed scheduled poll escalates `backoff_secs` and arms an
    /// open backoff window; success resets both.
    #[test]
    fn scheduled_poll_backoff_escalates_then_resets() {
        let mut backoff = Backoff::default();
        for _ in 0..3 {
            let before = backoff.secs;
            backoff.record(false);
            assert!(backoff.secs > before, "backoff must escalate after failure");
            let deadline = backoff
                .until
                .expect("backoff window must be armed after failure");
            assert!(
                backoff.is_active(),
                "armed window must be open immediately after failure"
            );
            assert!(
                deadline <= Instant::now() + Duration::from_secs(backoff.secs),
                "window must be no longer than the escalated backoff"
            );
        }
        backoff.record(true);
        assert_eq!(backoff.secs, 0, "success must reset backoff to the floor");
        assert!(
            backoff.until.is_none(),
            "success must clear the backoff window"
        );
        assert!(!backoff.is_active());
    }

    /// The Market-tab AMM read maps a pool to `XrplAmmInfo(Some)`, and "no pool" (`actNotFound`)
    /// to `XrplAmmInfo(None)` — never `XrplError`, which would flag the status bar every poll.
    #[tokio::test]
    async fn fetch_amm_info_maps_pool_and_no_pool() {
        use crate::test_support::rpc_mock;
        use serde_json::json;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::net::TcpListener;

        let served_pool = Arc::new(AtomicBool::new(false));
        let served_pool_srv = Arc::clone(&served_pool);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 2, move |req| {
            assert_eq!(req["method"].as_str(), Some("amm_info"));
            if served_pool_srv.swap(true, Ordering::SeqCst) {
                return json!({"result": {
                    "error": "actNotFound",
                    "error_code": 19,
                    "error_message": "Account not found.",
                    "status": "error"
                }});
            }
            json!({"result": {"amm": {
                "amount": "5000000",
                "amount2": {"currency": "USD", "issuer": "rIss", "value": "10"},
                "lp_token": {"currency": "03AB", "issuer": "rAmm", "value": "7"},
                "trading_fee": 500
            }}})
        }));
        let rpc = RpcClient::connect(&url).expect("rpc client");
        let pair = BookPair {
            quote: "rIss".into(),
            quote_code: "USD".into(),
            issuer: "rIss".into(),
            limit: 10,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        for _ in 0..2 {
            assert!(send_timed(
                &tx,
                "amm_info",
                fetch_amm_info(&rpc, &pair).await,
                |v| Action::XrplAmmInfo(v.map(Box::new))
            ));
        }
        let _ = server.await;
        match rx.try_recv() {
            Ok(Action::XrplAmmInfo(Some(s))) => {
                assert_eq!(s.trading_fee, 500);
                assert_eq!(s.lp_token, "7 03AB");
                assert_eq!(s.pool1, "5.000000");
                assert_eq!(s.pool2, "10 USD");
            }
            other => panic!("expected XrplAmmInfo(Some), got {other:?}"),
        }
        let no_pool = rx.try_recv();
        assert!(
            matches!(no_pool, Ok(Action::XrplAmmInfo(None))),
            "{no_pool:?}"
        );
    }

    /// TC-372: `run_command` sends each read command to its own RPC and reports a node error under
    /// that command's label; reads that need the signing account refuse without one, before any
    /// RPC. Commands that make no RPC (`PaymentQuote` without an account, key generation) answer
    /// with their own action.
    #[tokio::test]
    async fn run_command_routes_each_read_to_its_rpc_and_label() {
        use crate::test_support::rpc_mock;
        use crate::xrpl::PaymentQuoteParams;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        // 7 reads without a signing account, 9 with one.
        let server = tokio::spawn(rpc_mock::serve(
            listener,
            16,
            |_| serde_json::json!({"error": "slowDown", "error_code": 10, "error_message": "busy"}),
        ));
        let rpc_cell = tokio::sync::RwLock::new(RpcClient::connect(&url).expect("rpc client"));
        let (_net_tx, network_watch) = tokio::sync::watch::channel(Network::Testnet);
        let (_tab_tx, tab_watch) = tokio::sync::watch::channel(0_usize);
        let ctx = |seed: Option<&str>| PollContext {
            rpc_url: url.clone(),
            custom_rpc: true,
            watch_address: "rWatch".into(),
            book_pair: BookPair {
                quote: "rIss".into(),
                quote_code: "USD".into(),
                issuer: "rIss".into(),
                limit: 10,
            },
            poll_interval: Duration::from_secs(3600),
            seed_address: seed.map(str::to_string),
            signing_credential: None,
            network_watch: network_watch.clone(),
            tab_watch: tab_watch.clone(),
            oracles: vec![],
            oracle_pairs: vec![],
            flare_rpc_url: None,
            flare_feeds: vec![],
            flare_expected_core_vault: None,
            flare_fassets_execute: false,
            flare_network: Default::default(),
            flare_expected_operator: None,
            flare_display: Default::default(),
            flare_evm_key_env: crate::config::DEFAULT_FLARE_EVM_KEY_ENV.into(),
            flare_evm_key: None,
            flare_wallet_address: None,
            submit_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        };
        let run_reads = |seed: Option<&'static str>| {
            let ctx = ctx(seed);
            let rpc_cell = &rpc_cell;
            async move {
                let (tx, mut rx) = mpsc::unbounded_channel();
                for cmd in [
                    PollCommand::Account,
                    PollCommand::Book,
                    PollCommand::Nfts,
                    PollCommand::Lines,
                    PollCommand::LedgerObjects,
                    PollCommand::TxHistory,
                    PollCommand::TxHistoryMore(None),
                    PollCommand::AccountOffers,
                    PollCommand::AccountEscrows,
                ] {
                    run_command(cmd, Network::Testnet, &ctx, rpc_cell, &tx).await;
                }
                drop(tx);
                let mut actions = Vec::new();
                while let Some(action) = rx.recv().await {
                    actions.push(format!("{action:?}"));
                }
                actions
            }
        };

        let node_error = |label: &str| format!("XrplError(\"{label}: [XRPL-10] busy\")");
        let refused = |label: &str| format!("XrplError(\"{label}: no signing credential\")");
        let watched = vec![
            node_error("account_info"),
            node_error("book_offers"),
            node_error("account_nfts"),
            node_error("account_lines"),
            node_error("account_objects"),
            node_error("account_tx"),
            node_error("account_tx"),
        ];
        assert_eq!(
            run_reads(None).await,
            [
                watched.clone(),
                vec![refused("account_offers"), refused("account_escrows")]
            ]
            .concat()
        );
        assert_eq!(
            run_reads(Some("rSeed")).await,
            [
                watched,
                vec![node_error("account_offers"), node_error("account_escrows")]
            ]
            .concat()
        );
        let requests = server.await.expect("join").expect("server");
        let methods = rpc_mock::methods(&requests);
        let watched_methods = [
            "account_info",
            "book_offers",
            "account_nfts",
            "account_lines",
            "account_objects",
            "account_tx",
            "account_tx",
        ];
        assert_eq!(
            methods[..7],
            watched_methods,
            "no signing account: no extra RPC"
        );
        assert_eq!(
            methods[7..],
            [
                watched_methods.as_slice(),
                &["account_offers", "account_objects"]
            ]
            .concat()
        );

        // no RPC at all
        let (tx, mut rx) = mpsc::unbounded_channel();
        let quote = PaymentQuoteParams {
            destination: "rDest".into(),
            amount: "1".into(),
            iou: None,
            send_max: String::new(),
            slippage_bps: 0,
        };
        run_command(
            PollCommand::PaymentQuote(quote),
            Network::Testnet,
            &ctx(None),
            &rpc_cell,
            &tx,
        )
        .await;
        assert!(
            matches!(rx.try_recv(), Ok(Action::PaymentQuoteErr(m)) if m == "no signing credential")
        );
        run_command(
            PollCommand::GenerateWalletKeys,
            Network::Testnet,
            &ctx(None),
            &rpc_cell,
            &tx,
        )
        .await;
        assert!(matches!(rx.try_recv(), Ok(Action::GenerateWalletKeysOk(_))));
    }

    /// TC-388: right before signing, the TUI's Direct Mint Payment and Smart Account instruction
    /// re-read their terms on Flare. A pause, a fee change or another operator is refused before
    /// the XRPL node is asked anything; unchanged terms get as far as `simulate`.
    #[tokio::test]
    async fn queued_flare_writes_recheck_terms_before_xrpl() {
        use crate::test_support::flare_mock::{self as mock, Views};
        use crate::xrpl::types::{
            FxrpDirectMintPaymentParams, SmartAccountInstructionParams, SmartAccountOp,
        };

        async fn run(views: Views, cmd: PollCommand) -> (String, Vec<String>) {
            let (msg, xrpl) = mock::run(views, async |url: String| {
                let (_net_tx, network_watch) = tokio::sync::watch::channel(Network::Testnet);
                let (_tab_tx, tab_watch) = tokio::sync::watch::channel(0_usize);
                let ctx = PollContext {
                    rpc_url: url.clone(),
                    custom_rpc: true,
                    watch_address: "rWatch".into(),
                    book_pair: BookPair {
                        quote: "rIss".into(),
                        quote_code: "USD".into(),
                        issuer: "rIss".into(),
                        limit: 10,
                    },
                    poll_interval: Duration::from_secs(3600),
                    seed_address: None,
                    signing_credential: Some(crate::test_support::credential()),
                    network_watch,
                    tab_watch,
                    oracles: vec![],
                    oracle_pairs: vec![],
                    flare_rpc_url: Some(url.clone()),
                    flare_feeds: vec![],
                    flare_expected_core_vault: Some(mock::VAULT.into()),
                    flare_fassets_execute: false,
                    flare_network: crate::config::FlareNetwork::Coston2,
                    flare_expected_operator: Some(mock::OPERATOR.into()),
                    flare_display: Default::default(),
                    flare_evm_key_env: crate::config::DEFAULT_FLARE_EVM_KEY_ENV.into(),
                    flare_evm_key: None,
                    flare_wallet_address: None,
                    submit_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
                };
                let rpc_cell =
                    tokio::sync::RwLock::new(RpcClient::connect(&url).expect("rpc client"));
                let (tx, mut rx) = mpsc::unbounded_channel();
                run_command(cmd, Network::Testnet, &ctx, &rpc_cell, &tx).await;
                match rx.try_recv() {
                    Ok(Action::SubmitErr { msg, .. }) => msg,
                    other => panic!("expected a refusal, got {other:?}"),
                }
            })
            .await;
            (msg, xrpl)
        }

        const FLARE_RECIPIENT: &str = "0x1111111111111111111111111111111111111111";
        let mint = PollCommand::FxrpDirectMintPayment(FxrpDirectMintPaymentParams {
            core_vault_xrpl: mock::VAULT.into(),
            min_fee_uba: mock::MIN_FEE_UBA.into(),
            fee_bips: mock::FEE_BIPS,
            executor_fee_uba: mock::EXECUTOR_FEE_UBA.into(),
            flare_recipient: FLARE_RECIPIENT.into(),
            amount_xrp: "5".into(),
            custom_memo: None,
            skip_mainnet_prompt: false,
            network: Network::Testnet,
        });
        let instruction = PollCommand::SmartAccountInstruction(SmartAccountInstructionParams {
            op: SmartAccountOp::Transfer {
                units: 1,
                recipient: FLARE_RECIPIENT.into(),
            },
            operator_xrpl: mock::OPERATOR.into(),
            fee_drops: mock::TRANSFER_FEE_DROPS,
            skip_mainnet_prompt: false,
            network: Network::Testnet,
        });

        let open = Views::default();
        for cmd in [&mint, &instruction] {
            let (msg, xrpl) = run(open, cmd.clone()).await;
            assert!(msg.contains("stoppedAtSimulate"), "{msg}");
            assert_eq!(xrpl.last().map(String::as_str), Some("simulate"));
        }

        let paused = Views {
            paused: true,
            ..open
        };
        let min_fee = Views {
            min_fee_uba: 9_000_000,
            ..open
        };
        let operator = Views {
            operator: "rrrrrrrrrrrrrrrrrrrrrhoLvTp",
            ..open
        };
        let instruction_fee = Views {
            transfer_fee_drops: mock::TRANSFER_FEE_DROPS + 1,
            ..open
        };
        for (views, cmd, reason) in [
            (paused, &mint, "minting is paused"),
            (min_fee, &mint, "fees changed on Flare"),
            (operator, &instruction, "operator changed on Flare"),
            (instruction_fee, &instruction, "fee changed on Flare"),
        ] {
            let (msg, xrpl) = run(views, cmd.clone()).await;
            assert!(msg.contains(reason), "{reason}: {msg}");
            assert!(xrpl.is_empty(), "{reason}: XRPL node got {xrpl:?}");
        }
    }
}
