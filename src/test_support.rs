//! Shared helpers for unit/integration tests.

use std::path::PathBuf;

/// Well-known public XRPL documentation seed, shared by tests instead of 33 copied literals.
/// Never use it for a real wallet.
pub(crate) const TEST_SEED: &str = "sEdSkooMk31MeTjbHVE7vLvgCpEMAdB";

/// Signing credential for [`TEST_SEED`].
pub(crate) fn credential() -> crate::signing::SigningCredential {
    crate::signing::credential_from_secrets(Some(&secrecy::SecretString::from(TEST_SEED)), None)
        .expect("credential")
        .expect("seed set")
}

/// Remove a temp directory tree on drop (panic-safe cleanup).
pub struct TempRootGuard {
    root: PathBuf,
}

impl TempRootGuard {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

static ENV_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Acquire the env-test lock (sync tests only: plain `#[test]`, no runtime).
pub fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    ENV_TEST_LOCK.blocking_lock()
}

/// Async variant for `#[tokio::test]` bodies that hold the env lock across
/// `.await` points.
pub async fn env_lock_async() -> tokio::sync::MutexGuard<'static, ()> {
    ENV_TEST_LOCK.lock().await
}

/// RAII guard that saves a set of environment variables on creation
/// and restores them (or removes them) when dropped.
/// Use inside a test that holds `env_lock()`.
pub struct TestEnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl TestEnvGuard {
    pub fn new(keys: &[&str]) -> Self {
        let saved = keys
            .iter()
            .map(|&k| (k.to_string(), std::env::var(k).ok()))
            .collect();
        Self { saved }
    }

    pub fn set(&self, key: &str, value: &str) {
        self.assert_guarded(key);
        unsafe {
            std::env::set_var(key, value);
        }
    }

    pub fn remove(&self, key: &str) {
        self.assert_guarded(key);
        unsafe {
            std::env::remove_var(key);
        }
    }

    /// An unguarded key would leak into later tests: it is never restored on drop.
    fn assert_guarded(&self, key: &str) {
        assert!(
            self.saved.iter().any(|(k, _)| k == key),
            "TestEnvGuard: `{key}` is not in the guarded key list"
        );
    }
}

impl Drop for TestEnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(val) => unsafe { std::env::set_var(k, val) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
    }
}

/// Renders a widget/panel draw closure into a TestBackend buffer string.
pub(crate) fn render_to_string(
    width: u16,
    height: u16,
    draw: impl FnOnce(&mut ratatui::Frame),
) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("test backend");
    terminal.draw(draw).expect("draw to test backend");
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

/// Renders a draw closure into one `String` per screen line, so a cell's screen x is the char
/// index of its symbol (every symbol drawn in tests is one column wide).
pub(crate) fn render_to_lines(
    width: u16,
    height: u16,
    draw: impl FnOnce(&mut ratatui::Frame),
) -> Vec<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("test backend");
    terminal.draw(draw).expect("draw to test backend");
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// Screen `(x, y)` of the first cell of `needle` in `render_to_lines` output.
pub(crate) fn find_text(lines: &[String], needle: &str) -> Option<(u16, u16)> {
    lines.iter().enumerate().find_map(|(y, line)| {
        let i = line.find(needle)?;
        Some((line[..i].chars().count() as u16, y as u16))
    })
}

