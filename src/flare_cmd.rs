//! Flare EVM write commands behind `lazyxrp -x fxrp-*` (redeem, minting tags, FDC-proven execute)
//! and the Smart Account helpers for `-x sa-*` (vault route, memo instructions, user operations).
//!
//! Every write is gated by the caller (`[flare.fassets] execute = true`, the Flare EVM key, an
//! https RPC, `--yes` on Flare mainnet), estimates gas first (`eth_estimateGas` runs the call, so
//! a revert fails here before anything is sent) and prints what it is about to do.

use alloy::{
    network::EthereumWallet,
    primitives::{Address, U256},
    providers::{Provider, ProviderBuilder},
};

use crate::cli::{self, Cli, Cmd};
use crate::config::Config;
use crate::flare::{
    self, EvmGate, IAssetManager, IERC20, IMasterAccountController, IMintingTagManager,
};
use crate::network::Network;
use crate::{app, check_flare_endpoint, fdc, signing, xrpl};

alloy::sol! {
    struct Call {
        address target;
        uint256 value;
        bytes data;
    }
    function executeUserOp(Call[] calls) external payable;
    /// ERC-4337 `PackedUserOperation`; only `sender`, `nonce` and `callData` are validated.
    struct PackedUserOperation {
        address sender;
        uint256 nonce;
        bytes initCode;
        bytes callData;
        bytes32 accountGasLimits;
        uint256 preVerificationGas;
        bytes32 gasFees;
        bytes paymasterAndData;
        bytes signature;
    }
}

/// Build a `0xFE` custom instruction: the ABI-encoded `PackedUserOperation` (delivered to the
/// executor as `--data`) and the 42-byte memo `[0xFE | 0 | fee | keccak256(userOp)]` as hex.
/// Each call is `TARGET:0xDATA`, sent with value 0 (value-carrying calls are not supported).
pub fn build_user_operation(
    personal: Address,
    nonce: u128,
    calls: &[String],
    fee_uba: u64,
) -> color_eyre::Result<(Vec<u8>, String)> {
    use alloy::sol_types::{SolCall, SolValue};
    use color_eyre::eyre::{bail, eyre};
    if calls.is_empty() {
        bail!("at least one --call TARGET:0xDATA is required");
    }
    let calls = calls
        .iter()
        .map(|c| {
            let (t, d) = c
                .split_once(':')
                .ok_or_else(|| eyre!("call must be TARGET:0xDATA, got {c}"))?;
            let target = Address::from(crate::signing::parse_evm_address("call target", t)?);
            let d = d.trim();
            let d = d
                .strip_prefix("0x")
                .or_else(|| d.strip_prefix("0X"))
                .unwrap_or(d);
            let data = hex::decode(d).map_err(|e| eyre!("call data must be hex: {e}"))?;
            Ok(Call {
                target,
                value: U256::ZERO,
                data: data.into(),
            })
        })
        .collect::<color_eyre::Result<Vec<_>>>()?;
    let op = PackedUserOperation {
        sender: personal,
        nonce: U256::from(nonce),
        initCode: Default::default(),
        callData: executeUserOpCall { calls }.abi_encode().into(),
        accountGasLimits: Default::default(),
        preVerificationGas: U256::ZERO,
        gasFees: Default::default(),
        paymasterAndData: Default::default(),
        signature: Default::default(),
    };
    let bytes = op.abi_encode();
    let memo = crate::signing::encode_memo_instruction(
        0xFE,
        fee_uba,
        alloy::primitives::keccak256(&bytes).as_slice(),
    )?;
    Ok((bytes, memo))
}

/// Validate a redeem request against what the chain reports. `tag` must fit XRPL's `uint32`.
pub fn check_redeem(
    amount_uba: u128,
    min_uba: u128,
    balance_uba: u128,
    tag: Option<u64>,
) -> Result<Option<u32>, String> {
    if amount_uba == 0 {
        return Err("amount must be greater than zero".into());
    }
    if amount_uba < min_uba {
        return Err(format!(
            "amount {} XRP is below minimumRedeemAmountUBA ({} XRP)",
            flare::uba_to_xrp_display(amount_uba),
            flare::uba_to_xrp_display(min_uba)
        ));
    }
    if amount_uba > balance_uba {
        return Err(format!(
            "amount {} XRP exceeds the FXRP balance ({} XRP)",
            flare::uba_to_xrp_display(amount_uba),
            flare::uba_to_xrp_display(balance_uba)
        ));
    }
    tag.map(|t| u32::try_from(t).map_err(|_| "destination tag must fit in 32 bits".to_string()))
        .transpose()
}

/// A tag operation target must be a real, distinct address (the zero address burns / disables).
pub fn check_tag_address(what: &str, addr: Address, signer: Address) -> Result<(), String> {
    if addr == Address::ZERO {
        return Err(format!("{what} must not be the zero address"));
    }
    if addr == signer {
        return Err(format!("{what} is already your own address"));
    }
    Ok(())
}

/// Parse a 32-byte XRPL transaction hash (64 hex characters, optional `0x`/`0X` prefix).
pub fn parse_tx_id(t: &str) -> color_eyre::Result<[u8; 32]> {
    let t = t.trim();
    let hex_str = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    let bytes = hex::decode(hex_str)
        .map_err(|e| color_eyre::eyre::eyre!("XRPL tx hash must be hex: {e}"))?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| color_eyre::eyre::eyre!("XRPL tx hash must be 64 hex characters"))
}

/// Poll interval / limit while waiting for a public executor to finalize a memo payment. A
/// mainnet sample of 8 Smart Account mints took 95–177 s after the XRPL ledger validated them.
pub const FINALIZE_POLL: std::time::Duration = std::time::Duration::from_secs(10);
pub const FINALIZE_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

/// Poll `check` every `interval` until it reports true or `limit` has passed. `Ok(false)` means
/// "not finalized yet"; a failed read ends the wait with that error, never as `false`.
pub async fn wait_finalized<F, Fut>(
    mut check: F,
    interval: std::time::Duration,
    limit: std::time::Duration,
) -> color_eyre::Result<bool>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = color_eyre::Result<bool>>,
{
    let deadline = std::time::Instant::now() + limit;
    loop {
        if check().await? {
            return Ok(true);
        }
        if std::time::Instant::now() + interval > deadline {
            return Ok(false);
        }
        tokio::time::sleep(interval).await;
    }
}

/// After a `sa-memo` payment validated: wait for a public executor to finalize it (all memo ops
/// take `--data 0x`, so nobody needs private bytes), else say how to finish or re-check. Public
/// executors set their own fee floor (not measured here), so a low `--fee` may never be picked up.
/// The payment already succeeded, so nothing here may fail the command (a re-run would send a
/// second Core Vault payment): a failed read is reported with the re-check hint instead.
pub async fn await_public_executor(rpc_url: &str, tx_hash: &str, wait: bool, say: impl Fn(&str)) {
    let recheck = format!("re-check: lazyxrp -x sa-status {tx_hash}");
    let Ok(tx) = parse_tx_id(tx_hash) else {
        say(&format!(
            "cannot check finalization (bad tx hash); {recheck}"
        ));
        return;
    };
    if !wait {
        say(&format!("not waiting; {recheck}"));
        return;
    }
    say(&format!(
        "waiting up to {} s for a public executor to finalize {tx_hash}…",
        FINALIZE_LIMIT.as_secs()
    ));
    let outcome = wait_finalized(
        || flare::smart_account_tx_used(rpc_url, tx),
        FINALIZE_POLL,
        FINALIZE_LIMIT,
    )
    .await;
    say(&match outcome {
        Ok(true) => "finalized on Flare".to_string(),
        Ok(false) => format!(
            "not finalized after {} s ({recheck}); to finalize it yourself: lazyxrp -x \
             fxrp-execute {tx_hash} --data 0x (needs [flare.fassets] execute, FLARE_EVM_KEY and \
             FLR for the attestation fee + gas)",
            FINALIZE_LIMIT.as_secs()
        ),
        Err(e) => {
            format!("the payment is validated, but the finalization check failed: {e}; {recheck}")
        }
    });
}

