//! **lazyxrp** — terminal UI and script CLI for the XRP Ledger (plus Xahau and Flare reads).
//!
//! This crate is an **application**. The library target only exists so the `lazyxrp` and `rp`
//! binaries share code; [`run`] and [`run_rp`] are its whole public API, with no stability
//! guarantee beyond them. Usage, keys, configuration and the script CLI (`lazyxrp -x …`) are
//! documented in the [README](https://github.com/boborder/lazyxrp#readme).
//!
//! ```text
//! cargo install lazyxrp --locked
//! lazyxrp                                   # TUI (mainnet by default)
//! lazyxrp --network testnet -x faucet       # fresh funded testnet wallet
//! lazyxrp -x send <r-address> --amount 1    # simulate → sign → submit → wait for validation
//! ```
//!
//! Safety model: every write is simulated before signing, mainnet/Xahau writes need `--yes` or a
//! confirmation, the endpoint's `network_id` must match the selected network, and signing over
//! plain `http://`/`ws://` is refused. See
//! [SECURITY.md](https://github.com/boborder/lazyxrp/blob/main/SECURITY.md).
use clap::Parser;
use cli::{Cli, Cmd, RpCli};
use config::{Config, Secrets};
use network::Network;
use std::env;
use std::path::Path;

mod action;
mod app;
mod cli;
mod components;
mod config;
mod coverage;
mod errors;
mod fdc;
mod flare;
mod flare_cmd;
mod logging;
mod network;
mod signing;
#[cfg(test)]
mod test_support;
mod tui;
mod uninstall;
mod xrpl;

#[derive(Clone, Copy)]
enum EndpointKind {
    Http,
    Ws,
}

fn ensure_secure_endpoint(
    url: &str,
    kind: EndpointKind,
    allow_insecure: bool,
) -> color_eyre::Result<String> {
    let trimmed = url.trim();
    let ok = match kind {
        EndpointKind::Http => {
            trimmed.starts_with("https://") || (allow_insecure && trimmed.starts_with("http://"))
        }
        EndpointKind::Ws => {
            trimmed.starts_with("wss://") || (allow_insecure && trimmed.starts_with("ws://"))
        }
    };
    if ok {
        return Ok(trimmed.to_string());
    }
    let expected = match kind {
        EndpointKind::Http => "https:// (or http:// with --allow-insecure-rpc)",
        EndpointKind::Ws => "wss:// (or ws:// with --allow-insecure-rpc)",
    };
    color_eyre::eyre::bail!("refusing insecure RPC/WS URL '{trimmed}'; expected {expected}")
}

fn is_insecure_endpoint(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("ws://")
}

fn refuses_insecure_signing(rpc_url: &str, ws_url: &str, has_signing_credential: bool) -> bool {
    has_signing_credential && (is_insecure_endpoint(rpc_url) || is_insecure_endpoint(ws_url))
}

/// Flare RPC answers choose the Core Vault Payment destination and the EVM tx
/// target/fees, so the XRPL endpoint rules apply to it too.
fn check_flare_endpoint(
    url: &str,
    allow_insecure: bool,
    has_signing_credential: bool,
) -> color_eyre::Result<String> {
    let url = ensure_secure_endpoint(url, EndpointKind::Http, allow_insecure)?;
    if has_signing_credential && is_insecure_endpoint(&url) {
        color_eyre::eyre::bail!(
            "refusing signing operations over insecure Flare RPC; use an https:// endpoint"
        );
    }
    Ok(url)
}

fn sanitize_rate(rate: f64, default: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate.clamp(0.1, 120.0)
    } else {
        default
    }
}

fn resolve_ws_url(args: &Cli, config: &Config, network: &Network) -> String {
    args.ws_server
        .clone()
        .or_else(|| env_nonempty(config::XRPL_WS_SERVER_ENV))
        .or_else(|| config.xrpl.ws_server.clone())
        .unwrap_or_else(|| network.ws_url().to_string())
}

