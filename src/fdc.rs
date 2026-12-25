//! Flare Data Connector proof fetch for an XRPL `Payment` (`XRPPayment` attestation), used by
//! `lazyxrp -x fxrp-execute`: verifier `prepareRequest` → `FdcHub.requestAttestation` (pays the
//! fee from the Flare EVM key) → wait for the voting round → DA layer proof.
//!
//! Trust: the verifier and DA layer are untrusted HTTP services. The verifier's encoded request is
//! checked byte for byte against what was asked, and `executeDirectMinting` verifies the Merkle
//! proof on-chain, so a lying service can only waste the attestation fee, never mint.

use std::time::Duration;

use alloy::{
    network::EthereumWallet,
    primitives::{Address, Bytes, TxHash, U256},
    providers::{Provider, ProviderBuilder},
    sol,
};
use serde_json::{Value, json};

use crate::{config::FlareNetwork, flare, xrpl::UnsettledSubmit};

/// FDC protocol id inside the Flare system protocols (`Relay.isFinalized`).
const FDC_PROTOCOL_ID: u64 = 200;
/// A hostile verifier / DA answer is cut off here (a real answer is well under 10 KiB).
const MAX_RESPONSE_BYTES: usize = 1 << 20;
/// Attestation fee above this (100 FLR) is treated as a hostile / broken RPC answer. The real
/// mainnet `XRPPayment` fee measured 20 FLR (2026-10-20), so the cap leaves 5x headroom.
const MAX_REQUEST_FEE_WEI: u128 = 100_000_000_000_000_000_000;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_EVERY: Duration = Duration::from_secs(10);
/// Rounds finalize in 90 s (+ up to one round of delay); stop waiting after this.
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(600);
/// Public test key accepted by the rate-limited public verifiers.
const PUBLIC_VERIFIER_KEY: &str = "00000000-0000-0000-0000-000000000000";

sol! {
    #[sol(rpc)]
    interface IFdcHub {
        function requestAttestation(bytes calldata _data) external payable;
    }

    #[sol(rpc)]
    interface IFdcRequestFeeConfigurations {
        function getRequestFee(bytes calldata _data) external view returns (uint256);
    }

    #[sol(rpc)]
    interface IRelay {
        function isFinalized(uint256 _protocolId, uint256 _votingRoundId) external view returns (bool);
    }

    #[sol(rpc)]
    interface IFlareSystemsManager {
        function firstVotingRoundStartTs() external view returns (uint64);
        function votingEpochDurationSeconds() external view returns (uint64);
    }
}

/// Verifier / DA endpoints and the XRPL source id for one Flare network.
/// `Debug` is derived: `SecretString` redacts the verifier key in logs and test failures.
#[derive(Clone, Debug)]
pub struct FdcConfig {
    pub verifier_base: String,
    pub da_base: String,
    pub api_key: secrecy::SecretString,
    /// `XRP` (mainnet) / `testXRP` (testnet) as the verifier's `sourceId`.
    pub source_id: &'static str,
}

/// Defaults per network; `FDC_VERIFIER_URL` / `FDC_DA_URL` / `FDC_VERIFIER_API_KEY` override.
/// Both URLs must be `https://` (the DA answer decides what gets submitted on-chain).
pub fn fdc_config(
    network: FlareNetwork,
    env: impl Fn(&str) -> Option<String>,
) -> color_eyre::Result<FdcConfig> {
    let (verifier, da, source_id) = match network {
        FlareNetwork::Flare => (
            "https://fdc-verifiers-mainnet.flare.network",
            "https://flr-data-availability.flare.network",
            "XRP",
        ),
        FlareNetwork::Coston2 => (
            "https://fdc-verifiers-testnet.flare.network",
            "https://ctn2-data-availability.flare.network",
            "testXRP",
        ),
        FlareNetwork::Songbird => {
            color_eyre::eyre::bail!("FXRP / FDC XRPPayment proofs are not available on Songbird")
        }
    };
    let pick = |var: &str, default: &str| {
        env(var)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default.to_string())
    };
    let cfg = FdcConfig {
        verifier_base: pick("FDC_VERIFIER_URL", verifier),
        da_base: pick("FDC_DA_URL", da),
        api_key: env("FDC_VERIFIER_API_KEY")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| PUBLIC_VERIFIER_KEY.to_string())
            .into(),
        source_id,
    };
    for (what, url) in [("verifier", &cfg.verifier_base), ("DA layer", &cfg.da_base)] {
        if !url.starts_with("https://") {
            color_eyre::eyre::bail!("FDC {what} URL must be https://, got {url}");
        }
    }
    Ok(cfg)
}

