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