/// Env rung of the URL precedence: trimmed, blank = unset (same rule as `Config::new`).
fn env_nonempty(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn argv0_basename() -> String {
    env::args_os()
        .next()
        .map(|a| {
            Path::new(&a)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

fn is_rp_alias_bin(name: &str) -> bool {
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    stem.eq_ignore_ascii_case("rp")
}

fn resolve_rpc_url(cli_server: Option<String>, config: &Config, network: &Network) -> String {
    cli_server
        .or_else(|| env_nonempty(config::XRPL_RPC_SERVER_ENV))
        .or_else(|| config.xrpl.rpc_server.clone())
        .unwrap_or_else(|| network.rpc_url().to_string())
}

async fn run_rp_inner() -> color_eyre::Result<()> {
    let args = RpCli::parse();
    let config = Config::new()?;
    crate::logging::init(config.resolved_data_dir())?;
    let network = args.network.unwrap_or(config.xrpl.network);
    let rpc_url = ensure_secure_endpoint(
        &resolve_rpc_url(args.server.clone(), &config, &network),
        EndpointKind::Http,
        args.allow_insecure_rpc,
    )?;
    let target = args.resolved_target()?;
    xrpl::execute_rp_lookup(&rpc_url, target).await
}

/// Entry for the `rp` binary (and argv0 `rp` symlink via [`run`]).
pub async fn run_rp() -> color_eyre::Result<()> {
    crate::errors::init()?;
    run_rp_inner().await
}

fn ensure_uninstall_standalone(args: &Cli) -> color_eyre::Result<()> {
    if args.command.is_some() {
        color_eyre::eyre::bail!("`--self-uninstall` cannot be combined with a subcommand");
    }
    Ok(())
}

/// Entry for the `lazyxrp` binary (TUI + full CLI). Also accepts argv0 `rp` symlink.
pub async fn run() -> color_eyre::Result<()> {
    crate::errors::init()?;

    if is_rp_alias_bin(&argv0_basename()) {
        return run_rp_inner().await;
    }

    let args = Cli::parse();
    if args.self_uninstall {
        ensure_uninstall_standalone(&args)?;
        // Self-uninstall is the recovery path: a config.toml that no longer parses (or a
        // missing field) must not block removing the binary and its dirs.
        let config = Config::new().unwrap_or_else(|err| {
            eprintln!("lazyxrp: warning: {err:#}; uninstalling with default paths");
            Config::default()
        });
        return uninstall::perform_self_uninstall(&config, args.yes);
    }

    let mut config = Config::new()?;
    crate::logging::init(config.resolved_data_dir())?;
    if args.seed.is_some() {
        eprintln!(
            "lazyxrp: warning: --seed exposes the family seed in process argv and shell history; prefer XRPL_SEED or config"
        );
    }
    if args.mnemonic.is_some() {
        eprintln!(
            "lazyxrp: warning: --mnemonic exposes the BIP39 phrase in process argv and shell history; prefer XRPL_MNEMONIC or config"
        );
    }
    config.apply_cli_credentials(args.seed.as_deref(), args.mnemonic.as_deref());
    // Secrets leave the config here: what is shared as `Arc<Config>` carries none.
    let mut secrets = config.take_secrets();
    let (credential, watch_address) = resolve_credentials(
        &mut secrets,
        args.watch,
        args.account.is_some() || args.command.is_some(),
    )?;
    let network = args.network.unwrap_or(config.xrpl.network);
    let rpc_url = ensure_secure_endpoint(
        &resolve_rpc_url(args.server.clone(), &config, &network),
        EndpointKind::Http,
        args.allow_insecure_rpc,
    )?;
    let ws_url = ensure_secure_endpoint(
        &resolve_ws_url(&args, &config, &network),
        EndpointKind::Ws,
        args.allow_insecure_rpc,
    )?;
    if refuses_insecure_signing(&rpc_url, &ws_url, credential.is_some()) {
        color_eyre::eyre::bail!(
            "refusing signing operations over insecure RPC/WS; use https:// and wss:// endpoints"
        );
    }
    let tick_rate = sanitize_rate(args.tick_rate, 4.0);
    let yes = args.yes;
    match resolve_lazyxrp_command(&args)? {
        None => {
            let url = app::resolve_flare_rpc_url(&config.flare);
            let evm_key_set = secrets.flare_evm_key.is_some();
            check_flare_endpoint(
                &url,
                args.allow_insecure_rpc,
                credential.is_some() || evm_key_set,
            )?;
            let mut app = app::App::new(
                tick_rate,
                app::Endpoints {
                    network,
                    rpc_url,
                    ws_url,
                },
                args.account.clone().or(watch_address),
                config,
                secrets,
                yes,
            )?;
            app.run().await?;
        }
        Some(
            cmd @ (Cmd::Fxrp { .. }
            | Cmd::FxrpExecute { .. }
            | Cmd::FxrpRedeem { .. }
            | Cmd::FxrpTagReserve
            | Cmd::FxrpTagSet { .. }
            | Cmd::FxrpTagTransfer { .. }
            | Cmd::SaVault { .. }
            | Cmd::SaMemo { .. }
            | Cmd::SaCall { .. }
            | Cmd::SaStatus { .. }),
        ) => {
            let evm_key = secrets.flare_evm_key.as_ref();
            run_flare_command(cmd, &config, &args, &rpc_url, &network, credential, evm_key).await?
        }
        Some(cmd) => {
            let wait = !args.no_wait;
            xrpl::execute_cli_command(cmd, &rpc_url, &network, credential, yes, wait).await?;
        }
    }
    Ok(())
}

fn check_xrpl_tx_hash(h: &str) -> color_eyre::Result<()> {
    let h = h.trim().trim_start_matches("0x");
    if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        color_eyre::eyre::bail!("tx_hash must be 64 hex characters (the XRPL transaction hash)");
    }
    Ok(())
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

fn say(message: &str) {
    eprintln!("{message}");
}

/// Flare subcommands (`-x fxrp*`, `-x sa-*`): handled before the XRPL client because they
/// need the Flare RPC / EVM key. EVM writes need `[flare.fassets] execute = true`, the Flare EVM key,
/// an https RPC and `--yes` on Flare mainnet; every EVM write estimates gas (= simulates) first.
async fn run_flare_command(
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
    let key: &str = if matches!(
        cmd,
        Cmd::Fxrp { .. }
            | Cmd::SaVault { .. }
            | Cmd::SaMemo { .. }
            | Cmd::SaCall { .. }
            | Cmd::SaStatus { .. }
    ) {
        ""
    } else {
        flare::ensure_fassets_execute_enabled(config.flare.fassets.execute)?;
        evm_key
            .ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "env {} was not set at startup (Flare EVM key)",
                    config.flare.fassets.evm_key_env
                )
            })?
            .expose_secret()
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
            let used =
                flare::smart_account_tx_used(&url, flare_cmd::parse_tx_id(&tx_hash)?).await?;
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
            let hash =
                flare_cmd::redeem_fxrp(&url, key, gate, u128::from(drops), &to, tag, say).await?;
            println!("{hash}");
        }
        Cmd::FxrpTagReserve => {
            let (hash, tag) = flare_cmd::reserve_tag(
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
            let hash = flare_cmd::transfer_tag(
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
        .map(|d| hex::decode(d.trim().trim_start_matches("0x")).map(alloy::primitives::Bytes::from))
        .transpose()
        .map_err(|e| color_eyre::eyre::eyre!("--data must be hex: {e}"))?;
    let cfg = fdc::fdc_config(config.flare.network, |v| env::var(v).ok())?;
    say(&format!(
        "FDC verifier {} · DA layer {} (attestation fee + gas are paid in FLR)",
        cfg.verifier_base, cfg.da_base
    ));
    let proof = fdc::prove_xrp_payment(url, key, gate, &cfg, &tx_hash, round, say).await?;
    say("proof ready; submitting executeDirectMinting…");
    let (hash, outcome) =
        flare::execute_direct_minting_with(url, key, gate, &proof, data, say).await?;
    if let flare::DirectMintOutcome::PaymentTooSmall { .. } = outcome {
        color_eyre::eyre::bail!("{hash} · {outcome}");
    }
    println!("{hash} · {outcome}");
    Ok(())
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
    let hashes = flare_cmd::set_tag(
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
    let kind = u8::from(matches!(protocol, cli::VaultProtocol::Upshift)) + 1;
    flare_cmd::ensure_vault_registered(url, vault_id, kind).await?;
    let (operator, fee_drops) = flare_cmd::instruction_route(url, id).await?;
    let reference = signing::encode_vault_instruction(id, 0, value, vault_id)?;
    say(&format!(
        "instruction 0x{id:02x} · vault {vault_id} · value {value} · memo {} · fee {} XRP → operator {operator}",
        signing::smart_account_memo_data(&reference),
        flare::uba_to_xrp_display(u128::from(fee_drops)),
    ));
    let params = xrpl::SmartAccountInstructionParams {
        redeem: false,
        value,
        recipient: String::new(),
        operator_xrpl: operator,
        fee_drops,
        vault: Some(xrpl::SmartAccountVaultOp {
            instruction_id: id,
            vault_id,
        }),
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
    println!("{hash}");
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
    let target_id = target.as_deref().map(flare_cmd::parse_tx_id).transpose()?;
    let state = flare::read_memo_state(url, &me, target_id).await?;
    flare_cmd::check_target_state(op, state.target_used)?;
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
    let memo = flare_cmd::recovery_memo(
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
        flare_cmd::await_public_executor(url, &hash, !args.no_wait, say).await;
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
    let state = flare::read_memo_state(url, &me, None).await?;
    if state.executor != alloy::primitives::Address::ZERO {
        say(&format!(
            "executor pinned to {:#x}: only it can finalize this payment",
            state.executor
        ));
    }
    let (user_op, memo) =
        flare_cmd::build_user_operation(state.personal, state.nonce, &calls, fee)?;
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
    println!("{hash}");
    Ok(hash)
}

/// Resolve the signing credential and optional `--watch` display address, dropping every secret
/// in watch mode. When `skip_watch_key_decode` is true (`--account` or a `-x` subcommand), watch
/// mode clears secrets immediately without decoding credentials.
fn resolve_credentials(
    secrets: &mut Secrets,
    watch: bool,
    skip_watch_key_decode: bool,
) -> color_eyre::Result<(Option<signing::SigningCredential>, Option<String>)> {
    if watch {
        if skip_watch_key_decode {
            *secrets = Secrets::default();
            return Ok((None, None));
        }
        let credential = secrets.credential()?;
        let address = enter_watch_mode(secrets, credential.as_ref())?;
        return Ok((None, address));
    }
    Ok((secrets.credential()?, None))
}

/// `--watch`: keep the signing key's address for display, drop every key.
fn enter_watch_mode(
    secrets: &mut Secrets,
    credential: Option<&signing::SigningCredential>,
) -> color_eyre::Result<Option<String>> {
    let address = credential.map(|c| c.address()).transpose()?;
    *secrets = Secrets::default();
    Ok(address)
}

/// `None` = launch the TUI; `Some` = script subcommand (requires `-x`).
fn resolve_lazyxrp_command(args: &Cli) -> color_eyre::Result<Option<Cmd>> {
    if args.command.is_some() && args.account.is_some() {
        color_eyre::eyre::bail!(
            "`--account` only applies to the TUI; use the script subcommand's address argument"
        );
    }
    match (args.command.clone(), args.exec) {
        (None, true) => color_eyre::eyre::bail!(
            "`-x` requires a script subcommand (e.g. `lazyxrp -x info`); omit `-x` to launch the TUI"
        ),
        (None, false) => Ok(None),
        (Some(cmd), false) => {
            let name = cmd.subcommand_name();
            color_eyre::eyre::bail!(
                "bare `{name}` subcommand was removed; use `lazyxrp -x {name}` (alias: rc='lazyxrp -x')"
            )
        }
        (Some(cmd), true) if args.watch && cmd.signs() => color_eyre::eyre::bail!(
            "`{}` signs a transaction; `--watch` is read-only",
            cmd.subcommand_name()
        ),
        (Some(cmd), true) => Ok(Some(cmd)),
    }
}

#[cfg(test)]
mod network_resolve_tests {
    use clap::Parser;

    use super::*;
    use crate::config::Config;
    use crate::test_support::{TestEnvGuard, env_lock};

    /// TC-043: URL precedence cli > env > config file > network default, for HTTP and WS.
    #[test]
    fn resolve_urls_precedence_cli_env_config_default() {
        let _env_lock = env_lock();
        let _env = TestEnvGuard::new(&[config::XRPL_RPC_SERVER_ENV, config::XRPL_WS_SERVER_ENV]);
        _env.remove(config::XRPL_RPC_SERVER_ENV);
        _env.remove(config::XRPL_WS_SERVER_ENV);
        let cli = |extra: &[&str]| {
            Cli::try_parse_from(
                ["lazyxrp"]
                    .into_iter()
                    .chain(extra.iter().copied())
                    .chain(["info"]),
            )
            .unwrap()
        };
        let mut config = Config::default();
        let net = Network::Testnet;

        // Default rung: the selected network's endpoints (not mainnet's).
        assert_eq!(resolve_rpc_url(None, &config, &net), net.rpc_url());
        assert_eq!(resolve_ws_url(&cli(&[]), &config, &net), net.ws_url());
        assert_ne!(net.rpc_url(), Network::Mainnet.rpc_url());

        config.xrpl.rpc_server = Some("https://cfg".into());
        config.xrpl.ws_server = Some("wss://cfg".into());
        assert_eq!(resolve_rpc_url(None, &config, &net), "https://cfg");
        assert_eq!(resolve_ws_url(&cli(&[]), &config, &net), "wss://cfg");

        _env.set(config::XRPL_RPC_SERVER_ENV, "https://env");
        _env.set(config::XRPL_WS_SERVER_ENV, "wss://env");
        assert_eq!(resolve_rpc_url(None, &config, &net), "https://env");
        assert_eq!(resolve_ws_url(&cli(&[]), &config, &net), "wss://env");

        assert_eq!(
            resolve_rpc_url(Some("https://cli".into()), &config, &net),
            "https://cli"
        );
        assert_eq!(
            resolve_ws_url(&cli(&["--ws-server", "wss://cli"]), &config, &net),
            "wss://cli"
        );
    }
}

#[cfg(test)]
mod endpoint_security_tests {
    use super::*;

    /// Plain http/ws endpoints need the opt-in flag, and signing is refused over them (XRPL and
    /// Flare).
    ///
    /// Insecure endpoint schemes are rejected unless `--allow-insecure-rpc` is set.
    ///
    /// TC-101: signing seed refuses plaintext RPC or WebSocket endpoints
    ///
    /// TC-175: Flare `http://` RPC rejected without flag, refused for signing
    /// Flare RPC follows the XRPL endpoint rules: https only, and no signing over http.
    #[test]
    fn endpoint_security_policy() {
        // insecure endpoint schemes rejected without flag
        let cases = [
            (
                "http://example.com",
                EndpointKind::Http,
                "https://example.com",
            ),
            ("ws://example.com", EndpointKind::Ws, "wss://example.com"),
        ];
        for (insecure_url, kind, secure_url) in cases {
            let err = ensure_secure_endpoint(insecure_url, kind, false).unwrap_err();
            assert!(err.to_string().contains("refusing insecure"));
            assert!(ensure_secure_endpoint(secure_url, kind, false).is_ok());
            assert!(ensure_secure_endpoint(insecure_url, kind, true).is_ok());
        }

        // insecure signing requires secure rpc and ws
        assert!(refuses_insecure_signing("http://rpc", "wss://ws", true));
        assert!(refuses_insecure_signing("https://rpc", "ws://ws", true));
        assert!(!refuses_insecure_signing("http://rpc", "ws://ws", false));
        assert!(!refuses_insecure_signing("https://rpc", "wss://ws", true));

        // flare endpoint requires https and refuses insecure signing
        assert!(check_flare_endpoint("http://flare.example", false, false).is_err());
        assert!(check_flare_endpoint("https://flare.example", false, true).is_ok());
        assert!(check_flare_endpoint("http://flare.example", true, false).is_ok());
        assert!(check_flare_endpoint("http://flare.example", true, true).is_err());
    }
}

#[cfg(test)]
mod command_resolve_tests {
    use clap::Parser;

    use super::*;

    /// TC-189: bare `lazyxrp` → TUI (None) keeping `--account`; bare subcommand → error
    /// pointing at `-x`; `-x` alone → error; `-x info` → Some(Info).
    #[test]
    fn command_resolution() {
        let args =
            Cli::try_parse_from(["lazyxrp", "--account", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh"])
                .unwrap();
        assert!(resolve_lazyxrp_command(&args).unwrap().is_none());

        let args = Cli::try_parse_from(["lazyxrp", "info"]).unwrap();
        let err = resolve_lazyxrp_command(&args).expect_err("bare subcommand");
        assert!(err.to_string().contains("lazyxrp -x info"), "{err}");

        let args = Cli::try_parse_from(["lazyxrp", "-x"]).unwrap();
        assert!(resolve_lazyxrp_command(&args).is_err());

        let args = Cli::try_parse_from(["lazyxrp", "-x", "info"]).unwrap();
        assert!(matches!(
            resolve_lazyxrp_command(&args).unwrap(),
            Some(Cmd::Info)
        ));

        let args = Cli::try_parse_from(["lazyxrp", "--account", "rTest", "-x", "info"]).unwrap();
        assert!(resolve_lazyxrp_command(&args).is_err());
        assert!(Cli::try_parse_from(["lazyxrp", "-x", "info", "--account", "rTest"]).is_err());
    }

    /// TC-076: `--self-uninstall` combined with a subcommand is refused before any side effect.
    #[test]
    fn self_uninstall_with_subcommand_is_refused() {
        let args = Cli::try_parse_from(["lazyxrp", "--self-uninstall", "info"]).unwrap();
        let err = ensure_uninstall_standalone(&args).expect_err("must refuse");
        assert!(err.to_string().contains("--self-uninstall"), "{err}");
        let args = Cli::try_parse_from(["lazyxrp", "--self-uninstall", "--yes"]).unwrap();
        assert!(ensure_uninstall_standalone(&args).is_ok());
    }

    /// `--watch` refuses write subcommands before any RPC and drops every key from the config while
    /// keeping the address.
    ///
    /// TC-234: `--watch` refuses every signing `-x` subcommand before any RPC; reads and the
    /// (non-signing) faucet still run; the TUI path is unaffected.
    ///
    /// TC-235: watch mode keeps only the address: every key (seed, mnemonic, Flare EVM key) is
    /// dropped from the secrets the TUI / CLI receive.
    #[test]
    fn watch_mode_contract() {
        // refuses write subcommands
        const DEST: &str = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";
        for argv in [
            vec!["send", DEST],
            vec!["offer-cancel", "5"],
            vec!["offer-create", "XRP:1", "XRP:2"],
            vec!["amm-deposit", "XRP:1", "XRP:2"],
            vec!["amm-withdraw", "XRP", "XRP"],
            vec!["account-delete", DEST],
            vec!["tx", "NFTokenBurn", "NFTokenID=00"],
            vec!["nft-mint", "--taxon", "1"],
            vec!["nft-burn", "00"],
        ] {
            let args =
                Cli::try_parse_from(["lazyxrp", "--watch", "-x"].into_iter().chain(argv.clone()))
                    .unwrap();
            let err = resolve_lazyxrp_command(&args).expect_err("write under --watch");
            assert!(err.to_string().contains("--watch"), "{argv:?}: {err}");
        }
        for argv in [
            vec!["info"],
            vec!["offers", DEST],
            vec!["faucet"],
            vec!["coverage"],
        ] {
            let args =
                Cli::try_parse_from(["lazyxrp", "--watch", "-x"].into_iter().chain(argv.clone()))
                    .unwrap();
            assert!(
                resolve_lazyxrp_command(&args).unwrap().is_some(),
                "{argv:?}"
            );
        }
        let args = Cli::try_parse_from(["lazyxrp", "--watch"]).unwrap();
        assert!(resolve_lazyxrp_command(&args).unwrap().is_none());

        // mode drops all keys and keeps address
        use secrecy::SecretString;
        let mut secrets = Secrets {
            seed: Some(SecretString::from(crate::test_support::TEST_SEED)),
            mnemonic: Some(SecretString::from("abandon about")),
            flare_evm_key: Some(SecretString::from("0x01")),
        };
        let credential = signing::credential_from_secrets(secrets.seed.as_ref(), None).unwrap();
        let expected = credential.as_ref().unwrap().address().unwrap();

        let address = enter_watch_mode(&mut secrets, credential.as_ref()).unwrap();
        assert_eq!(address, Some(expected));
        assert!(secrets.seed.is_none());
        assert!(secrets.mnemonic.is_none());
        assert!(secrets.flare_evm_key.is_none());

        let mut empty = Secrets::default();
        assert_eq!(enter_watch_mode(&mut empty, None).unwrap(), None);
    }

    #[test]
    fn watch_mode_with_explicit_account_skips_credential_decode() {
        use secrecy::SecretString;
        // Invalid and conflicting seed + mnemonic would fail `secrets.credential()`.
        let mut secrets = Secrets {
            seed: Some(SecretString::from("not-a-valid-seed")),
            mnemonic: Some(SecretString::from("invalid mnemonic words")),
            flare_evm_key: Some(SecretString::from("0x01")),
        };
        let (credential, watch_address) = resolve_credentials(&mut secrets, true, true).unwrap();
        assert!(credential.is_none());
        assert!(watch_address.is_none());
        assert!(secrets.seed.is_none());
        assert!(secrets.mnemonic.is_none());
        assert!(secrets.flare_evm_key.is_none());

        // Without an explicit account, watch mode still derives the address and drops secrets.
        let mut valid = Secrets {
            seed: Some(SecretString::from(crate::test_support::TEST_SEED)),
            mnemonic: None,
            flare_evm_key: Some(SecretString::from("0x01")),
        };
        let expected = valid.credential().unwrap().unwrap().address().unwrap();
        let (credential, watch_address) = resolve_credentials(&mut valid, true, false).unwrap();
        assert!(credential.is_none());
        assert_eq!(watch_address, Some(expected));
        assert!(valid.seed.is_none());
        assert!(valid.mnemonic.is_none());
        assert!(valid.flare_evm_key.is_none());
    }

    /// TC-343: XRPL ↔ Flare network pairing and tx-hash shape.
    #[test]
    fn flare_network_pair_and_tx_hash_checks() {
        use config::FlareNetwork::{Coston2, Flare, Songbird};
        assert!(flare::check_network_pair(&Network::Mainnet, Flare).is_ok());
        assert!(flare::check_network_pair(&Network::Testnet, Coston2).is_ok());
        for (x, f) in [
            (Network::Mainnet, Coston2),
            (Network::Testnet, Flare),
            (Network::Mainnet, Songbird),
            (Network::Devnet, Flare),
            (Network::Xahau, Flare),
        ] {
            assert!(flare::check_network_pair(&x, f).is_err(), "{x:?}/{f:?}");
        }
        let h = "8B1625C463F2D71EA21806EB7B6C5D56642915EC8EDC0473A9F70CF9F92252E9";
        assert!(check_xrpl_tx_hash(h).is_ok());
        assert!(check_xrpl_tx_hash(&format!("0x{h}")).is_ok());
        for bad in ["zz", &h[1..], &format!("{h}0"), &h.replace('8', "g")] {
            assert!(check_xrpl_tx_hash(bad).is_err(), "{bad}");
        }
    }

    /// TC-349: C2 Payment refused when paused or over cap; `sa-memo` / `sa-call` refuse a
    /// paused mint and an amount over the minting cap, like the TUI composer does.
    #[test]
    fn direct_mint_payment_refused_when_paused_or_over_cap() {
        let mut info = xrpl::FxrpDirectMintInfo {
            core_vault_xrpl: "rVault".into(),
            asset_manager: String::new(),
            min_fee_uba: 0,
            fee_bips: 0,
            executor_fee_uba: 0,
            minting_paused: Some(false),
            emergency_pause_level: Some(0),
            limits: Some(xrpl::MintLimits {
                cap_uba: 1_000_000_000,
                supply_uba: 950_000_000,
                cap_headroom_uba: Some(50_000_000),
                window_max_now_uba: 1_000_000_000,
                large_threshold_uba: 4_000_000_000,
                large_delay_secs: 7200,
                granularity_uba: 1,
            }),
        };
        assert!(flare::check_direct_mint_open(&info, "50").is_ok());
        let err = flare::check_direct_mint_open(&info, "51").unwrap_err();
        assert!(err.contains("cap"), "{err}");
        assert!(flare::check_direct_mint_open(&info, "nope").is_err());
        info.minting_paused = Some(true);
        assert!(
            flare::check_direct_mint_open(&info, "1")
                .unwrap_err()
                .contains("paused")
        );
    }

    #[test]
    fn sanitize_rate_rejects_non_finite_and_clamps() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            assert_eq!(sanitize_rate(bad, 4.0), 4.0, "{bad}");
        }
        assert_eq!(sanitize_rate(1e9, 4.0), 120.0);
        assert_eq!(sanitize_rate(0.001, 4.0), 0.1);
        assert_eq!(sanitize_rate(10.0, 4.0), 10.0);
    }

    #[test]
    fn rp_alias_matches_only_rp_binary() {
        for yes in ["rp", "RP", "rp.exe", "RP.exe"] {
            assert!(is_rp_alias_bin(yes), "{yes}");
        }
        for no in ["lazyxrp", "rpc", "", "xrp"] {
            assert!(!is_rp_alias_bin(no), "{no}");
        }
    }
}

#[cfg(test)]
mod flare_command_tests {
    use clap::Parser;

    use super::*;
    use crate::test_support::{TestEnvGuard, env_lock_async};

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
}