/// ASCII name right-padded with zeros to 32 bytes (FDC `bytes32` type / source ids).
fn bytes32_name_bytes(name: &str) -> color_eyre::Result<[u8; 32]> {
    let bytes = name.as_bytes();
    if bytes.len() > 32 {
        color_eyre::eyre::bail!("FDC name `{name}` exceeds 32 bytes");
    }
    let mut out = [0_u8; 32];
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(out)
}

/// ASCII name right-padded with zeros to 32 bytes, `0x`-prefixed (FDC `bytes32` type / source ids).
fn bytes32_name(name: &str) -> color_eyre::Result<String> {
    Ok(format!("0x{}", hex::encode(bytes32_name_bytes(name)?)))
}

/// The 160-byte `abiEncodedRequest` the verifier must return for our request:
/// `[attestationType | sourceId | MIC | transactionId | proofOwner (left-padded)]`.
/// Everything except the MIC (a hash we cannot recompute) is checked.
pub fn check_encoded_request(
    encoded: &[u8],
    source_id: &str,
    tx_id: &[u8; 32],
    owner: Address,
) -> color_eyre::Result<()> {
    let expected_type = bytes32_name_bytes("XRPPayment")?;
    let expected_source = bytes32_name_bytes(source_id)?;
    let mut padded_owner = [0_u8; 32];
    padded_owner[12..].copy_from_slice(owner.as_slice());
    if encoded.len() != 160
        || encoded[..32] != expected_type
        || encoded[32..64] != expected_source
        || encoded[96..128] != *tx_id
        || encoded[128..160] != padded_owner
    {
        color_eyre::eyre::bail!(
            "verifier returned a request that does not match the XRPL transaction / proof owner"
        );
    }
    Ok(())
}

async fn read_limited(resp: reqwest::Response, what: &str) -> color_eyre::Result<Vec<u8>> {
    use futures::StreamExt;
    let status = resp.status();
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk?);
        if body.len() > MAX_RESPONSE_BYTES {
            color_eyre::eyre::bail!("{what} answer exceeds {MAX_RESPONSE_BYTES} bytes");
        }
    }
    if !status.is_success() {
        // Remote-controlled body: strip escapes/control chars before it reaches the terminal.
        color_eyre::eyre::bail!(
            "{what} HTTP {status}: {}",
            crate::xrpl::sanitize_text(&String::from_utf8_lossy(&body[..body.len().min(200)]), 200)
        );
    }
    Ok(body)
}

