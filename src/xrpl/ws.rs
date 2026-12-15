use std::{
    borrow::Cow,
    time::{Duration, Instant},
};

use futures::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;
use xrpl::{
    asynch::clients::{AsyncWebSocketClient, MultiExecutorMutex, XRPLAsyncWebsocketIO},
    models::requests::subscribe::{StreamParameter, Subscribe},
};

use crate::action::Action;

use super::types::TxSummary;
use super::util::{json_u32, next_backoff_secs, sanitize_text};

/// Reconnect pacing; tests inject millisecond values instead of waiting real seconds.
#[derive(Clone, Copy)]
struct WsTiming {
    /// One backoff step: the reconnect delay is `next_backoff_secs` × this.
    backoff_unit: Duration,
    /// No frame for this long = dead socket (ledgers close every ~4s): drop it and reconnect.
    read_timeout: Duration,
}

const WS_TIMING: WsTiming = WsTiming {
    backoff_unit: Duration::from_secs(1),
    read_timeout: Duration::from_secs(30),
};

/// A WS session must stay subscribed at least this long before a drop resets backoff;
/// otherwise flapping sessions keep escalating instead of hammering the server every 2 s.
const MIN_STABLE_WS_SESSION: Duration = Duration::from_secs(30);

fn reconnect_backoff_secs(prev: u64, subscribed: bool, elapsed: Duration) -> u64 {
    if subscribed && elapsed >= MIN_STABLE_WS_SESSION {
        next_backoff_secs(0)
    } else {
        next_backoff_secs(prev)
    }
}

/// Emit one poll trigger per ledger index within a WebSocket session.
fn should_emit_ledger_trigger(last: Option<u32>, current: u32) -> bool {
    current > 0 && last != Some(current)
}

pub fn start_ws_task(
    ws_url: String,
    custom_ws: bool,
    network_watch: tokio::sync::watch::Receiver<crate::network::Network>,
    watch_address: Option<String>,
    action_tx: UnboundedSender<Action>,
    poll_trigger_tx: UnboundedSender<()>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(drive_ws_reconnect_loop(
        ws_url,
        custom_ws,
        network_watch,
        watch_address,
        action_tx,
        poll_trigger_tx,
        cancel,
        WS_TIMING,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn drive_ws_reconnect_loop(
    ws_url: String,
    custom_ws: bool,
    mut network_watch: tokio::sync::watch::Receiver<crate::network::Network>,
    watch_address: Option<String>,
    action_tx: UnboundedSender<Action>,
    poll_trigger_tx: UnboundedSender<()>,
    cancel: CancellationToken,
    timing: WsTiming,
) {
    let mut backoff_secs: u64 = 0;
    let mut watching = true;
    let mut connected_network = *network_watch.borrow_and_update();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            network_res = network_watch.changed(), if watching => {
                match network_res {
                    // Sender gone: nobody can switch networks any more (and `changed` would
                    // return immediately forever).
                    Err(_) => watching = false,
                    Ok(()) if !custom_ws && *network_watch.borrow_and_update() != connected_network => {
                        backoff_secs = 0; // reconnect to the new network at once
                    }
                    Ok(()) => {}
                }
                continue;
            }
            _ = tokio::time::sleep(timing.backoff_unit * backoff_secs as u32) => {}
        }

        connected_network = *network_watch.borrow_and_update();
        let url = if custom_ws {
            ws_url.as_str()
        } else {
            connected_network.ws_url()
        };
        let started = Instant::now();
        let mut subscribed = false;
        match connect_and_subscribe(
            url,
            &watch_address,
            Sinks {
                action_tx: &action_tx,
                poll_trigger_tx: &poll_trigger_tx,
            },
            &cancel,
            &mut subscribed,
            (!custom_ws && watching).then_some((&mut network_watch, connected_network)),
            timing.read_timeout,
        )
        .await
        {
            Ok(()) => return,
            Err(e) => {
                if !custom_ws && *network_watch.borrow() != connected_network {
                    backoff_secs = 0; // the session ended because the network switched
                } else {
                    backoff_secs =
                        reconnect_backoff_secs(backoff_secs, subscribed, started.elapsed());
                }
                tracing::warn!(
                    delay_secs = backoff_secs,
                    error = %e,
                    "ws reconnect scheduled"
                );
            }
        }
    }
}

/// Resolves only when the watched network switches away from the connected one;
/// stays pending if no watch is attached or the sender drops.
async fn wait_network_change(
    follow: &mut Option<(
        &mut tokio::sync::watch::Receiver<crate::network::Network>,
        crate::network::Network,
    )>,
) {
    loop {
        let Some((watch, connected_network)) = follow.as_mut() else {
            return std::future::pending().await;
        };
        if watch.changed().await.is_err() {
            // Sender gone: nobody can switch networks any more; stop watching.
            *follow = None;
            return std::future::pending().await;
        }
        if *watch.borrow_and_update() != *connected_network {
            return;
        }
    }
}

/// One raw stream frame: a new `ledgerClosed` emits `XrplLedgerClose` + a poll trigger, a
/// watched-account `transaction` emits `XrplAccountTx`; anything else is ignored.
fn handle_frame(
    text: &str,
    last_ledger_index: &mut Option<u32>,
    action_tx: &UnboundedSender<Action>,
    poll_trigger_tx: &UnboundedSender<()>,
) -> color_eyre::Result<()> {
    let value: Value = serde_json::from_str(text)?;
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // The subscribe response: a rejected subscription would otherwise idle until read timeout.
    if value.get("status").and_then(Value::as_str) == Some("error") {
        let error = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("error");
        return Err(color_eyre::eyre::eyre!(
            "websocket subscribe failed: {error}"
        ));
    }
    if event_type == "ledgerClosed" {
        let ledger_index = json_u32(&value, &["ledger_index"]);
        if !should_emit_ledger_trigger(*last_ledger_index, ledger_index) {
            return Ok(());
        }
        *last_ledger_index = Some(ledger_index);
        let _ = action_tx.send(Action::XrplLedgerClose {
            ledger_index,
            base_fee_drops: json_u32(&value, &["fee_base"]),
            reserve_base_drops: json_u32(&value, &["reserve_base"]),
            reserve_inc_drops: json_u32(&value, &["reserve_inc"]),
        });
        let _ = poll_trigger_tx.send(());
    } else if value.get("transaction").is_some() {
        let hash = value
            .get("transaction")
            .and_then(|v| v.get("hash"))
            .and_then(Value::as_str)
            .map(|s| sanitize_text(s, 128))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".into());
        let _ = action_tx.send(Action::XrplAccountTx(Box::new(TxSummary { hash })));
    }
    Ok(())
}

/// Where a session's frames go: UI actions and the poll trigger.
struct Sinks<'a> {
    action_tx: &'a UnboundedSender<Action>,
    poll_trigger_tx: &'a UnboundedSender<()>,
}