/// Per-op state of the target payment for `MemoInstructions.sol` recovery: `0xE0` skip-memo and
/// `0xE2` replace-fee only help while the target is NOT yet minted; `0xE1` fast-forward only after it IS.
pub fn check_target_state(op: crate::cli::MemoOp, used: Option<bool>) -> color_eyre::Result<()> {
    use crate::cli::MemoOp;
    let need = match op {
        MemoOp::IgnoreMemo | MemoOp::ReplaceFee => false,
        MemoOp::SetNonce => true,
        MemoOp::SetExecutor | MemoOp::RemoveExecutor => return Ok(()),
    };
    match used {
        Some(u) if u == need => Ok(()),
        Some(true) => color_eyre::eyre::bail!(
            "the target payment is already minted; this instruction only applies before it executes"
        ),
        Some(false) => color_eyre::eyre::bail!(
            "the target payment is not minted yet; run the skip-memo recovery first, then fast-forward the nonce"
        ),
        None => color_eyre::eyre::bail!("--target is required for this instruction"),
    }
}

/// Build the `MemoData` hex for a direct-mint memo instruction. Preconditions mirror
/// `MemoInstructions.sol`: `0xE1` needs `newNonce > current` and a jump of at most `u32::MAX`
/// (`InvalidNonceIncrease` otherwise); `0xD0` refuses the zero address.
pub fn recovery_memo(
    op: crate::cli::MemoOp,
    fee_uba: u64,
    target: Option<&str>,
    nonce: Option<u64>,
    new_fee: Option<u64>,
    executor: Option<&str>,
    current_nonce: Option<u128>,
) -> color_eyre::Result<String> {
    use crate::cli::MemoOp;
    use color_eyre::eyre::{bail, eyre};
    let tx_id = || -> color_eyre::Result<[u8; 32]> {
        parse_tx_id(target.ok_or_else(|| eyre!("--target <XRPL tx hash> is required"))?)
    };
    match op {
        MemoOp::IgnoreMemo => crate::signing::encode_memo_instruction(0xE0, fee_uba, &tx_id()?),
        MemoOp::SetNonce => {
            let new = u128::from(nonce.ok_or_else(|| eyre!("--nonce is required"))?);
            let current =
                current_nonce.ok_or_else(|| eyre!("current personal-account nonce not read"))?;
            if new <= current || new - current > u128::from(u32::MAX) {
                bail!(
                    "newNonce {new} must be greater than the current nonce {current} by at most {}",
                    u32::MAX
                );
            }
            let mut body = [0_u8; 32];
            body[16..].copy_from_slice(&new.to_be_bytes());
            crate::signing::encode_memo_instruction(0xE1, fee_uba, &body)
        }
        MemoOp::ReplaceFee => {
            let new_fee = new_fee.ok_or_else(|| eyre!("--new-fee is required"))?;
            let mut body = tx_id()?.to_vec();
            body.extend_from_slice(&new_fee.to_be_bytes());
            crate::signing::encode_memo_instruction(0xE2, fee_uba, &body)
        }
        MemoOp::SetExecutor => {
            let e = executor.ok_or_else(|| eyre!("--executor is required"))?;
            let addr = Address::from(crate::signing::parse_evm_address("executor", e)?);
            crate::signing::encode_memo_instruction(0xD0, fee_uba, addr.as_slice())
        }
        MemoOp::RemoveExecutor => crate::signing::encode_memo_instruction(0xD1, fee_uba, &[]),
    }
}

fn to_u128(v: U256, what: &str) -> color_eyre::Result<u128> {
    u128::try_from(v).map_err(|_| color_eyre::eyre::eyre!("Flare RPC returned out-of-range {what}"))
}

/// Reservation fee cap (500 FLR). Decoupled from `flare::MAX_TX_FEE_WEI` (the 10 FLR gas budget
/// cap), because Flare mainnet tag reservations can exceed
/// 10 FLR. Zero is valid on networks that make tag reservation free.
const MAX_TAG_RESERVATION_FEE_WEI: u128 = 500_000_000_000_000_000_000;

fn check_tag_reservation_fee(fee: U256, destination: Address) -> Result<(), String> {
    let fee_wei = u128::try_from(fee).map_err(|_| {
        format!(
            "refusing tag reservation at {destination:#x}: reservation fee {fee} wei exceeds the supported u128 range"
        )
    })?;
    if fee_wei > MAX_TAG_RESERVATION_FEE_WEI {
        return Err(format!(
            "refusing tag reservation at {destination:#x}: reservation fee {fee} wei exceeds the {MAX_TAG_RESERVATION_FEE_WEI} wei cap"
        ));
    }
    Ok(())
}

/// Wallet provider + signer address, after the chain-id / `--yes` gate: nothing is signed before it.
async fn wallet_provider(
    rpc_url: &str,
    key: &str,
    gate: EvmGate,
) -> color_eyre::Result<(impl Provider + Clone, Address)> {
    let signer = flare::parse_evm_key(key)?;
    let address = signer.address();
    let provider = crate::flare::connect(
        ProviderBuilder::new().wallet(EthereumWallet::from(signer)),
        rpc_url,
    )?;
    gate.check(&provider).await?;
    Ok((provider, address))
}

/// `redeemAmount` (or `redeemWithTag` with a destination tag): burn `amount_uba` of the signer's
/// FXRP and have an agent pay XRP to `xrpl_address`. Returns the Flare transaction hash.
pub async fn redeem_fxrp(
    rpc_url: &str,
    key: &str,
    gate: EvmGate,
    amount_uba: u128,
    xrpl_address: &str,
    tag: Option<u64>,
    say: impl Fn(&str),
) -> color_eyre::Result<String> {
    let xrpl_address = crate::signing::require_classic_address_shape("XRPL address", xrpl_address)?;
    let (provider, me) = wallet_provider(rpc_url, key, gate).await?;
    let am_addr = flare::resolve_asset_manager_fxrp_address(provider.clone(), rpc_url).await?;
    let am = IAssetManager::new(am_addr, provider.clone());
    let fxrp = IERC20::new(am.fAsset().call().await?, provider.clone());
    let (min, balance) = tokio::try_join!(
        async { Ok::<_, color_eyre::Report>(am.minimumRedeemAmountUBA().call().await?) },
        async { Ok(fxrp.balanceOf(me).call().await?) },
    )?;
    let tag32 = check_redeem(
        amount_uba,
        to_u128(min, "minimum redeem amount")?,
        to_u128(balance, "FXRP balance")?,
        tag,
    )
    .map_err(|e| color_eyre::eyre::eyre!(e))?;
    say(&format!(
        "redeem {} FXRP from {me:#x} → {xrpl_address}{}",
        flare::uba_to_xrp_display(amount_uba),
        tag32.map_or(String::new(), |t| format!(" (destination tag {t})")),
    ));

    let amount = U256::from(amount_uba);
    let pending = match tag32 {
        None => {
            let call = am.redeemAmount(amount, xrpl_address.to_string(), Address::ZERO);
            flare::send_capped(call, &say).await?
        }
        Some(t) => {
            let call = am.redeemWithTag(
                amount,
                xrpl_address.to_string(),
                Address::ZERO,
                U256::from(t),
            );
            flare::send_capped(call, &say).await?
        }
    };
    let receipt = flare::confirm_receipt(pending, "redeem").await?;
    {
        use alloy::sol_types::SolEvent;
        for l in receipt
            .inner
            .logs()
            .iter()
            .filter(|l| l.address() == am_addr)
        {
            if let Ok(ev) = IAssetManager::RedemptionAmountIncomplete::decode_log(&l.inner) {
                say(&format!(
                    "WARNING: only part was allocated; {} XRP stays with you as FXRP",
                    flare::uba_to_xrp_display(to_u128(
                        ev.data.remainingAmountUBA,
                        "remaining amount"
                    )?)
                ));
            } else if let Ok(ev) = IAssetManager::RedemptionRequestIncomplete::decode_log(&l.inner)
            {
                say(&format!(
                    "WARNING: only part was allocated; {} lots stay with you as FXRP",
                    ev.data.remainingLots
                ));
            }
        }
    }
    Ok(format!("{:#x}", receipt.transaction_hash))
}