fn http_client() -> color_eyre::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// Verifier `prepareRequest` for the XRPL payment; returns the validated `abiEncodedRequest`.
async fn prepare_request(
    cfg: &FdcConfig,
    tx_id: &[u8; 32],
    owner: Address,
) -> color_eyre::Result<Vec<u8>> {
    let body = json!({
        "attestationType": bytes32_name("XRPPayment")?,
        "sourceId": bytes32_name(cfg.source_id)?,
        "requestBody": {
            "transactionId": format!("0x{}", hex::encode(tx_id)),
            // The verifier lower-cases it; the contract compares the address, not the text.
            "proofOwner": format!("{owner:#x}"),
        },
    });
    let resp = http_client()?
        .post(format!(
            "{}/verifier/xrp/XRPPayment/prepareRequest",
            cfg.verifier_base
        ))
        .header(
            "X-API-KEY",
            secrecy::ExposeSecret::expose_secret(&cfg.api_key),
        )
        .json(&body)
        .send()
        .await?;
    let answer: Value = serde_json::from_slice(&read_limited(resp, "FDC verifier").await?)?;
    if answer["status"] != "VALID" {
        color_eyre::eyre::bail!(
            "verifier rejected the request: {} (the payment needs 3 validated ledgers, ≈ 12 s)",
            crate::xrpl::sanitize_text(&answer["status"].to_string(), 64)
        );
    }
    let encoded = hex::decode(
        answer["abiEncodedRequest"]
            .as_str()
            .ok_or_else(|| color_eyre::eyre::eyre!("verifier answer has no abiEncodedRequest"))?
            .trim_start_matches("0x"),
    )?;
    check_encoded_request(&encoded, cfg.source_id, tx_id, owner)?;
    Ok(encoded)
}

/// Check the decoded DA response against the attestation we requested. Parsing alone is not a
/// binding check: a syntactically valid proof for another payment, owner, or round is unusable.
fn check_da_proof_response(
    text: &str,
    expected_source_id: &str,
    expected_transaction_id: &[u8; 32],
    expected_owner: Address,
    expected_round: u64,
) -> color_eyre::Result<()> {
    let proof = flare::parse_fdc_payment_proof_json(text)?;
    let response = proof.data;
    if response.attestationType.as_slice() != bytes32_name_bytes("XRPPayment")? {
        color_eyre::eyre::bail!("DA proof response attestationType does not match the request");
    }
    if response.sourceId.as_slice() != bytes32_name_bytes(expected_source_id)? {
        color_eyre::eyre::bail!("DA proof response sourceId does not match the request");
    }
    if response.requestBody.transactionId.as_slice() != expected_transaction_id {
        color_eyre::eyre::bail!("DA proof response transactionId does not match the request");
    }
    if response.requestBody.proofOwner != expected_owner {
        color_eyre::eyre::bail!("DA proof response proofOwner does not match the request");
    }
    if response.votingRound != expected_round {
        color_eyre::eyre::bail!("DA proof response votingRound does not match the request");
    }
    Ok(())
}

/// DA layer proof for `(round, request)`: `{response, proof}` JSON text (decoded leaves).
async fn fetch_da_proof(
    client: &reqwest::Client,
    cfg: &FdcConfig,
    round: u64,
    request: &[u8],
    expected_transaction_id: &[u8; 32],
    expected_owner: Address,
) -> color_eyre::Result<String> {
    let resp = client
        .post(format!("{}/api/v1/fdc/proof-by-request-round", cfg.da_base))
        .json(&json!({
            "votingRoundId": round,
            "requestBytes": format!("0x{}", hex::encode(request)),
        }))
        .send()
        .await?;
    let text = String::from_utf8(read_limited(resp, "FDC DA layer").await?)?;
    // Shape checks now (non-empty bytes32 proof, same parser as the executor; the Merkle proof is
    // verified on-chain), plus binding to the exact type, source, transaction, owner, and round,
    // so a substitute cannot reach an on-chain mint.
    check_da_proof_response(
        &text,
        cfg.source_id,
        expected_transaction_id,
        expected_owner,
        round,
    )?;
    Ok(text)
}

/// Voting round of a block timestamp: `(ts - firstVotingRoundStartTs) / votingEpochDurationSeconds`.
pub fn voting_round(block_ts: u64, first_start: u64, epoch_secs: u64) -> color_eyre::Result<u64> {
    if epoch_secs == 0 || block_ts < first_start {
        color_eyre::eyre::bail!("implausible FDC round parameters ({first_start}, {epoch_secs})");
    }
    Ok((block_ts - first_start) / epoch_secs)
}

