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
pub(crate) fn check_flare_endpoint(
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
        .or_else(|| config.xrpl.ws_server.clone())
        .unwrap_or_else(|| network.ws_url().to_string())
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
        Some(cmd) if cmd.is_flare() => {
            let evm_key = secrets.flare_evm_key.as_ref();
            flare_cmd::run_flare_command(
                cmd, &config, &args, &rpc_url, &network, credential, evm_key,
            )
            .await?
        }
        Some(cmd) => {
            let wait = !args.no_wait;
            xrpl::execute_cli_command(cmd, &rpc_url, &network, credential, yes, wait).await?;
        }
    }
    Ok(())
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

    /// TC-043/TC-044: URL precedence cli > merged config (env already layered over the file by
    /// `Config::new`, see `xrpl_env_and_file_merge`) > network default, for HTTP and WS.
    #[test]
    fn resolve_urls_precedence_cli_config_default() {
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
            vec!["fxrp-execute", "00"],
            vec!["fxrp-redeem", "1", DEST],
            vec!["fxrp-tag-reserve"],
            vec!["fxrp-tag-set", "1"],
            vec!["fxrp-tag-transfer", "1", "0x00"],
            vec!["sa-vault", "upshift", "deposit", "1", "1"],
            vec!["sa-memo", "remove-executor", "1"],
            vec!["sa-call", "1", "--call", "0xab:0x"],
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
            vec!["fxrp"],
            vec!["sa-status", "00"],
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

        // An explicit --account skips the credential decode: invalid and conflicting seed +
        // mnemonic would fail `secrets.credential()`, yet every secret is still dropped.
        let mut invalid = Secrets {
            seed: Some(SecretString::from("not-a-valid-seed")),
            mnemonic: Some(SecretString::from("invalid mnemonic words")),
            flare_evm_key: Some(SecretString::from("0x01")),
        };
        let (credential, watch_address) = resolve_credentials(&mut invalid, true, true).unwrap();
        assert!(credential.is_none());
        assert!(watch_address.is_none());
        assert!(invalid.seed.is_none());
        assert!(invalid.mnemonic.is_none());
        assert!(invalid.flare_evm_key.is_none());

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
        assert!(flare_cmd::check_xrpl_tx_hash(h).is_ok());
        assert!(flare_cmd::check_xrpl_tx_hash(&format!("0x{h}")).is_ok());
        for bad in ["zz", &h[1..], &format!("{h}0"), &h.replace('8', "g")] {
            assert!(flare_cmd::check_xrpl_tx_hash(bad).is_err(), "{bad}");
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
                cap: Some(xrpl::MintCap {
                    cap_uba: 1_000_000_000,
                    headroom_uba: 50_000_000,
                }),
                supply_uba: 950_000_000,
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