/// Resolve `IMintingTagManager` and verify it against `[flare.fassets] expected_tag_manager`.
/// Every tag-manager write (reserve, set, transfer) requires this pin:
/// `IMintingTagManager::transfer(address,uint256)` shares selector `0xa9059cbb` with ERC-20
/// `transfer`, so pinning prevents a hostile RPC from redirecting a tag write to FXRP.
async fn pinned_tag_manager<P: Provider + Clone>(
    provider: &P,
    rpc_url: &str,
    expected_tag_manager: Option<&str>,
) -> color_eyre::Result<IMintingTagManager::IMintingTagManagerInstance<P>> {
    let am_addr = flare::resolve_asset_manager_fxrp_address(provider.clone(), rpc_url).await?;
    let addr = IAssetManager::new(am_addr, provider.clone())
        .getMintingTagManager()
        .call()
        .await?;
    flare::check_tag_manager(addr, expected_tag_manager).map_err(|e| color_eyre::eyre::eyre!(e))?;
    Ok(IMintingTagManager::new(addr, provider.clone()))
}

/// The tag must be reserved and owned by `me` before anything is sent. Only actual revert data
/// reads as "not reserved"; transport errors and text-only node messages propagate.
async fn require_tag_owner<P: Provider>(
    manager: &IMintingTagManager::IMintingTagManagerInstance<P>,
    tag: u64,
    me: Address,
) -> color_eyre::Result<()> {
    let owner = flare::tag_owner(manager, U256::from(tag))
        .await?
        .ok_or_else(|| color_eyre::eyre::eyre!("tag {tag} is not reserved"))?;
    if owner != me {
        color_eyre::eyre::bail!("tag {tag} is owned by {owner:#x}, not by {me:#x}");
    }
    Ok(())
}

/// `reserve()`: pay `reservationFee` (FLR) for a new minting tag. Returns `(tx hash, tag id)`.
/// The manager pin and payable-value cap are checked before gas estimation or signing.
pub async fn reserve_tag(
    rpc_url: &str,
    key: &str,
    gate: EvmGate,
    expected_tag_manager: Option<&str>,
    say: impl Fn(&str),
) -> color_eyre::Result<(String, u128)> {
    let (provider, me) = wallet_provider(rpc_url, key, gate).await?;
    let manager = pinned_tag_manager(&provider, rpc_url, expected_tag_manager).await?;
    let destination = *manager.address();
    let fee = manager.reservationFee().call().await?;
    check_tag_reservation_fee(fee, destination).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let balance = provider.get_balance(me).await?;
    if balance < fee {
        color_eyre::eyre::bail!(
            "refusing tag reservation at {destination:#x}: FLR balance {balance} wei is below the reservation fee {fee} wei"
        );
    }
    say(&format!(
        "reserve a minting tag for {fee} wei FLR at {destination:#x} from {me:#x}"
    ));
    let call = manager.reserve().value(fee);
    let receipt = flare::confirm_receipt(flare::send_capped(call, say).await?, "reserve").await?;
    let tag = receipt
        .inner
        .logs()
        .iter()
        .filter(|l| l.address() == *manager.address())
        .find_map(|l| {
            l.log_decode::<IMintingTagManager::MintingTagReserved>()
                .ok()
                .filter(|e| e.inner.data.owner == me)
        })
        .ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "tag reserved ({:#x}) but no MintingTagReserved event for you was found",
                receipt.transaction_hash
            )
        })?;

    Ok((
        format!("{:#x}", receipt.transaction_hash),
        to_u128(tag.inner.data.tag, "tag id")?,
    ))
}

/// `setMintingRecipient` and / or `setAllowedExecutor` on a tag you own (manager pinned against
/// `expected_tag_manager`). An executor change only takes effect after `executorChangeAfterSeconds`
/// (printed). Returns the tx hashes.
#[allow(clippy::too_many_arguments)]
pub async fn set_tag(
    rpc_url: &str,
    key: &str,
    gate: EvmGate,
    expected_tag_manager: Option<&str>,
    tag: u64,
    recipient: Option<Address>,
    executor: Option<Address>,
    say: impl Fn(&str),
) -> color_eyre::Result<Vec<String>> {
    if recipient.is_none() && executor.is_none() {
        color_eyre::eyre::bail!("give --recipient and / or --executor");
    }
    for (what, a) in [("recipient", recipient), ("executor", executor)] {
        if a == Some(Address::ZERO) {
            color_eyre::eyre::bail!("{what} must not be the zero address");
        }
    }
    let (provider, me) = wallet_provider(rpc_url, key, gate).await?;
    let manager = pinned_tag_manager(&provider, rpc_url, expected_tag_manager).await?;
    let id = U256::from(tag);
    require_tag_owner(&manager, tag, me).await?;
    let mut hashes = Vec::new();
    if let Some(r) = recipient {
        say(&format!("tag {tag}: minting recipient → {r:#x}"));
        let call = manager.setMintingRecipient(id, r);
        let receipt =
            flare::confirm_receipt(flare::send_capped(call, &say).await?, "setMintingRecipient")
                .await?;
        hashes.push(format!("{:#x}", receipt.transaction_hash));
    }
    if let Some(e) = executor {
        let cooldown = manager.executorChangeAfterSeconds().call().await?;
        say(&format!(
            "tag {tag}: allowed executor → {e:#x} (active after {cooldown} s)"
        ));
        let call = manager.setAllowedExecutor(id, e);
        let receipt =
            flare::confirm_receipt(flare::send_capped(call, &say).await?, "setAllowedExecutor")
                .await?;
        hashes.push(format!("{:#x}", receipt.transaction_hash));
    }
    Ok(hashes)
}

/// The vault id must be registered with the matching type before an instruction naming it is
/// paid for; a wrong id would burn the fee or touch another vault.
pub async fn ensure_vault_registered(
    rpc_url: &str,
    vault_id: u16,
    protocol: crate::cli::VaultProtocol,
) -> color_eyre::Result<Address> {
    let provider = crate::flare::connect(ProviderBuilder::new(), rpc_url)?;
    let controller_addr = flare::resolve_registry_contract(
        provider.clone(),
        rpc_url,
        flare::MASTER_ACCOUNT_CONTROLLER_NAME,
    )
    .await?;
    let list = IMasterAccountController::new(controller_addr, provider)
        .getVaults()
        .call()
        .await?;
    let found = list
        .vaultIds
        .iter()
        .zip(&list.vaultAddresses)
        .zip(&list.vaultTypes)
        .find(|((id, _), _)| **id == U256::from(vault_id));
    match found {
        None => color_eyre::eyre::bail!("vault {vault_id} is not registered"),
        Some(((_, _), t)) if *t != protocol.kind() => color_eyre::eyre::bail!(
            "vault {vault_id} is type {t}, not {} ({protocol:?})",
            protocol.kind(),
        ),
        Some(((_, addr), _)) => Ok(*addr),
    }
}

/// `transfer(to, tag)`: hand a tag you own to another address. The recipient resets to the new
/// owner and the allowed executor is cleared (contract behavior). Irreversible.
/// Pinned via `expected_tag_manager`: `transfer(address,uint256)` shares selector `0xa9059cbb`
/// with ERC-20 `transfer`, preventing a hostile RPC from redirecting to FXRP.
pub async fn transfer_tag(
    rpc_url: &str,
    key: &str,
    gate: EvmGate,
    expected_tag_manager: Option<&str>,
    tag: u64,
    to: Address,
    say: impl Fn(&str),
) -> color_eyre::Result<String> {
    let (provider, me) = wallet_provider(rpc_url, key, gate).await?;
    check_tag_address("destination", to, me).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let manager = pinned_tag_manager(&provider, rpc_url, expected_tag_manager).await?;
    let id = U256::from(tag);
    require_tag_owner(&manager, tag, me).await?;
    say(&format!("transfer tag {tag}: {me:#x} → {to:#x}"));
    let call = manager.transfer(to, id);
    let receipt = flare::confirm_receipt(flare::send_capped(call, say).await?, "transfer").await?;
    Ok(format!("{:#x}", receipt.transaction_hash))
}

