//! Opt-in live testnet E2E for the `-x` write paths (public faucet + node; never in CI).
//! Run: `mise run e2e-testnet`
//! (= `cargo test --locked --test testnet_e2e -- --ignored --nocapture --test-threads=1`).
//! Mocks once diverged from live `simulate` (TC-200); this run is the release-time check.

use std::process::Command;
use std::time::{Duration, Instant};

mod common;
use common::TempRoot;

/// Run `lazyxrp --network $LAZYXRP_E2E_NETWORK (default testnet) -x <args>` with isolated config
/// (`devnet` is a quiet fallback while the testnet open-ledger fee is escalated); `seed` signs.
/// Panics on failure.
fn lazyxrp(root: &TempRoot, seed: Option<&str>, args: &[&str]) -> String {
    try_lazyxrp(root, seed, args).unwrap_or_else(|e| panic!("{e}"))
}

/// Like [`lazyxrp`], but a failed run is an `Err` (for polling loops).
fn try_lazyxrp(root: &TempRoot, seed: Option<&str>, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lazyxrp"));
    command
        .env("LAZYXRP_CONFIG", root.0.join("config"))
        .env("LAZYXRP_DATA", root.0.join("data"))
        .env_remove("XRPL_MNEMONIC")
        .env_remove("XRPL_RPC_SERVER")
        .env_remove("XRPL_WS_SERVER")
        .env_remove("XRPL_NETWORK")
        .args([
            "--network",
            &std::env::var("LAZYXRP_E2E_NETWORK").unwrap_or_else(|_| "testnet".into()),
            "-x",
        ])
        .args(args);
    match seed {
        Some(seed) => command.env("XRPL_SEED", seed),
        None => command.env_remove("XRPL_SEED"),
    };
    let output = command.output().expect("spawn lazyxrp");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    println!("$ lazyxrp -x {}\n{stdout}", args.join(" "));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let hint = if stderr.contains("exceeds the requested tx limit") {
        "\nhint: the network's open-ledger fee is escalated (check the `fee` RPC); retry with LAZYXRP_E2E_NETWORK=devnet"
    } else {
        ""
    };
    if !output.status.success() {
        return Err(format!(
            "lazyxrp -x {} failed: {stderr}{hint}",
            args.join(" ")
        ));
    }
    Ok(stdout)
}

/// Isolated config/data dirs, removed on drop (registered before creation so a
/// failed `create_dir_all` still cleans up).
fn temp_root(name: &str) -> TempRoot {
    let root = TempRoot(std::env::temp_dir().join(format!("{name}-{}", std::process::id())));
    std::fs::create_dir_all(root.0.join("config")).expect("config dir");
    std::fs::create_dir_all(root.0.join("data")).expect("data dir");
    root
}

/// `-x faucet` → (seed, funded address).
fn faucet(root: &TempRoot) -> (String, String) {
    let out = lazyxrp(root, None, &["faucet"]);
    let address = field(&out, "Funded")
        .split_whitespace()
        .next()
        .expect("address after Funded")
        .to_owned();
    (field(&out, "Seed:").to_owned(), address)
}

fn field<'a>(stdout: &'a str, prefix: &str) -> &'a str {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("missing {prefix:?} in:\n{stdout}"))
        .trim()
}

/// Faucet-created accounts appear once the funding payment validates; transient
/// node errors are retried until the deadline.
fn wait_activated(root: &TempRoot, address: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let last = try_lazyxrp(root, None, &["account-status", address]);
        if last
            .as_deref()
            .is_ok_and(|s| s.contains("Status: Activated"))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{address} not activated in 60 s: {last:?}"
        );
        std::thread::sleep(Duration::from_secs(3));
    }
}