/// Deterministic local JSON-RPC server for write/read path tests (no public network).
pub(crate) mod rpc_mock {
    use std::time::Duration;

    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn read_request(stream: &mut TcpStream) -> color_eyre::Result<Value> {
        let mut bytes = Vec::new();
        loop {
            let mut chunk = [0_u8; 1024];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                color_eyre::eyre::bail!("local RPC client closed before request");
            }
            bytes.extend_from_slice(&chunk[..read]);
            let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let header_end = end + 4;
            let headers = String::from_utf8_lossy(&bytes[..end]);
            let length = headers
                .lines()
                .find_map(|line| {
                    line.strip_prefix("Content-Length:")
                        .or_else(|| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if bytes.len() >= header_end + length {
                return Ok(serde_json::from_slice(
                    &bytes[header_end..header_end + length],
                )?);
            }
        }
    }

    /// Account every [`base_node`] answer describes (the XRPL genesis address).
    pub(crate) const ACCOUNT: &str = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";

    /// A testnet node that accepts one write: `server_info` (network 1), `account_info` for
    /// [`ACCOUNT`] (100 XRP, Sequence 7), `simulate` tesSUCCESS (Fee 12, rippled 3.4.1 shape
    /// without LastLedgerSequence), `submit` hash `ABC`. Tests wrap it and override only the
    /// methods they change; anything else panics.
    pub(crate) fn base_node(method: &str) -> Value {
        match method {
            "server_info" => json!({"info": {
                "network_id": 1,
                "validated_ledger": {"seq": 80_000_000},
                "hostid": "local-test",
                "build_version": "local"
            }}),
            "account_info" => json!({"account_data": {
                "Account": ACCOUNT, "Balance": "100000000", "Sequence": 7,
                "OwnerCount": 0, "Flags": 0
            }}),
            "simulate" => simulate_ok("12"),
            "submit" => json!({"engine_result": "tesSUCCESS", "tx_json": {"hash": "ABC"}}),
            other => panic!("unexpected local RPC method: {other}"),
        }
    }

    /// `simulate` tesSUCCESS for Sequence 7 with the given `Fee` drops.
    pub(crate) fn simulate_ok(fee: &str) -> Value {
        json!({
            "engine_result": "tesSUCCESS",
            "ledger_index": 80_000_000,
            "tx_json": {"Sequence": 7, "Fee": fee}
        })
    }

    /// Answer `expected` requests with `{"result": result(method)}`; returns request bodies in order.
    pub(crate) async fn serve(
        listener: TcpListener,
        expected: usize,
        result: fn(&str) -> Value,
    ) -> color_eyre::Result<Vec<Value>> {
        serve_raw(listener, expected, move |request| {
            json!({"result": result(request["method"].as_str().unwrap_or_default())})
        })
        .await
    }

    /// Answer `expected` JSON requests with `respond(body)` verbatim (non-JSON-RPC, e.g. faucet REST).
    pub(crate) async fn serve_raw(
        listener: TcpListener,
        expected: usize,
        respond: impl Fn(&Value) -> Value,
    ) -> color_eyre::Result<Vec<Value>> {
        let mut requests = Vec::with_capacity(expected);
        for _ in 0..expected {
            let (mut stream, _) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await??;
            let request = read_request(&mut stream).await?;
            let body = respond(&request).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await?;
            requests.push(request);
        }
        Ok(requests)
    }

    /// Method names of captured requests (order-preserving).
    pub(crate) fn methods(requests: &[Value]) -> Vec<&str> {
        requests
            .iter()
            .filter_map(|r| r["method"].as_str())
            .collect()
    }
}

/// One local node for both sides of a Direct Mint / Smart Account write: the Flare views the
/// commands read (`eth_*`) and an XRPL node ([`rpc_mock::base_node`]).
pub(crate) mod flare_mock {
    use std::sync::{Arc, Mutex};

    use alloy::primitives::{Address, LogData, U256};
    use alloy::sol_types::SolCall;
    use serde_json::{Value, json};

    use super::rpc_mock;
    use crate::fdc::{IFdcRequestFeeConfigurations, IFlareSystemsManager};
    use crate::flare::{
        FlareContractRegistry, IAssetManager as Am, IERC20 as Erc20,
        IMasterAccountController as Controller,
    };

    /// Core Vault and Smart Account operator the views name: the XRPL genesis address.
    pub(crate) const VAULT: &str = rpc_mock::ACCOUNT;
    pub(crate) const OPERATOR: &str = rpc_mock::ACCOUNT;
    /// Every name in the contract registry resolves to this address.
    pub(crate) const ASSET_MANAGER: Address = Address::repeat_byte(0xa1);
    pub(crate) const MIN_FEE_UBA: u64 = 1_000;
    pub(crate) const FEE_BIPS: u64 = 10;
    pub(crate) const EXECUTOR_FEE_UBA: u64 = 100_000;
    pub(crate) const TRANSFER_FEE_DROPS: u64 = 200_000;

    /// Real Coston2 DA layer `proof-by-request-round` answer for an XRPPayment (testnet C2
    /// payment `FB8556…1A78`, 2026-10-11). Public on-chain data.
    pub(crate) const DA_PROOF: &str = r#"{"response":{"attestationType":"0x5852505061796d656e7400000000000000000000000000000000000000000000","sourceId":"0x7465737458525000000000000000000000000000000000000000000000000000","votingRound":1480723,"lowestUsedTimestamp":1791695071,"requestBody":{"transactionId":"0xfb8556096c0bf6ae25f858db9af65cc0381e51ff100505672229eaacce5a1a78","proofOwner":"0xed50519368f2a2e0f33b1c94711eb11c82b22c98"},"responseBody":{"blockNumber":21446349,"blockTimestamp":1791695071,"sourceAddress":"rLo2GiHSRivGN17CZhJGFpBbYGXEACpdnJ","sourceAddressHash":"0x952bcd5a19f6a45b7faf59942c00007eeed70d873746f276ca741666045d543f","receivingAddressHash":"0xcf68c86c10983c93617102d84e2f94ea63edf51eaab2c158d8168d0a1f10fb38","intendedReceivingAddressHash":"0xcf68c86c10983c93617102d84e2f94ea63edf51eaab2c158d8168d0a1f10fb38","spentAmount":10000010,"intendedSpentAmount":10000010,"receivedAmount":10000000,"intendedReceivedAmount":10000000,"hasMemoData":true,"firstMemoData":"0x464250526641001800000000ed50519368f2a2e0f33b1c94711eb11c82b22c98","hasDestinationTag":false,"destinationTag":0,"status":0}},"proof":["0xf712dd044a81a3665267c2b93f59e569716ed9cd65d8e9d0be06517f2f9462be","0x7be94cfb7571ab7883f053b2e65671a61018c52efc3d865adf9faea4da7f8e9c","0xd49c694378e96b2dce2ed12996866dc33d0fcf24b21aab64d10fbf141fe4566f"]}"#;

    /// The node took the transaction, but its answer cannot be read.
    pub(crate) fn lost_reply() -> Value {
        json!({"unexpected": true})
    }

    /// The node dropped the transaction.
    pub(crate) fn refused_reply() -> Value {
        json!({"error": {"code": -32000, "message": "insufficient funds for gas * price + value"}})
    }

    /// Receipt with `status` and `logs` (`(address, event data)`).
    pub(crate) fn receipt(status: bool, logs: &[(Address, LogData)]) -> Value {
        let zero = format!("0x{}", "0".repeat(64));
        let logs: Vec<Value> = logs
            .iter()
            .map(|(address, data)| {
                json!({"address": address, "topics": data.topics(), "data": data.data,
                    "blockNumber": "0x1", "transactionHash": zero, "transactionIndex": "0x0",
                    "blockHash": zero, "logIndex": "0x0", "removed": false})
            })
            .collect();
        json!({
            "type": "0x2", "status": if status { "0x1" } else { "0x0" }, "logs": logs,
            "logsBloom": format!("0x{}", "0".repeat(512)), "transactionHash": zero,
            "transactionIndex": "0x0", "blockHash": zero, "blockNumber": "0x1",
            "cumulativeGasUsed": "0x1", "gasUsed": "0x1", "effectiveGasPrice": "0x1",
            "from": Address::ZERO, "to": Address::ZERO, "contractAddress": null
        })
    }

    /// What a test changes on the Flare side; the default allows every write.
    #[derive(Clone, Copy)]
    pub(crate) struct Views {
        pub paused: bool,
        pub min_fee_uba: u64,
        pub operator: &'static str,
        pub transfer_fee_drops: u64,
        /// Whole reply to `eth_sendRawTransaction` (`id` is added) and the receipt served after it.
        pub send_reply: fn() -> Value,
        pub receipt: fn() -> Value,
    }

    impl Default for Views {
        fn default() -> Self {
            Self {
                paused: false,
                min_fee_uba: MIN_FEE_UBA,
                operator: OPERATOR,
                transfer_fee_drops: TRANSFER_FEE_DROPS,
                send_reply: || json!({"result": format!("0x{}", "11".repeat(32))}),
                receipt: || receipt(true, &[]),
            }
        }
    }

    fn eth_call(views: &Views, input: &[u8]) -> Vec<u8> {
        let max = U256::from(u64::MAX);
        let selector: [u8; 4] = input[..4].try_into().expect("selector");
        // `getSettings()`: 58 static words behind the struct offset; all zero = no minting cap.
        if selector == alloy::primitives::keccak256("getSettings()")[..4] {
            let mut raw = vec![0_u8; 32 * 59];
            raw[31] = 32;
            return raw;
        }
        type Registry = FlareContractRegistry::getContractAddressByNameCall;
        match selector {
            Registry::SELECTOR => Registry::abi_encode_returns(&ASSET_MANAGER),
            Am::directMintingPaymentAddressCall::SELECTOR => {
                Am::directMintingPaymentAddressCall::abi_encode_returns(&VAULT.to_string())
            }
            Am::getDirectMintingMinimumFeeUBACall::SELECTOR => {
                Am::getDirectMintingMinimumFeeUBACall::abi_encode_returns(&U256::from(
                    views.min_fee_uba,
                ))
            }
            Am::getDirectMintingFeeBIPSCall::SELECTOR => {
                Am::getDirectMintingFeeBIPSCall::abi_encode_returns(&U256::from(FEE_BIPS))
            }
            Am::getDirectMintingExecutorFeeUBACall::SELECTOR => {
                Am::getDirectMintingExecutorFeeUBACall::abi_encode_returns(&U256::from(
                    EXECUTOR_FEE_UBA,
                ))
            }
            Am::mintingPausedCall::SELECTOR => {
                Am::mintingPausedCall::abi_encode_returns(&views.paused)
            }
            Am::emergencyPauseLevelCall::SELECTOR => {
                Am::emergencyPauseLevelCall::abi_encode_returns(&0)
            }
            Am::assetMintingGranularityUBACall::SELECTOR => {
                Am::assetMintingGranularityUBACall::abi_encode_returns(&U256::from(1))
            }
            // These limits share one shape: a uint256 far above any test amount.
            Am::getDirectMintingHourlyLimitUBACall::SELECTOR
            | Am::getDirectMintingDailyLimitUBACall::SELECTOR
            | Am::getDirectMintingLargeMintingThresholdUBACall::SELECTOR => {
                Am::getDirectMintingHourlyLimitUBACall::abi_encode_returns(&max)
            }
            // Zero words: limiter windows, supply, delay, nonce, executor pin, FXRP balance.
            Am::getDirectMintingHourlyLimiterStateCall::SELECTOR
            | Am::getDirectMintingDailyLimiterStateCall::SELECTOR => vec![0; 64],
            Am::getDirectMintingLargeMintingDelaySecondsCall::SELECTOR
            | Erc20::totalSupplyCall::SELECTOR
            | Erc20::balanceOfCall::SELECTOR
            | Controller::getNonceCall::SELECTOR
            | Controller::getExecutorCall::SELECTOR => vec![0; 32],
            // One: attestation fee, start and length of the voting rounds.
            IFdcRequestFeeConfigurations::getRequestFeeCall::SELECTOR
            | IFlareSystemsManager::firstVotingRoundStartTsCall::SELECTOR
            | IFlareSystemsManager::votingEpochDurationSecondsCall::SELECTOR => {
                Am::assetMintingGranularityUBACall::abi_encode_returns(&U256::from(1))
            }
            Am::fAssetCall::SELECTOR => {
                Am::fAssetCall::abi_encode_returns(&Address::repeat_byte(0xf1))
            }
            Erc20::decimalsCall::SELECTOR => Erc20::decimalsCall::abi_encode_returns(&6),
            Controller::getPersonalAccountCall::SELECTOR => {
                Controller::getPersonalAccountCall::abi_encode_returns(&Address::repeat_byte(0xe1))
            }
            Controller::getXrplProviderWalletsCall::SELECTOR => {
                Controller::getXrplProviderWalletsCall::abi_encode_returns(&vec![
                    views.operator.to_string(),
                ])
            }
            Controller::getInstructionFeeCall::SELECTOR => {
                Controller::getInstructionFeeCall::abi_encode_returns(&U256::from(
                    views.transfer_fee_drops,
                ))
            }
            Controller::getVaultsCall::SELECTOR => {
                Controller::getVaultsCall::abi_encode_returns(&Controller::getVaultsReturn {
                    vaultIds: vec![],
                    vaultAddresses: vec![],
                    vaultTypes: vec![],
                })
            }
            other => panic!("unexpected eth_call selector {}", hex::encode(other)),
        }
    }

    fn respond(views: &Views, req: &Value) -> Value {
        let method = req["method"].as_str().unwrap_or_default();
        let result = match method {
            // XRPL JSON-RPC: refuse at `simulate`, so a test that gets that far signs nothing.
            "simulate" => return json!({"result": {"error": "stoppedAtSimulate"}}),
            m if !m.starts_with("eth_") => return json!({"result": rpc_mock::base_node(m)}),
            "eth_chainId" => json!("0x72"),
            "eth_getCode" => json!("0x6080"),
            "eth_getTransactionCount" => json!("0x0"),
            "eth_blockNumber" => json!("0x1"),
            "eth_estimateGas" => json!("0x5208"),
            "eth_feeHistory" => json!({"oldestBlock": "0x1", "gasUsedRatio": [0.5],
                "baseFeePerGas": ["0x2540be400", "0x2540be400"], "reward": [["0x3b9aca00"]]}),
            "eth_sendRawTransaction" => {
                let mut reply = (views.send_reply)();
                reply["jsonrpc"] = json!("2.0");
                reply["id"] = req["id"].clone();
                return reply;
            }
            "eth_getTransactionReceipt" => (views.receipt)(),
            "eth_getBlockByNumber" => {
                json!(alloy::rpc::types::Block::<alloy::primitives::B256>::default())
            }
            "eth_call" => {
                let call = &req["params"][0];
                let input = call["input"].as_str().or(call["data"].as_str());
                let input = hex::decode(input.expect("calldata").trim_start_matches("0x"));
                json!(format!(
                    "0x{}",
                    hex::encode(eth_call(views, &input.expect("hex")))
                ))
            }
            other => panic!("unexpected local RPC method: {other}"),
        };
        json!({"jsonrpc": "2.0", "id": req["id"].clone(), "result": result})
    }

    /// Run `call(url)` against the node; returns its output and, in order, the XRPL methods and
    /// the hashes of the signed Flare transactions the node received.
    pub(crate) async fn run<T>(
        views: Views,
        call: impl AsyncFnOnce(String) -> T,
    ) -> (T, Vec<String>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let server = tokio::spawn(rpc_mock::serve_raw(listener, 1_000, move |req| {
            let method = req["method"].as_str().unwrap_or_default().to_string();
            if method == "eth_sendRawTransaction" {
                let raw = req["params"][0].as_str().expect("raw tx");
                let raw = hex::decode(raw.trim_start_matches("0x")).expect("hex");
                let hash = alloy::primitives::keccak256(raw);
                log.lock().expect("log").push(format!("{hash:#x}"));
            } else if !method.starts_with("eth_") {
                log.lock().expect("log").push(method);
            }
            respond(&views, req)
        }));
        let out = call(url).await;
        server.abort();
        let xrpl = std::mem::take(&mut *seen.lock().expect("log"));
        (out, xrpl)
    }
}