/// Operator XRPL address (`getXrplProviderWallets()[0]`) and `getInstructionFee(id)` in drops for
/// one Smart Account instruction id (read-only).
pub async fn instruction_route(rpc_url: &str, id: u8) -> color_eyre::Result<(String, u64)> {
    let provider = crate::flare::connect(ProviderBuilder::new(), rpc_url)?;
    let controller_addr = flare::resolve_registry_contract(
        provider.clone(),
        rpc_url,
        flare::MASTER_ACCOUNT_CONTROLLER_NAME,
    )
    .await?;
    let controller = IMasterAccountController::new(controller_addr, provider);
    let (wallets, fee) = tokio::try_join!(
        async { Ok::<_, color_eyre::Report>(controller.getXrplProviderWallets().call().await?) },
        async { Ok(controller.getInstructionFee(U256::from(id)).call().await?) },
    )?;
    let operator = wallets
        .into_iter()
        .next()
        .ok_or_else(|| color_eyre::eyre::eyre!("MasterAccountController lists no operator"))?;
    let fee = u64::try_from(fee)
        .map_err(|_| color_eyre::eyre::eyre!("Flare RPC returned out-of-range instruction fee"))?;
    Ok((operator, fee))
}

pub(crate) fn check_xrpl_tx_hash(h: &str) -> color_eyre::Result<()> {
    parse_tx_id(h).map(|_| ()).map_err(|_| {
        color_eyre::eyre::eyre!("tx_hash must be 64 hex characters (the XRPL transaction hash)")
    })
}

/// What every Flare subcommand needs once `run_flare_command` has checked the endpoint, the chain
/// and the keys.
#[derive(Clone, Copy)]
struct FlareRun<'a> {
    url: &'a str,
    /// Flare EVM key; empty for the commands that do not write on Flare.
    key: &'a str,
    gate: flare::EvmGate,
    config: &'a Config,
    args: &'a Cli,
    xrpl_rpc_url: &'a str,
    xrpl_network: &'a Network,
    credential: Option<&'a signing::SigningCredential>,
}

/// The `sa-memo` options other than the amount.
struct MemoParams {
    op: cli::MemoOp,
    fee: u64,
    target: Option<String>,
    nonce: Option<u64>,
    new_fee: Option<u64>,
    executor: Option<String>,
}

/// Print the XRPL hash first (kept even if the wait fails), then wait for validation unless
/// `--no-wait`. Stdout stays the bare hash.
async fn print_and_wait(run: &FlareRun<'_>, s: xrpl::Submitted) -> color_eyre::Result<String> {
    println!("{}", s.hash);
    if !run.args.no_wait {
        let rpc = xrpl::RpcClient::connect(run.xrpl_rpc_url)?;
        let r = xrpl::wait_validated(
            &rpc,
            &s.hash,
            s.last_ledger_sequence,
            xrpl::WAIT_POLL,
            xrpl::WAIT_LIMIT,
        )
        .await?;
        say(&format!("Validated: {r}"));
    }
    Ok(s.hash)
}

fn say(message: &str) {
    eprintln!("{message}");
}

/// Flare subcommands (`-x fxrp*`, `-x sa-*`): handled before the XRPL client because they
/// need the Flare RPC / EVM key. EVM writes need `[flare.fassets] execute = true`, the Flare EVM key,
/// an https RPC and `--yes` on Flare mainnet; every EVM write estimates gas (= simulates) first.
pub(crate) async fn run_flare_command(
    cmd: Cmd,
    config: &Config,
    args: &Cli,
    xrpl_rpc_url: &str,
    xrpl_network: &Network,
    credential: Option<signing::SigningCredential>,
    evm_key: Option<&secrecy::SecretString>,
) -> color_eyre::Result<()> {
    use secrecy::ExposeSecret;

    let url = app::resolve_flare_rpc_url(&config.flare);
    let writes = cmd.signs();
    let pair = || {
        flare::check_network_pair(xrpl_network, config.flare.network)
            .map_err(|e| color_eyre::eyre::eyre!(e))
    };
    match &cmd {
        Cmd::FxrpExecute { tx_hash, .. } => {
            pair()?;
            check_xrpl_tx_hash(tx_hash)?;
        }
        Cmd::FxrpRedeem { .. } | Cmd::SaVault { .. } | Cmd::SaMemo { .. } | Cmd::SaCall { .. } => {
            pair()?;
        }
        Cmd::SaStatus { tx_hash } => check_xrpl_tx_hash(tx_hash)?,
        _ => {}
    }
    let url = check_flare_endpoint(&url, args.allow_insecure_rpc, writes)?;
    // What the Flare reads below return decides what gets signed (operator, Core Vault, fees),
    // so the RPC must be the chain the config names before any command runs.
    flare::verify_rpc_chain(&url, config.flare.network).await?;
    // Each EVM write re-checks the chain id (and `--yes` on Flare mainnet, decided from the
    // reported chain id) on its own provider before it signs anything.
    let gate = flare::EvmGate {
        network: config.flare.network,
        yes: args.yes,
    };
    // EVM writes: opt-in + key. The key is borrowed from the caller's `Secrets`, never copied.
    let key: &str = if cmd.needs_evm_key() {
        flare::ensure_fassets_execute_enabled(config.flare.fassets.execute)?;
        evm_key
            .ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "env {} was not set at startup (Flare EVM key)",
                    config.flare.fassets.evm_key_env
                )
            })?
            .expose_secret()
    } else {
        ""
    };

    let run = FlareRun {
        url: &url,
        key,
        gate,
        config,
        args,
        xrpl_rpc_url,
        xrpl_network,
        credential: credential.as_ref(),
    };
    match cmd {
        Cmd::Fxrp { tag } => {
            let report = flare::fetch_fxrp_report(&url, tag).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::SaStatus { tx_hash } => {
            // hash checked before the chain check above
            let used = flare::smart_account_tx_used(&url, parse_tx_id(&tx_hash)?).await?;
            println!(
                "{}",
                if used {
                    "finalized"
                } else {
                    "not finalized (a payment pinned to another executor, or one nobody picked up, stays pending)"
                }
            );
        }
        Cmd::FxrpExecute {
            tx_hash,
            data,
            round,
        } => flare_fxrp_execute(&run, tx_hash, data, round).await?,
        Cmd::FxrpRedeem { amount, to, tag } => {
            let drops = xrpl::xrp_to_drops(amount.trim())?;
            let hash = redeem_fxrp(&url, key, gate, u128::from(drops), &to, tag, say).await?;
            println!("{hash}");
        }
        Cmd::FxrpTagReserve => {
            let (hash, tag) = reserve_tag(
                &url,
                key,
                gate,
                config.flare.fassets.expected_tag_manager.as_deref(),
                say,
            )
            .await?;
            println!("{hash} · reserved tag {tag}");
        }
        Cmd::FxrpTagSet {
            tag,
            recipient,
            executor,
        } => flare_fxrp_tag_set(&run, tag, recipient, executor).await?,
        Cmd::FxrpTagTransfer { tag, to } => {
            let to = alloy::primitives::Address::from(signing::parse_evm_address("--to", &to)?);
            let hash = transfer_tag(
                &url,
                key,
                gate,
                config.flare.fassets.expected_tag_manager.as_deref(),
                tag,
                to,
                say,
            )
            .await?;
            println!("{hash}");
        }
        Cmd::SaVault {
            protocol,
            action,
            vault_id,
            value,
        } => flare_sa_vault(&run, protocol, action, vault_id, value).await?,
        Cmd::SaMemo {
            op,
            amount,
            fee,
            target,
            nonce,
            new_fee,
            executor,
        } => {
            let params = MemoParams {
                op,
                fee,
                target,
                nonce,
                new_fee,
                executor,
            };
            flare_sa_memo(&run, params, amount).await?
        }
        Cmd::SaCall { amount, calls, fee } => flare_sa_call(&run, amount, calls, fee).await?,
        _ => color_eyre::eyre::bail!("not a Flare subcommand"),
    }
    Ok(())
}