/// `follow`: the network watch + the network this session connected for (`None` for a custom WS
/// URL, which never follows network switches); a switch ends the session so the loop reconnects.
async fn connect_and_subscribe(
    ws_url: &str,
    watch_address: &Option<String>,
    sinks: Sinks<'_>,
    cancel: &CancellationToken,
    subscribed: &mut bool,
    mut follow: Option<(
        &mut tokio::sync::watch::Receiver<crate::network::Network>,
        crate::network::Network,
    )>,
    read_timeout: Duration,
) -> color_eyre::Result<()> {
    let parsed_url = ws_url
        .parse()
        .map_err(|e| color_eyre::eyre::eyre!("invalid ws url: {e}"))?;
    let mut ws: AsyncWebSocketClient<MultiExecutorMutex, _> = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        _ = wait_network_change(&mut follow) => {
            return Err(color_eyre::eyre::eyre!("network changed"));
        }
        res = tokio::time::timeout(read_timeout, AsyncWebSocketClient::open(parsed_url)) => {
            res.map_err(|_| color_eyre::eyre::eyre!(
                "websocket connect timeout ({}s)",
                read_timeout.as_secs_f32()
            ))??
        }
    };

    let accounts = watch_address
        .as_deref()
        .map(|a| vec![Cow::Owned(a.to_string())])
        .unwrap_or_default();
    let sub = Subscribe::new(
        None,
        Some(accounts),
        None,
        None,
        Some(vec![StreamParameter::Ledger]),
        None,
        None,
        None,
    );
    tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        _ = wait_network_change(&mut follow) => {
            return Err(color_eyre::eyre::eyre!("network changed"));
        }
        res = tokio::time::timeout(read_timeout, ws.xrpl_send(sub.into())) => {
            res.map_err(|_| color_eyre::eyre::eyre!(
                "websocket subscribe timeout ({}s)",
                read_timeout.as_secs_f32()
            ))??
        }
    }

    // `subscribed` (stable session) only once a ledgerClosed frame proves the stream works.
    let mut last_ledger_index = None;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            _ = wait_network_change(&mut follow) => {
                return Err(color_eyre::eyre::eyre!("network changed"));
            }
            // Raw frames: `xrpl_receive` re-wraps stream messages as `XRPLResponse`, which
            // drops the top-level `type`, so `ledgerClosed` would never match (TC-227).
            msg = tokio::time::timeout(read_timeout, ws.next()) => {
                let Ok(msg) = msg else {
                    return Err(color_eyre::eyre::eyre!(
                        "websocket read timeout ({}s)",
                        read_timeout.as_secs_f32()
                    ));
                };
                match msg {
                    Some(Ok(text)) => {
                        handle_frame(
                            &text,
                            &mut last_ledger_index,
                            sinks.action_tx,
                            sinks.poll_trigger_tx,
                        )?;
                        *subscribed |= last_ledger_index.is_some();
                    }
                    None => {
                        return Err(color_eyre::eyre::eyre!("websocket closed"));
                    }
                    Some(Err(e)) => {
                        return Err(e.into());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
const TEST_TIMING: WsTiming = WsTiming {
    backoff_unit: Duration::from_millis(1),
    read_timeout: Duration::from_millis(500),
};

#[cfg(test)]
mod tests {
    use super::{
        MIN_STABLE_WS_SESSION, next_backoff_secs, reconnect_backoff_secs,
        should_emit_ledger_trigger,
    };

    #[test]
    fn subscribe_error_response_ends_the_session() {
        let (action_tx, _a) = tokio::sync::mpsc::unbounded_channel();
        let (trigger_tx, _t) = tokio::sync::mpsc::unbounded_channel();
        let mut last = None;
        let frame = r#"{"status":"error","error":"actMalformed","type":"response"}"#;
        assert!(super::handle_frame(frame, &mut last, &action_tx, &trigger_tx).is_err());
        assert!(
            super::handle_frame(
                r#"{"status":"success","type":"response"}"#,
                &mut last,
                &action_tx,
                &trigger_tx
            )
            .is_ok()
        );
        assert_eq!(last, None, "a subscribe response is not a ledger close");
    }

    /// TC-103: duplicate ledger-close events emit one trigger per ledger index
    #[test]
    fn ledger_trigger_emits_once_per_nonzero_index() {
        assert!(!should_emit_ledger_trigger(None, 0));
        assert!(should_emit_ledger_trigger(None, 100));
        assert!(!should_emit_ledger_trigger(Some(100), 100));
        assert!(should_emit_ledger_trigger(Some(100), 101));
    }

    #[test]
    fn reconnect_backoff_escalates_on_flapping_and_resets_after_stable_session() {
        use std::time::Duration;

        let short = MIN_STABLE_WS_SESSION - Duration::from_secs(1);
        // Flapping subscribed sessions escalate instead of resetting to 2 s forever.
        let mut backoff = 0;
        for _ in 0..3 {
            let next = reconnect_backoff_secs(backoff, true, short);
            assert!(next > backoff, "flapping session must escalate");
            backoff = next;
        }

        // Unsubscribed sessions never reset even if the handshake hung past the threshold.
        assert!(reconnect_backoff_secs(8, false, MIN_STABLE_WS_SESSION) > 8);

        // Dropping after a stable subscribed session resets backoff to the floor.
        let floor = next_backoff_secs(0);
        assert_eq!(
            reconnect_backoff_secs(60, true, MIN_STABLE_WS_SESSION),
            floor
        );
        assert_eq!(
            reconnect_backoff_secs(32, true, MIN_STABLE_WS_SESSION + Duration::from_secs(60)),
            floor
        );
    }

    /// TC-227: local WebSocket fixture — subscribe carries the watched account + ledger stream;
    /// a ledger close emits `XrplLedgerClose` + one poll trigger (duplicate index dropped);
    /// an account tx emits `XrplAccountTx`; a server close or a malformed (non-JSON) frame
    /// reconnects and resubscribes.
    #[tokio::test]
    async fn ws_fixture_ledger_close_triggers_poll_and_reconnects() {
        use crate::action::Action;
        use futures::{SinkExt, StreamExt};
        use serde_json::{Value, json};
        use std::time::Duration;
        use tokio::{net::TcpListener, sync::mpsc, time::timeout};
        use tokio_tungstenite::{accept_async, tungstenite::Message};

        const WATCH: &str = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let closed = |i: u32| {
            Message::text(
                // Full rippled shape: a typed parse of this (via `XRPLResponse`) loses `type`.
                json!({"type": "ledgerClosed", "ledger_index": i, "ledger_hash": "AA",
                       "ledger_time": 1, "txn_count": 0, "validated_ledgers": "1-200",
                       "fee_base": 10, "reserve_base": 1_000_000, "reserve_inc": 200_000})
                .to_string(),
            )
        };
        let server = tokio::spawn(async move {
            let mut subscribes = Vec::new();
            for session in 0..3 {
                let (tcp, _) = listener.accept().await.expect("accept");
                let mut ws = accept_async(tcp).await.expect("handshake");
                let Some(Ok(Message::Text(sub))) = ws.next().await else {
                    panic!("expected subscribe");
                };
                subscribes.push(serde_json::from_str::<Value>(&sub).expect("json"));
                if session == 0 {
                    for msg in [
                        closed(100),
                        closed(100),
                        Message::text(
                            json!({"type": "transaction", "transaction": {"hash": "AB12"}})
                                .to_string(),
                        ),
                        closed(101),
                    ] {
                        ws.send(msg).await.expect("send");
                    }
                    ws.close(None).await.expect("close");
                } else if session == 1 {
                    // A non-JSON frame ends the session (reconnect), after the valid close is handled.
                    ws.send(closed(102)).await.expect("send");
                    ws.send(Message::text("this is not json"))
                        .await
                        .expect("send");
                } else {
                    ws.send(closed(103)).await.expect("send");
                    return (subscribes, ws);
                }
            }
            unreachable!()
        });

        let (_net_tx, net_rx) = tokio::sync::watch::channel(crate::network::Network::Testnet);
        let (action_tx, mut actions) = mpsc::unbounded_channel();
        let (trigger_tx, mut triggers) = mpsc::unbounded_channel();
        let cancel = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(super::drive_ws_reconnect_loop(
            url,
            true,
            net_rx,
            Some(WATCH.into()),
            action_tx,
            trigger_tx,
            cancel.clone(),
            super::TEST_TIMING,
        ));

        let mut ledgers = Vec::new();
        let mut tx_hashes = Vec::new();
        while ledgers.len() < 4 {
            match timeout(Duration::from_secs(10), actions.recv()).await {
                Ok(Some(Action::XrplLedgerClose {
                    ledger_index,
                    base_fee_drops,
                    ..
                })) => {
                    assert_eq!(base_fee_drops, 10);
                    ledgers.push(ledger_index);
                }
                Ok(Some(Action::XrplAccountTx(tx))) => tx_hashes.push(tx.hash.clone()),
                other => panic!("unexpected {other:?} after {ledgers:?}"),
            }
        }
        assert_eq!(
            ledgers,
            [100, 101, 102, 103],
            "duplicate 100 dropped; 102 after reconnect; 103 after malformed frame reconnect"
        );
        assert_eq!(tx_hashes, ["AB12"]);
        let mut trigger_count = 0;
        while triggers.try_recv().is_ok() {
            trigger_count += 1;
        }
        assert_eq!(trigger_count, 4);

        let (subscribes, _ws) = server.await.expect("server");
        for sub in &subscribes {
            assert_eq!(sub["command"], "subscribe");
            assert_eq!(sub["accounts"], json!([WATCH]));
            assert_eq!(sub["streams"], json!(["ledger"]));
        }
        cancel.cancel();
        timeout(Duration::from_secs(5), task)
            .await
            .expect("task stops on cancel")
            .expect("join");
    }

    /// TC-354: silent socket times out and reconnects
    /// A socket that goes silent (no frames, no close) is abandoned after the read timeout and
    /// the loop reconnects.
    #[tokio::test]
    async fn ws_silent_socket_times_out_and_reconnects() {
        use crate::action::Action;
        use futures::{SinkExt, StreamExt};
        use serde_json::json;
        use std::time::Duration;
        use tokio::{net::TcpListener, sync::mpsc, time::timeout};
        use tokio_tungstenite::{accept_async, tungstenite::Message};

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let server = tokio::spawn(async move {
            // Session 0: subscribe received, then silence (socket kept open).
            let (tcp, _) = listener.accept().await.expect("accept");
            let mut silent = accept_async(tcp).await.expect("handshake");
            let _ = silent.next().await;
            let (tcp, _) = listener.accept().await.expect("reconnect");
            let mut ws = accept_async(tcp).await.expect("handshake");
            let _ = ws.next().await;
            ws.send(Message::text(
                json!({"type": "ledgerClosed", "ledger_index": 7}).to_string(),
            ))
            .await
            .expect("send");
            (silent, ws)
        });
        let (_net_tx, net_rx) = tokio::sync::watch::channel(crate::network::Network::Testnet);
        let (action_tx, mut actions) = mpsc::unbounded_channel();
        let (trigger_tx, _triggers) = mpsc::unbounded_channel();
        let cancel = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(super::drive_ws_reconnect_loop(
            url,
            true,
            net_rx,
            None,
            action_tx,
            trigger_tx,
            cancel.clone(),
            super::TEST_TIMING,
        ));
        match timeout(Duration::from_secs(15), actions.recv()).await {
            Ok(Some(Action::XrplLedgerClose { ledger_index, .. })) => assert_eq!(ledger_index, 7),
            other => panic!("expected reconnect + ledger close, got {other:?}"),
        }
        let _sockets = server.await.expect("server");
        cancel.cancel();
        timeout(Duration::from_secs(5), task)
            .await
            .expect("task stops on cancel")
            .expect("join");
    }
}