#[test]
#[ignore = "live testnet: public faucet + node; run via `mise run e2e-testnet`"]
fn testnet_write_paths_validate() {
    let root = temp_root("lazyxrp-e2e");

    let (seed, account) = faucet(&root);
    let (_, issuer) = faucet(&root);
    wait_activated(&root, &account);
    wait_activated(&root, &issuer);

    let sent = lazyxrp(&root, Some(&seed), &["send", &issuer, "--amount", "1"]);
    assert_eq!(field(&sent, "Validated:"), "tesSUCCESS");

    let pays = format!("USD:{issuer}:1");
    let created = lazyxrp(&root, Some(&seed), &["offer-create", "XRP:1000000", &pays]);
    assert_eq!(field(&created, "Validated:"), "tesSUCCESS");
    let offer_seq = field(&created, "OfferCreate from")
        .rsplit("offer seq ")
        .next()
        .and_then(|s| s.trim_end_matches(')').parse::<u32>().ok())
        .expect("offer seq in OfferCreate line");

    let offers = lazyxrp(&root, None, &["offers", &account]);
    assert!(
        offers.contains(&format!("\"seq\": {offer_seq}")),
        "{offers}"
    );

    let cancelled = lazyxrp(
        &root,
        Some(&seed),
        &["offer-cancel", &offer_seq.to_string()],
    );
    assert_eq!(field(&cancelled, "Validated:"), "tesSUCCESS");
    let offers = lazyxrp(&root, None, &["offers", &account]);
    assert_eq!(offers.trim(), "[]");
}

/// `-x nfts <account>` rows (`nft_id`, `taxon`, …) as JSON.
fn account_nfts(root: &TempRoot, account: &str) -> Vec<serde_json::Value> {
    try_account_nfts(root, account).unwrap_or_else(|e| panic!("{e}"))
}

fn try_account_nfts(root: &TempRoot, account: &str) -> Result<Vec<serde_json::Value>, String> {
    let out = try_lazyxrp(root, None, &["nfts", account])?;
    serde_json::from_str(out.trim()).map_err(|e| format!("nfts JSON array: {e}: {out}"))
}

/// Poll `nfts` until `want(rows)` holds (validated ledgers lag the submit result);
/// transient failures are retried until the deadline.
fn wait_nfts(
    root: &TempRoot,
    account: &str,
    what: &str,
    want: impl Fn(&[serde_json::Value]) -> bool,
) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let rows = try_account_nfts(root, account);
        if let Ok(rows) = &rows
            && want(rows)
        {
            return rows.clone();
        }
        assert!(
            Instant::now() < deadline,
            "{what}: not seen in 60 s: {rows:?}"
        );
        std::thread::sleep(Duration::from_secs(3));
    }
}

#[test]
#[ignore = "live testnet: public faucet + node; run via `mise run e2e-testnet`"]
fn testnet_nft_mint_burn_validate() {
    const TAXON: u64 = 4242;
    let root = temp_root("lazyxrp-e2e-nft");

    let (seed, account) = faucet(&root);
    wait_activated(&root, &account);
    assert!(account_nfts(&root, &account).is_empty());

    let minted = lazyxrp(
        &root,
        Some(&seed),
        &[
            "nft-mint",
            "--uri",
            "https://example.com/lazyxrp-e2e.json",
            "--taxon",
            &TAXON.to_string(),
            "--flags",
            "burnable,transferable",
            "--transfer-fee",
            "500",
        ],
    );
    assert_eq!(field(&minted, "Validated:"), "tesSUCCESS");
    println!("mint hash: {}", field(&minted, "Transaction Hash:"));
    let rows = wait_nfts(&root, &account, "minted NFT", |rows| {
        rows.iter().any(|r| r["taxon"] == TAXON)
    });
    let nft_id = rows
        .iter()
        .find(|r| r["taxon"] == TAXON)
        .and_then(|r| r["nft_id"].as_str())
        .expect("nft_id")
        .to_owned();
    assert_eq!(nft_id.len(), 64);

    let burned = lazyxrp(&root, Some(&seed), &["nft-burn", &nft_id]);
    assert_eq!(field(&burned, "Validated:"), "tesSUCCESS");
    println!("burn hash: {}", field(&burned, "Transaction Hash:"));
    wait_nfts(&root, &account, "NFT gone after burn", |rows| {
        rows.is_empty()
    });
}