/// `-x fxrp-execute`: FDC proof for an XRPL Direct Mint Payment, then `executeDirectMinting`.
async fn flare_fxrp_execute(
    run: &FlareRun<'_>,
    tx_hash: String,
    data: Option<String>,
    round: Option<u64>,
) -> color_eyre::Result<()> {
    let FlareRun {
        url,
        key,
        gate,
        config,
        ..
    } = *run;
    let data = data
        .map(|d| {
            let d = d.trim();
            hex::decode(
                d.strip_prefix("0x")
                    .or_else(|| d.strip_prefix("0X"))
                    .unwrap_or(d),
            )
            .map(alloy::primitives::Bytes::from)
        })
        .transpose()
        .map_err(|e| color_eyre::eyre::eyre!("--data must be hex: {e}"))?;
    let cfg = fdc::fdc_config(config.flare.network, |v| std::env::var(v).ok())?;
    say(&format!(
        "FDC verifier {} · DA layer {} (attestation fee + gas are paid in FLR)",
        cfg.verifier_base, cfg.da_base
    ));
    let (round, proof) = fdc::prove_xrp_payment(url, key, gate, &cfg, &tx_hash, round, say).await?;
    // Reuses the paid attestation: `--round` skips paying again.
    let rerun = fxrp_execute_rerun(run.args, &tx_hash, round, data.as_ref().map(|d| &d[..]));
    // Startup still checks the XRPL endpoints, which the rerun line leaves out.
    let rerun = format!("`{rerun}`; add your --server/--ws-server if you used them");
    say("proof ready; submitting executeDirectMinting…");
    let (hash, outcome) = flare::execute_direct_minting_with(url, key, gate, &proof, data, say)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if direct_mint_was_sent(&msg) {
                color_eyre::eyre::eyre!(
                    "{msg} (the transaction was sent; rerun only if it did not mint: {rerun})"
                )
            } else {
                color_eyre::eyre::eyre!("{msg} (retry without paying again: {rerun})")
            }
        })?;
    match outcome {
        flare::DirectMintOutcome::PaymentTooSmall { .. } => {
            color_eyre::eyre::bail!("{hash} · {outcome}")
        }
        flare::DirectMintOutcome::Delayed { .. } => println!("{hash} · {outcome}: {rerun}"),
        _ => println!("{hash} · {outcome}"),
    }
    Ok(())
}

/// `fxrp-execute` rerun line with the global flags that select the same network, accept the
/// same Flare RPC and pass the mainnet prompt (`[flare] network` / `FLARE_RPC_URL` come from
/// config/env). `--server` / `--ws-server` are left out: fxrp-execute never uses the XRPL
/// endpoints, and their URLs may carry API keys.
fn fxrp_execute_rerun(args: &Cli, tx_hash: &str, round: u64, data: Option<&[u8]>) -> String {
    use clap::ValueEnum;
    let mut s = String::from("lazyxrp");
    if let Some(v) = args.network.as_ref().and_then(ValueEnum::to_possible_value) {
        s += &format!(" --network {}", v.get_name());
    }
    if args.allow_insecure_rpc {
        s += " --allow-insecure-rpc";
    }
    if args.yes {
        s += " --yes";
    }
    s += &format!(" -x fxrp-execute {tx_hash} --round {round}");
    if let Some(d) = data {
        s += &format!(" --data 0x{}", hex::encode(d));
    }
    s
}

/// Errors `execute_direct_minting_with` raises only after the tx left (`confirm_receipt`,
/// event decode): rerunning then could double-submit, so the user must check the hash first.
fn direct_mint_was_sent(msg: &str) -> bool {
    [
        "executeDirectMinting receipt",
        "executeDirectMinting reverted",
        "Direct Mint event",
    ]
    .iter()
    .any(|m| msg.contains(m))
}

/// `-x fxrp-tag-set`: point a tag at a recipient and/or executor.
async fn flare_fxrp_tag_set(
    run: &FlareRun<'_>,
    tag: u64,
    recipient: Option<String>,
    executor: Option<String>,
) -> color_eyre::Result<()> {
    let FlareRun {
        url,
        key,
        gate,
        config,
        ..
    } = *run;
    let parse = |label: &str, v: Option<String>| {
        v.map(|s| signing::parse_evm_address(label, &s).map(alloy::primitives::Address::from))
            .transpose()
    };
    let hashes = set_tag(
        url,
        key,
        gate,
        config.flare.fassets.expected_tag_manager.as_deref(),
        tag,
        parse("--recipient", recipient)?,
        parse("--executor", executor)?,
        say,
    )
    .await?;
    println!("{}", hashes.join("\n"));
    Ok(())
}

/// `-x sa-vault`: a vault deposit / redeem instruction through the Smart Account operator.
async fn flare_sa_vault(
    run: &FlareRun<'_>,
    protocol: cli::VaultProtocol,
    action: cli::VaultAction,
    vault_id: u16,
    value: u128,
) -> color_eyre::Result<()> {
    let FlareRun {
        url,
        config,
        args,
        xrpl_rpc_url,
        xrpl_network,
        credential,
        ..
    } = *run;
    let id = protocol.instruction_id(action);
    ensure_vault_registered(url, vault_id, protocol).await?;
    let (operator, fee_drops) = instruction_route(url, id).await?;
    let reference = signing::encode_vault_instruction(id, 0, value, vault_id)?;
    say(&format!(
        "instruction 0x{id:02x} · vault {vault_id} · value {value} · memo {} · fee {} XRP → operator {operator}",
        signing::smart_account_memo_data(&reference),
        flare::uba_to_xrp_display(u128::from(fee_drops)),
    ));
    let params = xrpl::SmartAccountInstructionParams {
        op: xrpl::SmartAccountOp::Vault {
            op: xrpl::SmartAccountVaultOp {
                instruction_id: id,
                vault_id,
            },
            value,
        },
        operator_xrpl: operator,
        fee_drops,
        skip_mainnet_prompt: args.yes,
        network: *xrpl_network,
    };
    let hash = xrpl::run_smart_account_instruction(
        xrpl_rpc_url,
        xrpl_network,
        config.flare.network,
        params,
        config.flare.smart_accounts.expected_operator.as_deref(),
        credential,
    )
    .await
    .map_err(|e| color_eyre::eyre::eyre!(e))?;
    print_and_wait(run, hash).await?;
    Ok(())
}

/// `-x sa-memo`: a Smart Account recovery / pinning memo as a Direct Mint Payment.
async fn flare_sa_memo(
    run: &FlareRun<'_>,
    params: MemoParams,
    amount: String,
) -> color_eyre::Result<()> {
    let FlareRun {
        url,
        args,
        credential,
        ..
    } = *run;
    let MemoParams {
        op,
        fee,
        target,
        nonce,
        new_fee,
        executor,
    } = params;
    let info = flare::fetch_fxrp_direct_mint_info(url).await?;
    flare::check_direct_mint_open(&info, &amount).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let me = credential
        .as_ref()
        .ok_or_else(|| color_eyre::eyre::eyre!("no signing key"))?
        .address()?;
    let target_id = target.as_deref().map(parse_tx_id).transpose()?;
    let state = flare::fetch_memo_state(url, &me, target_id).await?;
    check_target_state(op, state.target_used)?;
    let current_nonce = Some(state.nonce);
    if state.executor != alloy::primitives::Address::ZERO {
        say(&format!(
            "executor pinned to {:#x}: only it can finalize this payment (0xD0 / 0xD1 bypass the pin)",
            state.executor
        ));
    } else if matches!(op, cli::MemoOp::SetExecutor) {
        say(
            "no executor is pinned yet; after this, only the pinned one can finalize memo payments",
        );
    }
    let memo = recovery_memo(
        op,
        fee,
        target.as_deref(),
        nonce,
        new_fee,
        executor.as_deref(),
        current_nonce,
    )?;
    say(&format!(
        "memo {memo} · {amount} XRP → Core Vault {} (finalize afterwards with `fxrp-execute <tx> --data 0x`)",
        info.core_vault_xrpl
    ));
    let hash = send_direct_mint(run, &info, amount, fee, memo).await?;
    // Only a pinned executor can finalize E0 / E1 / E2 (0xD0 / 0xD1 bypass the pin), so a
    // public executor is not worth waiting for then.
    let pinned_blocks = state.executor != alloy::primitives::Address::ZERO
        && !matches!(op, cli::MemoOp::SetExecutor | cli::MemoOp::RemoveExecutor);
    if pinned_blocks {
        say(&format!(
            "executor {:#x} is pinned: only it can finalize this payment — run \
             `lazyxrp -x fxrp-execute {hash} --data 0x` from that key (needs \
             [flare.fassets] execute, FLARE_EVM_KEY and FLR)",
            state.executor
        ));
    } else {
        await_public_executor(url, &hash, !args.no_wait, say).await;
    }
    Ok(())
}