/// Consecutive `isFinalized` RPC errors tolerated while waiting for the round.
const MAX_FINALIZE_RPC_ERRORS: u32 = 5;
/// The DA layer can lag a few seconds behind the on-chain Merkle root.
const DA_ATTEMPTS: usize = 12;

/// Error for a failure after the round is known: says how to resume without paying again.
fn resume_error(what: &str, paid_tx: Option<TxHash>, round: u64) -> color_eyre::Report {
    match paid_tx {
        Some(h) => {
            color_eyre::eyre::eyre!("{what} (attestation tx {h:#x}; resume with --round {round})")
        }
        None => color_eyre::eyre::eyre!("{what} (resume with --round {round})"),
    }
}

/// Pay for the attestation request and name its voting round. Returns `(round, attestation tx)`.
async fn pay_attestation<P: Provider + Clone>(
    provider: &P,
    hub: Address,
    fees: Address,
    systems: Address,
    request: &[u8],
    progress: &impl Fn(&str),
) -> color_eyre::Result<(u64, TxHash)> {
    // Everything needed to name the round is read BEFORE paying, so a failure after the
    // payment can always say which round to resume.
    let sm = IFlareSystemsManager::new(systems, provider.clone());
    let (first, epoch) = tokio::try_join!(
        async { Ok::<_, color_eyre::Report>(sm.firstVotingRoundStartTs().call().await?) },
        async { Ok(sm.votingEpochDurationSeconds().call().await?) },
    )?;
    let request_bytes = Bytes::copy_from_slice(request);
    let fee = IFdcRequestFeeConfigurations::new(fees, provider.clone())
        .getRequestFee(request_bytes.clone())
        .call()
        .await?;
    if fee > U256::from(MAX_REQUEST_FEE_WEI) {
        color_eyre::eyre::bail!("attestation fee {fee} wei is implausibly high; refusing to pay");
    }
    progress(&format!("requesting the attestation (fee {fee} wei)…"));
    let resume = format!(
        "resume with --round <round>, round = (attestation block timestamp - {first}) / {epoch}"
    );
    let hub = IFdcHub::new(hub, provider.clone());
    let pending = flare::send_capped(hub.requestAttestation(request_bytes).value(fee), progress)
        .await
        .map_err(|e| match e.downcast_ref::<UnsettledSubmit>() {
            // The fee may be spent: say how to resume if it is.
            Some(unsettled) => {
                color_eyre::eyre::eyre!("requestAttestation {unsettled}; if it was mined, {resume}")
            }
            None => color_eyre::eyre::eyre!("requestAttestation failed: {e}"),
        })?;
    let tx_hash = *pending.tx_hash();
    // Past this point the fee may be spent: every error names the hash and how to resume.
    let after_payment =
        |what: String| color_eyre::eyre::eyre!("{what} (attestation tx {tx_hash:#x}; {resume})");
    let receipt = tokio::time::timeout(flare::RECEIPT_WAIT_TIMEOUT, pending.get_receipt())
        .await
        .map_err(|_| {
            after_payment(format!(
                "requestAttestation receipt was not confirmed within {} s",
                flare::RECEIPT_WAIT_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|e| after_payment(format!("requestAttestation receipt failed: {e}")))?;
    if !receipt.status() {
        color_eyre::eyre::bail!("requestAttestation reverted: {tx_hash:#x}");
    }
    let block_number = receipt
        .block_number
        .ok_or_else(|| after_payment("receipt has no block number".into()))?;
    let block = provider
        .get_block_by_number(block_number.into())
        .await
        .map_err(|e| after_payment(format!("attestation block lookup failed: {e}")))?
        .ok_or_else(|| after_payment("attestation block not found".into()))?;
    let round = voting_round(block.header.timestamp, first, epoch)
        .map_err(|e| after_payment(e.to_string()))?;
    // Printed before the wait so a dropped run can resume with `--round`.
    progress(&format!(
        "attestation paid; if this run dies, resume with --round {round}"
    ));
    Ok((round, tx_hash))
}

/// Poll `Relay.isFinalized` until the round finalizes or [`FINALIZE_TIMEOUT`] passes.
async fn wait_for_finalization<P: Provider + Clone>(
    provider: &P,
    relay: Address,
    round: u64,
    paid_tx: Option<TxHash>,
) -> color_eyre::Result<()> {
    let relay = IRelay::new(relay, provider.clone());
    let deadline = tokio::time::Instant::now() + FINALIZE_TIMEOUT;
    // A dropped connection mid-wait must not strand the paid attestation: tolerate a few
    // consecutive RPC errors before giving up.
    let mut rpc_errors = 0_u32;
    loop {
        match relay
            .isFinalized(U256::from(FDC_PROTOCOL_ID), U256::from(round))
            .call()
            .await
        {
            Ok(true) => return Ok(()),
            Ok(false) => rpc_errors = 0,
            Err(e) => {
                rpc_errors += 1;
                if rpc_errors > MAX_FINALIZE_RPC_ERRORS {
                    return Err(resume_error(&e.to_string(), paid_tx, round));
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(resume_error(
                &format!(
                    "round {round} did not finalize in {} s (the attestation fee is spent)",
                    FINALIZE_TIMEOUT.as_secs()
                ),
                paid_tx,
                round,
            ));
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
}

/// Prove the XRPL payment `xrpl_tx_hash` for `executeDirectMinting` / `...WithData`.
/// Spends the attestation fee (a Flare transaction signed by `private_key_hex`) and returns the
/// DA layer proof JSON with its voting round. The proof is bound to the signer's address
/// (`proofOwner`), so only that
/// key can use it.
pub async fn prove_xrp_payment(
    rpc_url: &str,
    private_key_hex: &str,
    gate: flare::EvmGate,
    cfg: &FdcConfig,
    xrpl_tx_hash: &str,
    resume_round: Option<u64>,
    progress: impl Fn(&str),
) -> color_eyre::Result<(u64, String)> {
    let signer = flare::parse_evm_key(private_key_hex)?;
    let owner = signer.address();
    let provider = crate::flare::connect(
        ProviderBuilder::new().wallet(EthereumWallet::from(signer)),
        rpc_url,
    )?;
    gate.check(&provider).await?;

    progress("asking the verifier to prepare the request…");
    let tx_id = crate::flare_cmd::parse_tx_id(xrpl_tx_hash)?;
    let request = prepare_request(cfg, &tx_id, owner).await?;

    let relay = flare::resolve_registry_contract(provider.clone(), rpc_url, "Relay").await?;
    let (round, paid_tx) = if let Some(r) = resume_round {
        progress(&format!(
            "resuming voting round {r}: not paying for a new attestation"
        ));
        (r, None)
    } else {
        let (hub, fees, systems) = tokio::try_join!(
            flare::resolve_registry_contract(provider.clone(), rpc_url, "FdcHub"),
            flare::resolve_registry_contract(
                provider.clone(),
                rpc_url,
                "FdcRequestFeeConfigurations"
            ),
            flare::resolve_registry_contract(provider.clone(), rpc_url, "FlareSystemsManager"),
        )?;
        let (round, tx_hash) =
            pay_attestation(&provider, hub, fees, systems, &request, &progress).await?;
        (round, Some(tx_hash))
    };

    progress(&format!("waiting for voting round {round} to finalize…"));
    wait_for_finalization(&provider, relay, round, paid_tx).await?;

    progress("fetching the proof from the DA layer…");
    let client = http_client()?;
    let mut last = None;
    for attempt in 0..DA_ATTEMPTS {
        match fetch_da_proof(&client, cfg, round, &request, &tx_id, owner).await {
            Ok(proof) => return Ok((round, proof)),
            Err(e) => last = Some(e),
        }
        if attempt + 1 < DA_ATTEMPTS {
            tokio::time::sleep(POLL_EVERY).await;
        }
    }
    Err(resume_error(
        &last.map_or_else(|| "DA layer returned no proof".into(), |e| e.to_string()),
        paid_tx,
        round,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_none(_: &str) -> Option<String> {
        None
    }

    fn da_proof_json(tx_id: &[u8; 32], owner: Address, round: u64) -> Value {
        json!({
            "response": {
                "attestationType": bytes32_name("XRPPayment").unwrap(),
                "sourceId": bytes32_name("XRP").unwrap(),
                "votingRound": round,
                "lowestUsedTimestamp": 1,
                "requestBody": {
                    "transactionId": format!("0x{}", hex::encode(tx_id)),
                    "proofOwner": format!("{owner:#x}"),
                },
                "responseBody": {
                    "blockNumber": 1,
                    "blockTimestamp": 1,
                    "sourceAddress": "rJrRMgiRgrU6hDF4pgu5DXQdWyPbY35ErN",
                    "sourceAddressHash": format!("0x{}", "00".repeat(32)),
                    "receivingAddressHash": format!("0x{}", "00".repeat(32)),
                    "intendedReceivingAddressHash": format!("0x{}", "00".repeat(32)),
                    "spentAmount": "1",
                    "intendedSpentAmount": "1",
                    "receivedAmount": "1",
                    "intendedReceivedAmount": "1",
                    "hasMemoData": false,
                    "firstMemoData": "0x",
                    "hasDestinationTag": false,
                    "destinationTag": 0,
                    "status": 1,
                },
            },
            "proof": [format!("0x{}", "11".repeat(32))],
        })
    }

    #[test]
    fn da_proof_response_is_bound_to_transaction_owner_and_round() {
        let tx_id = [0xab; 32];
        let owner = Address::repeat_byte(0x11);
        let round = 1234;
        let good = da_proof_json(&tx_id, owner, round);
        let text = good.to_string();
        assert!(check_da_proof_response(&text, "XRP", &tx_id, owner, round).is_ok());

        let mut wrong_type = good.clone();
        wrong_type["response"]["attestationType"] = json!(bytes32_name("Payment").unwrap());
        let err = check_da_proof_response(&wrong_type.to_string(), "XRP", &tx_id, owner, round)
            .expect_err("another attestationType must be rejected");
        assert!(err.to_string().contains("attestationType"), "{err}");

        let err = check_da_proof_response(&text, "testXRP", &tx_id, owner, round)
            .expect_err("another sourceId must be rejected");
        assert!(err.to_string().contains("sourceId"), "{err}");

        let mut wrong_tx = good.clone();
        wrong_tx["response"]["requestBody"]["transactionId"] =
            json!(format!("0x{}", hex::encode([0xcd; 32])));
        let err = check_da_proof_response(&wrong_tx.to_string(), "XRP", &tx_id, owner, round)
            .expect_err("another transaction's proof must be rejected");
        assert!(err.to_string().contains("transactionId"), "{err}");

        let mut wrong_owner = good.clone();
        wrong_owner["response"]["requestBody"]["proofOwner"] =
            json!(format!("{:#x}", Address::repeat_byte(0x22)));
        let err = check_da_proof_response(&wrong_owner.to_string(), "XRP", &tx_id, owner, round)
            .expect_err("another owner's proof must be rejected");
        assert!(err.to_string().contains("proofOwner"), "{err}");

        let mut wrong_round = good.clone();
        wrong_round["response"]["votingRound"] = json!(round + 1);
        let err = check_da_proof_response(&wrong_round.to_string(), "XRP", &tx_id, owner, round)
            .expect_err("another round's proof must be rejected");
        assert!(err.to_string().contains("votingRound"), "{err}");

        for key in ["transactionId", "proofOwner"] {
            let mut missing = good.clone();
            missing["response"]["requestBody"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(
                check_da_proof_response(&missing.to_string(), "XRP", &tx_id, owner, round).is_err(),
                "missing {key} must be rejected"
            );
        }
        let mut missing_round = good;
        missing_round["response"]
            .as_object_mut()
            .unwrap()
            .remove("votingRound");
        assert!(
            check_da_proof_response(&missing_round.to_string(), "XRP", &tx_id, owner, round)
                .is_err()
        );
    }

    /// TC-392: when the answer to the paid attestation request is lost, the error names the hash
    /// and how to resume with the paid round; a refusal says neither.
    #[tokio::test]
    async fn lost_attestation_reply_names_hash_and_how_to_resume() {
        use crate::test_support::flare_mock::{self as mock, Views};

        for (send_reply, may_be_paid) in [
            (mock::lost_reply as fn() -> Value, true),
            (mock::refused_reply, false),
        ] {
            let views = Views {
                send_reply,
                ..Views::default()
            };
            let (err, sent) = mock::run(views, async |url: String| {
                let signer = flare::parse_evm_key(&"11".repeat(32)).expect("key");
                let provider = flare::connect(
                    ProviderBuilder::new().wallet(EthereumWallet::from(signer)),
                    &url,
                )
                .expect("provider");
                let any = Address::repeat_byte(1);
                pay_attestation(&provider, any, any, any, &[1], &|_: &str| {})
                    .await
                    .expect_err("no usable answer")
                    .to_string()
            })
            .await;
            assert_eq!(err.contains(&sent[0]), may_be_paid, "{err}");
            assert_eq!(err.contains("resume with --round"), may_be_paid, "{err}");
        }
    }

    /// TC-340: the verifier's encoded request must match the asked transaction and proof owner;
    /// any mismatch (other tx, other owner, wrong type / source, wrong length) is refused.
    #[test]
    fn verifier_request_is_checked_against_what_was_asked() {
        let tx = [0xab_u8; 32];
        let owner = Address::repeat_byte(0x11);
        let build = |ty: &str, src: &str, tx: &[u8; 32], owner: Address| {
            let mut v = Vec::new();
            for s in [ty, src] {
                let mut w = [0_u8; 32];
                w[..s.len()].copy_from_slice(s.as_bytes());
                v.extend_from_slice(&w);
            }
            v.extend_from_slice(&[0x77; 32]);
            v.extend_from_slice(tx);
            v.extend_from_slice(&[0_u8; 12]);
            v.extend_from_slice(owner.as_slice());
            v
        };
        let good = build("XRPPayment", "XRP", &tx, owner);
        assert!(check_encoded_request(&good, "XRP", &tx, owner).is_ok());
        assert!(check_encoded_request(&good, "testXRP", &tx, owner).is_err());
        assert!(check_encoded_request(&good, "XRP", &[0xcd; 32], owner).is_err());
        assert!(check_encoded_request(&good, "XRP", &tx, Address::repeat_byte(0x22)).is_err());
        assert!(
            check_encoded_request(&build("Payment", "XRP", &tx, owner), "XRP", &tx, owner).is_err()
        );
        assert!(check_encoded_request(&good[..159], "XRP", &tx, owner).is_err());
        assert!(check_encoded_request(&good, &"X".repeat(33), &tx, owner).is_err());
        assert!(bytes32_name(&"X".repeat(33)).is_err());
        // The padded request name is the documented hex.
        assert_eq!(
            bytes32_name("XRP").unwrap(),
            "0x5852500000000000000000000000000000000000000000000000000000000000"
        );
    }
    /// The FDC read path on mainnet (no key, no fee): registry names, round parameters, a
    /// finalized past round, the verifier answer for a real Core Vault payment
    /// (`FDC_LIVE_TX`, 64 hex) passing `check_encoded_request`, and `getRequestFee` on it.
    #[tokio::test]
    #[ignore = "live network dependency"]
    async fn fdc_read_path_live() -> color_eyre::Result<()> {
        let tx = std::env::var("FDC_LIVE_TX")?;
        let rpc = flare::DEFAULT_FLARE_RPC;
        let provider = ProviderBuilder::new().connect_http(rpc.parse()?);
        let (fees, relay, systems) = tokio::try_join!(
            flare::resolve_registry_contract(provider.clone(), rpc, "FdcRequestFeeConfigurations"),
            flare::resolve_registry_contract(provider.clone(), rpc, "Relay"),
            flare::resolve_registry_contract(provider.clone(), rpc, "FlareSystemsManager"),
        )?;
        flare::resolve_registry_contract(provider.clone(), rpc, "FdcHub").await?;
        let sm = IFlareSystemsManager::new(systems, provider.clone());
        let (first, epoch) = (
            sm.firstVotingRoundStartTs().call().await?,
            sm.votingEpochDurationSeconds().call().await?,
        );
        assert_eq!(epoch, 90);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let round = voting_round(now, first, epoch)?;
        let finalized = IRelay::new(relay, provider.clone())
            .isFinalized(U256::from(FDC_PROTOCOL_ID), U256::from(round - 20))
            .call()
            .await?;
        assert!(finalized, "round {} should be finalized", round - 20);

        let cfg = fdc_config(FlareNetwork::Flare, |v| std::env::var(v).ok())?;
        let tx_id = crate::flare_cmd::parse_tx_id(&tx)?;
        let request = prepare_request(&cfg, &tx_id, Address::repeat_byte(0x11)).await?;
        let fee = IFdcRequestFeeConfigurations::new(fees, provider)
            .getRequestFee(Bytes::from(request))
            .call()
            .await?;
        eprintln!("round {round}, first {first}, request fee {fee} wei");
        assert!(fee > U256::ZERO && fee < U256::from(MAX_REQUEST_FEE_WEI));
        Ok(())
    }

    /// TC-340: round arithmetic, network defaults, https-only overrides, no Songbird; the
    /// verifier key never appears in `Debug` output.
    #[test]
    fn round_math_and_endpoint_config() {
        assert_eq!(voting_round(1_658_430_090, 1_658_430_000, 90).unwrap(), 1);
        assert_eq!(voting_round(1_658_430_089, 1_658_430_000, 90).unwrap(), 0);
        assert!(voting_round(1, 2, 90).is_err());
        assert!(voting_round(10, 0, 0).is_err());

        assert_eq!(
            fdc_config(FlareNetwork::Flare, env_none).unwrap().source_id,
            "XRP"
        );
        assert_eq!(
            fdc_config(FlareNetwork::Coston2, env_none)
                .unwrap()
                .source_id,
            "testXRP"
        );
        assert!(fdc_config(FlareNetwork::Songbird, env_none).is_err());
        let http = |v: &str| (v == "FDC_DA_URL").then(|| "http://evil.example/".to_string());
        assert!(fdc_config(FlareNetwork::Flare, http).is_err());
        let custom = |v: &str| (v == "FDC_DA_URL").then(|| " https://da.example/ ".to_string());
        assert_eq!(
            fdc_config(FlareNetwork::Flare, custom).unwrap().da_base,
            "https://da.example"
        );
        let keyed = |v: &str| (v == "FDC_VERIFIER_API_KEY").then(|| "k-secret-123".to_string());
        let cfg = fdc_config(FlareNetwork::Flare, keyed).unwrap();
        assert_eq!(
            secrecy::ExposeSecret::expose_secret(&cfg.api_key),
            "k-secret-123"
        );
        assert!(!format!("{cfg:?}").contains("k-secret-123"));
    }
}