/// `-x sa-call`: contract calls from the personal Smart Account (instruction `0xFE`).
async fn flare_sa_call(
    run: &FlareRun<'_>,
    amount: String,
    calls: Vec<String>,
    fee: u64,
) -> color_eyre::Result<()> {
    let FlareRun {
        url, credential, ..
    } = *run;
    let info = flare::fetch_fxrp_direct_mint_info(url).await?;
    flare::check_direct_mint_open(&info, &amount).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let me = credential
        .as_ref()
        .ok_or_else(|| color_eyre::eyre::eyre!("no signing key"))?
        .address()?;
    let state = flare::fetch_memo_state(url, &me, None).await?;
    if state.executor != alloy::primitives::Address::ZERO {
        say(&format!(
            "executor pinned to {:#x}: only it can finalize this payment",
            state.executor
        ));
    }
    let (user_op, memo) = build_user_operation(state.personal, state.nonce, &calls, fee)?;
    say(&format!(
        "personal account {:#x} · nonce {} · {} call(s) · memo {memo}",
        state.personal,
        state.nonce,
        calls.len()
    ));
    say(&format!(
        "after the payment validates, finalize with: fxrp-execute <tx> --data 0x{}",
        hex::encode(&user_op)
    ));
    send_direct_mint(run, &info, amount, fee, memo).await?;
    say(
        "a public executor cannot finalize this: it needs the user-operation bytes above. \
         Hand them to an executor you trust, or run fxrp-execute yourself (needs \
         [flare.fassets] execute, FLARE_EVM_KEY and FLR)",
    );
    Ok(())
}

/// Send the Direct Mint Payment that carries `memo` to the Core Vault and print its hash.
async fn send_direct_mint(
    run: &FlareRun<'_>,
    info: &xrpl::FxrpDirectMintInfo,
    amount: String,
    fee: u64,
    memo: String,
) -> color_eyre::Result<String> {
    let FlareRun {
        config,
        args,
        xrpl_rpc_url,
        xrpl_network,
        credential,
        ..
    } = *run;
    let params = xrpl::FxrpDirectMintPaymentParams {
        core_vault_xrpl: info.core_vault_xrpl.clone(),
        min_fee_uba: info.min_fee_uba,
        fee_bips: info.fee_bips,
        executor_fee_uba: u128::from(fee),
        flare_recipient: String::new(),
        amount_xrp: amount,
        custom_memo: Some(memo),
        skip_mainnet_prompt: args.yes,
        network: *xrpl_network,
    };
    let hash = xrpl::run_direct_mint_payment(
        xrpl_rpc_url,
        xrpl_network,
        config.flare.network,
        params,
        config.flare.fassets.expected_core_vault.as_deref(),
        credential,
    )
    .await
    .map_err(|e| color_eyre::eyre::eyre!(e))?;
    print_and_wait(run, hash).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::sol_types::SolCall as _;

    alloy::sol! {
        function getContractAddressByName(string memory _name) external view returns (address);
    }

    /// TC-341: redeem validation (zero, minimum, balance, tag width) and tag-address guards.
    #[test]
    fn redeem_and_tag_guards() {
        let min = 5_000_000;
        assert!(check_redeem(0, min, 10_000_000, None).is_err());
        assert!(
            check_redeem(4_999_999, min, 10_000_000, None)
                .unwrap_err()
                .contains("minimumRedeemAmountUBA")
        );
        assert_eq!(check_redeem(5_000_000, min, 10_000_000, None), Ok(None));
        assert!(
            check_redeem(10_000_001, min, 10_000_000, None)
                .unwrap_err()
                .contains("exceeds")
        );
        assert_eq!(
            check_redeem(5_000_000, min, 10_000_000, Some(4_294_967_295)),
            Ok(Some(u32::MAX))
        );
        assert!(check_redeem(5_000_000, min, 10_000_000, Some(4_294_967_296)).is_err());

        let me = Address::repeat_byte(1);
        assert!(check_tag_address("to", Address::ZERO, me).is_err());
        assert!(check_tag_address("to", me, me).is_err());
        assert!(check_tag_address("to", Address::repeat_byte(2), me).is_ok());
    }

    /// The RPC-selected reservation value is payable only within the explicit 500 FLR cap (above
    /// the 10 FLR gas budget cap). Errors identify both the value and destination so an operator
    /// never has to infer what was refused.
    #[test]
    fn tag_reservation_fee_is_capped() {
        let destination = Address::repeat_byte(0x77);
        assert!(check_tag_reservation_fee(U256::ZERO, destination).is_ok());
        assert!(
            check_tag_reservation_fee(U256::from(flare::MAX_TX_FEE_WEI + 1), destination).is_ok()
        );
        assert!(
            check_tag_reservation_fee(U256::from(MAX_TAG_RESERVATION_FEE_WEI), destination).is_ok()
        );
        let too_high =
            check_tag_reservation_fee(U256::from(MAX_TAG_RESERVATION_FEE_WEI + 1), destination)
                .unwrap_err();
        assert!(too_high.contains("500000000000000000001"), "{too_high}");
        assert!(
            too_high.contains(&format!("{destination:#x}")),
            "{too_high}"
        );
        let overflow = check_tag_reservation_fee(U256::MAX, destination).unwrap_err();
        assert!(overflow.contains(&U256::MAX.to_string()), "{overflow}");
        assert!(
            overflow.contains(&format!("{destination:#x}")),
            "{overflow}"
        );
    }

    /// TC-342: vault instruction layout `[id | wallet | value(10) | 2 ignored | vaultId | 16 ignored]`
    /// (matches the memo printed by a live `-x sa-vault` dry run), and only vault ids encode.
    #[test]
    fn vault_instruction_layout() {
        use crate::signing::{encode_vault_instruction, smart_account_memo_data};
        let r = encode_vault_instruction(0x11, 0, 1_000_000, 1).unwrap();
        assert_eq!(
            smart_account_memo_data(&r),
            "1100000000000000000f42400000000100000000000000000000000000000000"
        );
        let r = encode_vault_instruction(0x23, 0, 20_251_218, 0x0203).unwrap();
        assert_eq!((r[0], &r[12..16]), (0x23, &[0, 0, 2, 3][..]));
        // Not vault ids: FXRP instructions, legacy CRT ids, junk.
        for id in [0x01, 0x02, 0x10, 0x20, 0x00, 0xFF] {
            assert!(encode_vault_instruction(id, 0, 1, 1).is_err(), "{id:#x}");
        }
        assert!(encode_vault_instruction(0x11, 0, 0, 1).is_err());
    }

    /// TC-344: memo recovery layouts from `MemoInstructions.sol` (lengths 42 / 42 / 50 / 30 / 10)
    /// and the client-side preconditions (nonce window, required fields, zero executor).
    #[test]
    fn recovery_memo_layouts_and_preconditions() {
        use crate::cli::MemoOp::*;
        let tx = "AB".repeat(32);
        let m = recovery_memo(IgnoreMemo, 7, Some(&tx), None, None, None, None).unwrap();
        assert_eq!(m.len(), 84);
        assert_eq!(&m[..20], "e0000000000000000007");
        assert_eq!(&m[20..], tx.to_lowercase());
        assert!(recovery_memo(IgnoreMemo, 0, Some("00"), None, None, None, None).is_err());
        assert!(recovery_memo(IgnoreMemo, 0, None, None, None, None, None).is_err());

        // newNonce > current, jump <= u32::MAX; big-endian in the last 32 bytes.
        let m = recovery_memo(SetNonce, 0, None, Some(9), None, None, Some(5)).unwrap();
        assert_eq!(m.len(), 84);
        assert!(m.starts_with("e1") && m.ends_with("0000000000000009"));
        assert!(recovery_memo(SetNonce, 0, None, Some(5), None, None, Some(5)).is_err());
        assert!(recovery_memo(SetNonce, 0, None, Some(3), None, None, Some(5)).is_err());
        let max = u64::from(u32::MAX);
        assert!(recovery_memo(SetNonce, 0, None, Some(5 + max), None, None, Some(5)).is_ok());
        assert!(recovery_memo(SetNonce, 0, None, Some(6 + max), None, None, Some(5)).is_err());
        assert!(recovery_memo(SetNonce, 0, None, Some(9), None, None, None).is_err());

        let m = recovery_memo(ReplaceFee, 1, Some(&tx), None, Some(2), None, None).unwrap();
        assert_eq!(m.len(), 100);
        assert!(m.ends_with("0000000000000002"));
        assert!(recovery_memo(ReplaceFee, 1, Some(&tx), None, None, None, None).is_err());

        let a = "0x1111111111111111111111111111111111111111";
        let m = recovery_memo(SetExecutor, 0, None, None, None, Some(a), None).unwrap();
        assert_eq!(m.len(), 60);
        assert!(m.ends_with(&"11".repeat(20)));
        let zero = "0x0000000000000000000000000000000000000000";
        assert!(recovery_memo(SetExecutor, 0, None, None, None, Some(zero), None).is_err());
        assert_eq!(
            recovery_memo(RemoveExecutor, 3, None, None, None, None, None).unwrap(),
            "d1000000000000000003"
        );

        // Target state: E0 / E2 only while unminted, E1 only after minted.
        assert!(check_target_state(IgnoreMemo, Some(false)).is_ok());
        assert!(check_target_state(IgnoreMemo, Some(true)).is_err());
        assert!(check_target_state(ReplaceFee, Some(true)).is_err());
        assert!(check_target_state(SetNonce, Some(true)).is_ok());
        assert!(check_target_state(SetNonce, Some(false)).is_err());
        assert!(check_target_state(SetNonce, None).is_err());
        assert!(check_target_state(RemoveExecutor, None).is_ok());
    }

    /// TC-345: `0xFE` user operation. The memo hash commits to `abi.encode(PackedUserOperation)`,
    /// which decodes back to the same operation (the controller does `abi.decode(_data, (PackedUserOperation))`).
    #[test]
    fn user_operation_encoding_and_memo() {
        use alloy::sol_types::SolValue;
        let personal = Address::repeat_byte(0xAA);
        let target = format!("{:#x}", Address::repeat_byte(0xBB));
        let calls = vec![format!("{target}:0Xdeadbeef"), format!("{target}:0x")];
        let (bytes, memo) = build_user_operation(personal, 7, &calls, 9).unwrap();
        let op = <PackedUserOperation as SolValue>::abi_decode(&bytes).unwrap();
        assert_eq!((op.sender, op.nonce), (personal, U256::from(7)));
        assert!(op.signature.is_empty() && op.initCode.is_empty());
        let inner = executeUserOpCall::abi_decode(&op.callData).unwrap();
        assert_eq!(inner.calls.len(), 2);
        assert_eq!(inner.calls[0].data.as_ref(), &[0xde, 0xad, 0xbe, 0xef]);
        // memo = [0xFE | wallet 0 | fee 9 (u64 BE) | keccak256(bytes)]
        let m = hex::decode(&memo).unwrap();
        assert_eq!(m.len(), 42);
        assert_eq!((m[0], m[1], &m[2..10]), (0xFE, 0, &9_u64.to_be_bytes()[..]));
        assert_eq!(&m[10..], alloy::primitives::keccak256(&bytes).as_slice());
        // Refused: no calls, bad/zero target, non-hex data, missing `:DATA`.
        assert!(build_user_operation(personal, 0, &[], 0).is_err());
        assert!(build_user_operation(personal, 0, &["0x12:0x".into()], 0).is_err());
        assert!(
            build_user_operation(personal, 0, &[format!("{:#x}:0x", Address::ZERO)], 0).is_err()
        );
        assert!(build_user_operation(personal, 0, &[format!("{target}:zz")], 0).is_err());
        assert!(build_user_operation(personal, 0, &[target], 0).is_err());
    }

    /// TC-366: the wait returns as soon as the check turns true, reports "not yet" (not an
    /// error) once the limit passes, and surfaces a failed read instead of hiding it as "not yet".
    #[tokio::test]
    async fn wait_finalized_polls_until_true_then_gives_up() {
        use std::{cell::Cell, time::Duration};

        let calls = Cell::new(0);
        let on_third = || {
            calls.set(calls.get() + 1);
            let done = calls.get() == 3;
            async move { Ok(done) }
        };
        let tick = Duration::from_millis(1);
        assert!(
            wait_finalized(on_third, tick, Duration::from_secs(5))
                .await
                .unwrap()
        );
        assert_eq!(calls.get(), 3);

        let never = || async { Ok(false) };
        assert!(!wait_finalized(never, tick, Duration::ZERO).await.unwrap());

        let broken = || async { Err(color_eyre::eyre::eyre!("rpc down")) };
        let e = wait_finalized(broken, tick, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("rpc down"));
    }
    /// TC-366: a Flare read failure after the XRPL payment validated is only reported (with the
    /// `sa-status` re-check hint) — the function returns `()`, so it cannot fail the command and
    /// invite a second Core Vault payment. A bad hash and `--no-wait` are reported the same way.
    #[tokio::test]
    async fn await_public_executor_reports_instead_of_failing() {
        use std::cell::RefCell;

        let hash = "ab".repeat(32);
        let lines = RefCell::new(Vec::<String>::new());
        let say = |m: &str| lines.borrow_mut().push(m.to_string());
        await_public_executor("http://127.0.0.1:1", &hash, true, say).await;
        await_public_executor("http://127.0.0.1:1", &hash, false, say).await;
        await_public_executor("http://127.0.0.1:1", "zz", true, say).await;
        let lines = lines.into_inner();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("check failed") && l.contains("sa-status")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("not waiting")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("bad tx hash")), "{lines:?}");
    }

    /// `set_tag` and `transfer_tag` refuse when `expected_tag_manager` is absent or mismatches
    /// the RPC-returned address, and never reach `eth_estimateGas` or `eth_sendRawTransaction`
    /// (ERC-20 `transfer(address,uint256)` selector `0xa9059cbb` collision guard).
    #[tokio::test]
    async fn tag_writes_refuse_unpinned_or_mismatched_manager_before_gas_or_send() {
        use alloy::primitives::address;
        use serde_json::json;

        use crate::config::FlareNetwork;
        use crate::test_support::rpc_mock;

        const REGISTRY: Address = address!("aD67FE66660Fb8dFE9d6b1b4240d8650e30F6019");
        let asset_manager = Address::repeat_byte(0xa1);
        let rpc_manager = Address::repeat_byte(0x99);
        let pinned_manager = format!("{:#x}", Address::repeat_byte(0x44));
        let target = Address::repeat_byte(0x22);
        let key = format!("0x{}", "11".repeat(32));
        let gate = EvmGate {
            network: FlareNetwork::Coston2,
            yes: true,
        };

        let mock_rpc = move || {
            let respond = move |req: &serde_json::Value| {
                let result = match req["method"].as_str().unwrap_or_default() {
                    "eth_chainId" => json!("0x72"),
                    "eth_call" => {
                        let call = &req["params"][0];
                        let to: Address = call["to"].as_str().unwrap().parse().unwrap();
                        let input = call["input"].as_str().or(call["data"].as_str()).unwrap();
                        let input = hex::decode(input.trim_start_matches("0x")).unwrap();
                        let out = if to == REGISTRY {
                            let name = getContractAddressByNameCall::abi_decode(&input)
                                .unwrap()
                                ._name;
                            assert_eq!(name, "AssetManagerFXRP");
                            getContractAddressByNameCall::abi_encode_returns(&asset_manager)
                        } else if to == asset_manager {
                            assert_eq!(
                                input.as_slice(),
                                IAssetManager::getMintingTagManagerCall::SELECTOR.as_slice()
                            );
                            IAssetManager::getMintingTagManagerCall::abi_encode_returns(
                                &rpc_manager,
                            )
                        } else {
                            panic!("unexpected eth_call target {to:#x}");
                        };
                        json!(format!("0x{}", hex::encode(out)))
                    }
                    other => panic!("unexpected local RPC method: {other}"),
                };
                json!({"jsonrpc": "2.0", "id": req["id"].clone(), "result": result})
            };
            async move {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                    .await
                    .expect("bind");
                let url = format!("http://{}", listener.local_addr().expect("addr"));
                let server = tokio::spawn(rpc_mock::serve_raw(listener, 3, respond));
                (url, server)
            }
        };

        for (expected, needle) in [
            (None, "expected_tag_manager"),
            (
                Some(pinned_manager.as_str()),
                "differs from expected_tag_manager",
            ),
        ] {
            let (url, server) = mock_rpc().await;
            let err = set_tag(&url, &key, gate, expected, 7, Some(target), None, |_| {})
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("refusing to sign") && err.contains(needle),
                "set_tag({expected:?}): {err}"
            );
            let requests = server.await.expect("join").expect("serve");
            let methods = rpc_mock::methods(&requests);
            assert_eq!(methods, ["eth_chainId", "eth_call", "eth_call"]);
            assert!(!methods.contains(&"eth_estimateGas"));
            assert!(!methods.contains(&"eth_sendRawTransaction"));

            let (url, server) = mock_rpc().await;
            let err = transfer_tag(&url, &key, gate, expected, 7, target, |_| {})
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("refusing to sign") && err.contains(needle),
                "transfer_tag({expected:?}): {err}"
            );
            let requests = server.await.expect("join").expect("serve");
            let methods = rpc_mock::methods(&requests);
            assert_eq!(methods, ["eth_chainId", "eth_call", "eth_call"]);
            assert!(!methods.contains(&"eth_estimateGas"));
            assert!(!methods.contains(&"eth_sendRawTransaction"));
        }
    }
}

#[cfg(test)]
mod flare_command_tests {
    use clap::Parser;

    use super::*;
    use crate::test_support::{TestEnvGuard, env_lock_async};

    /// The fxrp-execute rerun hint keeps the flags that chose the network, accepted the Flare
    /// RPC and passed the mainnet prompt, but not the XRPL endpoints (they may carry API keys);
    /// once the tx was sent the error says to check the hash instead of "retry".
    #[test]
    fn fxrp_execute_rerun_keeps_network_flags() {
        let args = Cli::try_parse_from([
            "lazyxrp",
            "--network",
            "mainnet",
            "--server",
            "https://s/?key=k",
            "--ws-server",
            "wss://w/?key=k",
            "--allow-insecure-rpc",
            "--yes",
            "-x",
            "info",
        ])
        .expect("argv");
        assert_eq!(
            fxrp_execute_rerun(&args, "AB", 7, Some(&[1, 2])),
            "lazyxrp --network mainnet --allow-insecure-rpc --yes -x fxrp-execute AB --round 7 --data 0x0102"
        );

        // The after-send errors as `flare::confirm_receipt` / the event decoder format them.
        let timeout = format!(
            "executeDirectMinting receipt was not confirmed within {} seconds (0x1)",
            flare::RECEIPT_WAIT_TIMEOUT.as_secs()
        );
        let am = alloy::primitives::Address::ZERO;
        let out_of_range = alloy::rpc::types::Log {
            inner: alloy::primitives::Log {
                address: am,
                data: alloy::sol_types::SolEvent::encode_log_data(
                    &flare::IAssetManager::DirectMintingDelayed {
                        transactionId: alloy::primitives::B256::ZERO,
                        amount: alloy::primitives::U256::from(5),
                        executionAllowedAt: alloy::primitives::U256::MAX,
                    },
                ),
            },
            ..Default::default()
        };
        let decode = flare::decode_direct_minting_outcome(&[out_of_range], am)
            .expect_err("out-of-range event")
            .to_string();
        for msg in [
            timeout.as_str(),
            "executeDirectMinting reverted: 0x1",
            &decode,
        ] {
            assert!(direct_mint_was_sent(msg), "{msg}");
        }
        assert!(!direct_mint_was_sent("executeDirectMinting send failed: x"));
    }

    /// TC-374: a Flare subcommand refuses, in order, an XRPL / Flare network that do not pair, a
    /// malformed XRPL transaction hash and a plain-http Flare RPC for a signing command, all
    /// before anything is sent to the network (the chain check is the first request).
    #[tokio::test]
    async fn run_flare_command_refuses_before_any_network_io() {
        let _lock = env_lock_async().await;
        let env = TestEnvGuard::new(&["FLARE_RPC_URL"]);
        // unreachable: any request that slips past the checks fails with a connect error
        env.set("FLARE_RPC_URL", "https://127.0.0.1:1");
        let config = Config::default();
        let run = |argv: &[&str], network: Network| {
            let args =
                Cli::try_parse_from(["lazyxrp", "-x"].into_iter().chain(argv.iter().copied()))
                    .expect("argv");
            let cmd = args.command.clone().expect("command");
            let config = &config;
            async move {
                run_flare_command(
                    cmd,
                    config,
                    &args,
                    "https://xrpl.invalid",
                    &network,
                    None,
                    None,
                )
                .await
                .expect_err("must refuse")
                .to_string()
            }
        };
        let redeem = ["fxrp-redeem", "1", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh"];

        // default [flare] network is Flare mainnet: a Testnet session does not pair with it
        for argv in [
            &redeem[..],
            &["sa-call", "1", "--call", "0xab:0x"],
            &["sa-status", "x"],
        ] {
            let msg = run(argv, Network::Testnet).await;
            if argv[0] == "sa-status" {
                assert!(msg.contains("64 hex"), "{argv:?}: {msg}"); // read-only: no pairing
            } else {
                assert!(msg.contains("does not pair"), "{argv:?}: {msg}");
            }
        }
        // pairing is checked before the hash
        let msg = run(&["fxrp-execute", "xyz"], Network::Testnet).await;
        assert!(msg.contains("does not pair"), "{msg}");
        let msg = run(&["fxrp-execute", "xyz"], Network::Mainnet).await;
        assert!(msg.contains("64 hex"), "{msg}");

        // plain http is refused for a signing command once the networks pair
        env.set("FLARE_RPC_URL", "http://127.0.0.1:9");
        let msg = run(&redeem, Network::Mainnet).await;
        assert!(msg.contains("insecure"), "{msg}");
    }

    /// TC-389: `sa-memo` and `sa-call` refuse while minting is paused on Flare, before the XRPL
    /// node is asked anything; with minting open they get as far as `simulate`.
    #[tokio::test]
    async fn direct_mint_memo_commands_refuse_a_paused_mint() {
        use crate::test_support::flare_mock::{self as mock, Views};

        let mut config = Config::default();
        config.flare.network = crate::config::FlareNetwork::Coston2;
        config.flare.fassets.expected_core_vault = Some(mock::VAULT.into());
        let args = Cli::try_parse_from(["lazyxrp", "-x", "info"]).expect("argv");
        let credential = crate::test_support::credential();
        let run = async |views: Views, call: bool| {
            mock::run(views, async |url: String| {
                let run = FlareRun {
                    url: &url,
                    key: "",
                    gate: flare::EvmGate {
                        network: config.flare.network,
                        yes: false,
                    },
                    config: &config,
                    args: &args,
                    xrpl_rpc_url: &url,
                    xrpl_network: &Network::Testnet,
                    credential: Some(&credential),
                };
                let amount = "5".to_string();
                let fee = mock::EXECUTOR_FEE_UBA;
                let out = if call {
                    let calls = vec![format!("0x{}:0x", "11".repeat(20))];
                    flare_sa_call(&run, amount, calls, fee).await
                } else {
                    let params = MemoParams {
                        op: cli::MemoOp::RemoveExecutor,
                        fee,
                        target: None,
                        nonce: None,
                        new_fee: None,
                        executor: None,
                    };
                    flare_sa_memo(&run, params, amount).await
                };
                out.expect_err("must stop before signing").to_string()
            })
            .await
        };

        for call in [false, true] {
            let (msg, xrpl) = run(Views::default(), call).await;
            assert!(msg.contains("stoppedAtSimulate"), "{msg}");
            assert_eq!(xrpl.last().map(String::as_str), Some("simulate"));

            let paused = Views {
                paused: true,
                ..Views::default()
            };
            let (msg, xrpl) = run(paused, call).await;
            assert!(msg.contains("minting is paused"), "{msg}");
            assert!(xrpl.is_empty(), "XRPL node got {xrpl:?}");
        }
    }
}
