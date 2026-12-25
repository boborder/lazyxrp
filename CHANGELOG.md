# Changelog

All notable changes to this project are documented here. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [SemVer](https://semver.org/) (pre-1.0: a minor bump may break the CLI).

## [Unreleased]

### Changed

- Internal (no behavior change): the list of writes refused after a network switch and the list of signing `-x` subcommands are exhaustive matches, so a new command cannot skip those refusals silently; TC-350 and TC-234 cover every entry.

### Fixed

- A Flare write (`fxrp-execute` with its attestation fee, `fxrp-redeem`, `fxrp-tag-*`, composer `7`) prints its transaction hash before sending. When the node's answer is lost or does not settle the outcome, the error names the hash to check before resending instead of showing only a connection error, `fxrp-execute` no longer suggests a plain retry, and the TUI opens the same notice as for an XRPL submit.
- A CLI write whose wait for validation ends on a failed `server_info` says that the outcome is unknown and names the transaction hash to check before resending, instead of showing only the node error.
- TX detail: a partial payment (`tfPartialPayment`) shows `Delivered (partial payment)` right below `Amount`. Before, only the requested amount was in view and the received one was at the end of the metadata block (TC-386).
- A `submit` answered with an engine failure the node still keeps (`accepted: true`, e.g. most `tec` / `ter` codes) is reported as not settled and names the transaction hash to check before resending; it can still be applied.
- A `submit` answered with a Clio forwarding error (`timeout`, `connectionError`, …), a node overload / out-of-sync error (`tooBusy`, `notSynced`, …) or a rippled internal error is resolved through a `tx` lookup of the hash, like a lost reply, instead of being reported as a failure.
- In the TUI a submit whose outcome is not settled opens a notice with the full hash; it takes all input until Esc, so the next write cannot be sent before the hash was shown. The next send of that form then needs a `y` confirmation that repeats the hash, until one succeeds.
- `install.sh`: a prebuilt binary that cannot start (for example, the system's glibc is older than the release build's) stops the install with the loader's error and leaves the installed binary in place, instead of replacing it and reporting success (TC-387).
- `install.sh`: the "How do you want to install?" menu is shown, and choosing the prebuilt binary is honoured (TC-385).

## [0.13.1] - 2026-12-21

### Changed

- Internal cleanup (no CLI/TUI behavior change except the status bar ages below): duplicated signing builders, the tx detail parsers, the Payment submit paths and the per-transaction submit error actions are consolidated; single-caller wrappers, unused fields and test-only state are removed.
- The status bar's freshness ages (`srv:` / `acc:` …) are computed when the bar is drawn instead of being cached once per tick, so they can read up to one tick newer.
- CI drops `cargo-audit`: `cargo deny check` already reads the same RustSec database, and `mise run audit` now runs it. `.cargo/audit.toml` is gone.
- Dependencies: `alloy` 2.8 → 2.9, `tokio` 1.54.1 → 1.54.2, `tracing` 0.1.44 → 0.1.45, `tracing-subscriber` 0.3.23 → 0.3.24; GitHub Actions group bump (`jdx/mise-action` v5.6.2, `taiki-e/install-action`, `softprops/action-gh-release`).

## [0.13.0] - 2026-12-20

### Added

- Mouse support in the TUI, opt-in with root `mouse = true` in `config.toml`: click a tab to switch, click a panel to focus it and select the row under the pointer, scroll the wheel to move the selection in the panel under the pointer. Off by default because capture disables the terminal's own text selection (Shift / Option still selects). Inside an open composer a click focuses the form row or selects the picker / list entry under the pointer; it never edits, opens, submits or confirms, and a type-to-confirm prompt ignores clicks. The help overlay ignores the mouse.

## [0.12.1] - 2026-12-15

### Fixed

- CD: a `workflow_dispatch` from a branch no longer publishes to crates.io; release jobs run only for `v*` tag refs (the push trigger matches `v<x.y.z>`), and the crates.io publish runs after the GitHub Release.
- CI auto-tag tags only when the `Cargo.toml` version is newer than the latest tag.
- `install.sh`: Ctrl-C / TERM at a prompt aborts (exit 130; TERM exits 143) instead of continuing with the default answer.
- `install.sh`: `~` in an interactively typed install path is expanded like `--dir` / `INSTALL_DIR`.
- `install.sh`: an existing non-lazyxrp `rp` in the install dir is kept with a warning instead of being overwritten; the check no longer waits on stdin.
- `install.sh`: the post-install hint is `lazyxrp --watch --account <r-address>`.
- A `config.toml` parse error shows line/column and the message only; it no longer echoes the offending line, which could hold a seed or mnemonic. Values in address fields, enum fields and escaped-quote strings are not echoed either; toml syntax tokens such as `=` stay readable.
- `--self-uninstall` removes a symlinked config/data dir's (guarded) target and the link, and the directory `config.toml` was read from even when `paths.config_dir` points elsewhere.
- Keybindings: `<Q>` (uppercase, no other modifier) means Shift+q and no longer overrides `<q>`; `<Ctrl-A>` still means Ctrl+a.
- Tx History: a scheduled refresh no longer drops older pages loaded with `m` (new txs are prepended), and a failed `m` load no longer leaves "loading more" stuck.
- Account panel: an unfunded account shows "account not activated" (only for `actNotFound`) instead of loading forever, and a network switch clears the old account and balance.
- Account panel Mid Price (was "Top Price") / Est. Value use the polled book mid price, so they work on every tab.
- Status bar: a network switch resets price, freshness, error and OFFLINE state; the account refresh indicator clears on an `account_info` error.
- Server panel: a network switch updates the URL (preset endpoints) and clears server info / fee history; dUNL is labelled "mainnet dUNL" and the "matches dUNL" check is hidden off mainnet.
- Book panel: the chart shows price relative to the best offer (was all zeros for XRP books), XRP amounts show " XRP", and 40-hex currency codes are decoded (also in Trust Lines and AMM).
- Tx History: pressing `m` again while a load is pending can no longer append the same older page twice.
- AMM, Book, Path Find, Trust Lines, Ledger Objects and Tx History clear their data and show loading after a network switch.
- Server panel compares dUNL against the actual network, also with a custom RPC URL.
- AMM LP token and OfferCancel amounts use the same amount formatting as the pool rows.
- Book, Trust Lines, the ledger-object panels and the NFT tab show a failed read's error instead of loading forever (an open tx detail closes); the NFT tab also clears on a network switch, and with a custom RPC URL a switch reloads the panels.
- Wallet overview reports not-found errors other than `actNotFound` (e.g. `lgrNotFound`) as errors instead of an unactivated account.
- Tx tables: the Ledger column is 13 wide so 9-digit grouped ledger indexes fit.
- Assets Objects panel shows every type except PayChannel / Escrow / RippleState / Offer / NFTokenPage (Credential, Oracle and others are now visible).
- Oracle panel shows the last error when every pair fetch fails; it clears on a network switch.
- Splash shows the resolved RPC endpoint instead of xrplcluster.com.
- The TUI polls only the first page of trust lines / NFTs again, so large accounts no longer time out and lose all rows (the CLI still pages fully).
- The Trust Lines panel on the Market tab refreshes; it was only polled on the Assets tab.
- Network switch: a failed reconnect is shown in the status bar, queued writes are checked against the network the client is actually bound to, poll results from the old network are discarded, and the status-bar price refreshes immediately.
- Poll groups (XRPL, oracle, Flare) run concurrently and each result is shown as soon as it arrives (a slow Flare RPC no longer delays XRPL panels or the splash); panel reads and the price from the old network are dropped after a switch; a WebSocket subscribe error ends the session, and a session counts as stable only after the first ledger close.
- Quitting waits up to 3 s for an in-flight command to finish; a running background poll is cancelled and queued commands are not started.
- AccountSet TickSize / TransferRate: a paste such as `1e5` is refused whole ("paste rejected") instead of being stored as `15`.
- Payment composer: `p` is refused while a quote is still pending, so a late quote reply can no longer overwrite Send max for a newer request.
- XChain bridge specs accept `xrp` case-insensitively and normalise issue currencies like Amount (`usd` == `USD`); `book_offers` currency input also uppercases 3-letter codes.
- `fxrp-execute` failure hint repeats `--network` / `--allow-insecure-rpc` / `--yes` as given (RPC URLs, which may carry API keys, are not echoed; the hint says to add your `--server` / `--ws-server`), and when the executeDirectMinting tx was already sent (receipt timeout / revert) it says to rerun only if the mint did not happen.
- Benchmark workflow installs `rust` for `cargo:cargo-bloat`, always uploads artifacts, and renders the summary only when it exists; `benchmark.sh --ci` treats a missing hyperfine / cargo-bloat as `FAIL`, and the JSON cache percentage keeps 3 decimals and leading zeros.

### Changed

- `install.sh` downloads with wget use `--https-only --tries=3 --timeout=15`.
- `mise run tag-push` requires main and a clean worktree like `mise run release`, plus HEAD = origin/main, and refuses a tag that already exists on origin (an `ls-remote` failure aborts). CI auto-tag skips a `Cargo.toml` version it cannot parse.

## [0.12.0] - 2026-12-15

### Fixed

- The status-bar price label shows the ticker (`XRP/RLUSD`) again; 0.11.0 showed the 40-char hex currency code for currencies longer than 3 characters.
- The price poll now respects the RPC backoff like the other polls.
- In a type-to-confirm prompt, one `Esc` returns to the form (it took two).
- A Payment quote that arrives after the destination, amount or IOU changed is ignored instead of filling the stale form.
- Clearing DisableMaster no longer asks to type `DISABLE` (setting it still does); an unedited prefilled AccountSet Domain is not re-sent.
- Wallet flash messages are also shown while the account is loading or unfunded.
- `-x sa-vault` / `sa-memo` / `sa-call` print the XRPL hash and wait for validation (unless `--no-wait`), as documented.
- Each Flare JSON-RPC call now times out after 30 s instead of hanging.
- The status bar's bid and ask were swapped; offers selling XRP are now the ask and offers buying XRP the bid (bid ≤ ask).
- The order-book Price column is quote currency per XRP on both sides (it flipped unit by side).
- TX detail shows known fields a typed section skipped (Payment Flags / SendMax / DeliverMin / Memos / SourceTag / InvoiceID / LastLedgerSequence, NFT offer Flags…) without showing any field twice; MPT amounts are no longer shown as XRP, AccountSet Domain and hex text fields are decoded, CredentialCreate Expiration is a date.
- MPToken / MPTokenIssuance object rows show their amounts and issuance ID.
- NFT, trust line, account object and offer lists fetch every page (`marker`, up to the page cap) instead of only the first.
- XChain bridge issues written as a ticker (`RLUSD:…`) and as the 40-hex code are treated as the same currency.
- `--wait`: a `tx` lookup failure other than `txnNotFound` past LastLedgerSequence is reported as "outcome unknown … check hash" instead of "expired"; the wait limit is 500 s (was 300 s).
- `-x send` to the signing account itself is refused ("destination matches source account"), as in the TUI.
- Offer / AMM amount specs accept lowercase currency codes (`usd` → `USD`, `xrp` = XRP); a token amount with a huge whole part fails with "amount overflow".

### Changed

- `[flare.fassets] expected_core_vault`, `[flare.smart_accounts] expected_operator` and `[flare.fassets] expected_tag_manager` are validated when the config is loaded (classic address / EVM address); a typo now fails at startup instead of at signing.
- A malformed family seed is rejected when the signing credential is built (startup) instead of at signing time.
- `-x book` rejects an IOU/IOU pair explicitly (one side must be XRP); before, one issuer was silently used for both sides.
- The Oracle panel shows the price time as local date-time instead of raw unix seconds.
- Dependencies: `serde` 1.0.229 → 1.0.230 (1.0.229 was yanked), `alloy` 2.7 → 2.8, GitHub Actions group bump; mise tools `rust` 1.100.1, `cargo-deny` 0.22.3, `vhs` 2.0.0, and `mise.lock` now also locks `hyperfine` / `vhs` for linux-x64.
- `package.homepage` is removed from `Cargo.toml` (it duplicated `repository`).
- Payment quote and submit share one IOU spec, so a half-set currency/issuer can no longer be quoted as XRP.
- While a TUI write awaits its result, every new write is refused ("already submitted · waiting for its result"), not only an identical one.
- Declining the mainnet `[y/N]` prompt (or stdin EOF) now exits non-zero with "cancelled: transaction not signed" (was exit 0).
- `sa-vault` / `sa-memo` / `sa-call` print the bare transaction hash (no `· fee N drops`).
- The missing-credential error now names `XRPL_SEED`, `XRPL_MNEMONIC` or config `[xrpl.signing]` only.
- `-x fxrp-execute` prints a runnable `lazyxrp -x fxrp-execute <tx> --round <N> [--data 0x…]` when the mint is delayed or the send fails.
- Pasting into a Payment / AccountSet row drops whitespace and refuses the whole paste if any other character is invalid for the field ("paste rejected"); before, invalid characters were silently dropped (`1e5` became `15`).

## [0.11.0] - 2026-12-08

### Fixed

- **Flare & signing**: enforce `[flare.fassets] expected_tag_manager` on `fxrp-tag-set` and `fxrp-tag-transfer` in addition to reservations (closing the `IMintingTagManager::transfer` / ERC-20 `transfer` selector `0xa9059cbb` collision); decouple `MAX_TAG_RESERVATION_FEE_WEI` (500 FLR) from the 10 FLR gas cap and add 20% gas headroom before `check_tx_fee`; harden FDC/EVM validation, secret zeroization, and tx invariant checks.
- **Core & config**: fail closed on invalid non-empty `XRPL_NETWORK` values instead of falling back to mainnet; skip credential decoding for `--watch` with explicit `--account` or `-x` and drop secrets immediately after deriving the watch address; select on both TUI events and `action_rx` in `App::run`; tighten TUI teardown and config error handling.
- **XRPL & TxSpec**: escalate WebSocket reconnect backoff when sessions flap under 30 s; enforce case-sensitive base58 matching in `parse_xrpl_toml` while keeping case-insensitive hex; group `path_find_rows_from` by currency before numeric sorting; return an error when both `book_mid_price` RPCs fail; reject self-`DepositPreauth`, sender-in-`SignerListSet`, and leading-zero MPT `MaximumAmount`.
- **TUI**: clear plaintext keygen popup on tab switch; close active wallet composers and detail overlays on `NetworkChange`; allow background data updates while detail overlays are open; replace the two-series order-book chart with a single clamped `Quality×1k` series; widen `HelpOverlay` and split long wallet binding lines.
- **Review fixes**: the status-bar price label follows the configured book pair instead of a hard-coded `XRP/RLUSD`; the Server panel keeps the `ledgerClosed` reference fee out of the open-ledger fee history and shows both (`Fee: N drops (open) · M ref`); an amount object without `value` renders as `-` instead of a false `0`; spendable balance is computed in integer drops; the config file text and its parsed TOML are zeroized after reading.
- **Input rules**: XRP amounts use the same grammar as token amounts (`"1."` is rejected, values above the 100 billion XRP supply are refused); `[flare.wallet] address` with mixed case must be valid EIP-55, like every other EVM address input.

### Changed

- `RUSTSEC-2026-0620` (`curve25519-dalek` 4.1.3, AVX-512 scalar multiplication bug) is ignored in `deny.toml` and `.cargo/audit.toml`: it is pinned by `ed25519-dalek` 2.2 (xrpl-rust 1.3.0) and the fixed 5.1.0 is semver-incompatible. Remove both entries once upstream moves to `curve25519-dalek` 5.x (security.md).
- Extracted shared SSRF-guarded HTTP fetch helpers (`fetch_via`, `client_for_url`, `is_private_or_loopback`) from `src/xrpl/nft_image.rs` into `src/xrpl/safe_http.rs`.
- Consolidated `src/xrpl/txspec/` test helpers into `txspec::test_support` and added local JSON-RPC mock coverage for minting-tag write guards.
- Synced bilingual documentation (`docs/{tech,directory,security,architecture,test}{,-ja}.md`) and removed hand-maintained `Cargo.lock` patch version pins from prose.

## [0.10.2] - 2026-11-11

### Added

- README demo: `docs/demo.tape` (vhs) renders `docs/demo.gif` with `mise run demo`; it runs the debug binary read-only with a scrubbed environment and throwaway config/data dirs. `vhs` is added to the mise tools.
- `[flare.fassets] expected_tag_manager`: payable tag reservations require this out-of-band address pin and a 10 FLR fee ceiling. Unknown config keys and discarded keybinding sections now produce stderr warnings without exposing values.
- Focused regressions for field-less transaction composers, malformed balances, typed connectivity errors, FDC proof binding, signing invariants and panic-safe network-id restoration.

### Fixed

- The Wallet composer no longer panics on the field-less `DIDDelete` form; a dropped network-watch sender no longer spins the poll task at 100% CPU; multi-key bindings are consumed after a match.
- dUNL expiry uses Euclidean days and shows `expired` instead of a negative/zero day count; NFT/AMM fees from malformed node data cannot wrap through `as u16`; XRP-labelled issued objects are not divided by 1e6.
- `TicketCount=00` cannot produce a zero-ticket transaction, and NFT/MPT `TransferFee=00` is treated as zero. `XRPL_NETWORK` is trimmed, and a partial `[xrpl]` table merges with defaults instead of aborting startup.
- Account balances are parsed strictly in drops, so malformed node data cannot become a zero-balance refusal; `account_tx` not-found handling has one conversion layer.
- FDC DA proofs are bound to the requested transaction, owner and voting round. Direct-mint writes fail closed when pause/limit reads fail. The signing boundary validates fee/sequence/ledger invariants, and Xahau's thread-local network id is restored even on panic.
- Direct Mint rejects a zero FXRP recipient; SetRegularKey signing applies the same address validation as simulate; FDC API keys are redacted and remote error text is sanitized.
- Transaction/validator overlays clamp scrolling to wrapped content without cloning every line each frame. Status-bar state is updated outside render, and composite panels no longer drop sibling actions.
- `--self-uninstall` works with a broken config and warns when a separate `rp` binary remains. A terminal event-stream error is logged instead of disappearing silently.

### Changed

- `config.default.toml` no longer carries the `[xrpl]` block: `Config::new` only ever merged its keybindings, so the block (account, issuer, oracles, pairs) had no effect and could drift from `config/defaults.rs`. The I-5 precedence row in `docs/security*.md` now says so.
- Removed the unused `[styles]` config surface. Default config/data directories no longer contain the upstream `com.kdheepak` identifier; platform paths and the fact that `.env` is not auto-loaded are documented.
- `--account` is TUI-only and rejected for `-x` commands rather than ignored. `xrpl::txspec` now shares one set of helpers/macros and uses strict drops parsing and exact decimal AMM comparisons.

## [0.10.1] - 2026-11-08

### Fixed

- TUI TrustSet refuses a malformed currency (e.g. `US D`) before simulate with `invalid IOU currency code`, like Payment; before, it went to the node raw and only the node rejected it.

### Changed

- Built-in defaults moved from `config.json5` to `config.default.toml`, parsed by the `toml` crate already in use; the `json5` dependency is gone.
- `install.sh`: removed the animated banner and the fake download progress bar and sleeps; installs are no longer slowed on a TTY.
- Dependencies: `cargo update` within semver; dev-dependency `tokio-tungstenite` 0.24 → 0.30. The `deny.toml` ban and the Dependabot ignore that kept it on xrpl-rust's 0.24 tree are removed; the lockfile now holds both versions (test fixture only, not in the release binary).

## [0.10.0] - 2026-10-28

### Fixed

- TUI: keystrokes were randomly lost (roughly 1 in 3 runs). The terminal event stream started before the NFT image picker queried the terminal, so the picker missed its replies and left a thread reading stdin that stole keys. The event stream now starts after every component's `init`.
- `-x book` / `-x amm` accept a currency symbol such as `RLUSD` (sent as its 160-bit code, same rule as `xrpl.currency`); before, anything that was not a 3-letter or hex code failed with `bad currency`.
- DESIGN.md: TX detail / validator overlays close with `Enter` (`Esc` was documented but is not bound).

### Changed

- Dependencies: `kobe-xrpl` 4 (with `kobe-core` 4, replacing `kobe-primitives`), `vergen-gix` 10, everything else updated within semver. MSRV (`rust-version`) is now **1.99**.
- Write specs accept a currency symbol such as `RLUSD:rIssuer:10` too (converted to the 160-bit code before validation), matching the reads: `-x offer-create` / `amm-deposit` amounts, `amm-withdraw` assets, and `tx` amount / bridge issue fields. Before, only 3-letter or 40-hex codes passed (`invalid IOU currency code`).
- The TUI Payment (IOU) and TrustSet composers accept a currency symbol such as `RLUSD` too. A symbol keeps its case (`Rlusd` is a different token); 3-letter codes are still uppercased.

## [0.9.1] - 2026-10-26

### Changed

- `xrpl.currency_code` is now optional: unset, the order-book quote code is derived from `xrpl.currency` (3-letter code as is, otherwise zero-padded 160-bit hex), so changing `currency` no longer leaves the book on the old token. Set it only for a code that cannot be derived, e.g. an AMM LP token. An existing `currency_code` keeps taking precedence.

## [0.9.0] - 2026-10-26

### Added

- FXRP Mint composer (`6`) prefills `Flare recipient` with your own Smart Account personal account (full address shown; only when the Overview Flare read is for the signing account and under 300 s old), so an XRPL-key-only user needs no other Flare address. The personal account is a Flare RPC answer with no pin: the composer says so and asks you to check it on an explorer (security.md S-019 / R-019).
- `-x sa-status <XRPL tx hash>`: read-only; has a Smart Account payment (`sa-memo` / `sa-call` / `sa-vault`) been finalized on Flare (`isTransactionIdUsed`; a plain C2 mint is not tracked)? `-x sa-memo` now waits up to 5 minutes (`--no-wait` skips) for a public executor and, if none finalizes it, prints the `sa-status` / `fxrp-execute <tx> --data 0x` follow-up. The wait never fails the command (the Payment is already validated): a Flare read error is reported with the re-check hint and the exit stays 0. With an executor pinned, `0xE0` / `0xE1` / `0xE2` do not wait (only the pinned executor can finalize). `sa-call` does not wait: a public executor lacks the user-operation bytes.

### Changed

- The TUI message after an FXRP Mint payment no longer implies the next step is C3: it says a public executor usually finalizes within minutes (not guaranteed; no fee floor is known) and how to finalize it yourself (EVM key, FLR).
- Docs: every `docs/*.md` is now English with a Japanese twin `*-ja.md`; `ROADMAP.md` (English, holds the coverage table that TC-248 reads) and `ROADMAP-ja.md` are reorganised by area (XRPL / UI-UX / Flare / quality) with an at-a-glance board, grouped unsupported transaction types, a verification-debt table and explicit proposals (F5-a/b/c). Smart Account data is documented as never persisted (architecture §6.9). Rule in `AGENTS.md`: change both languages together.
- Docs: Flare requirements / README / architecture / DESIGN / security / test / ROADMAP updated for the XRPL-only vs EVM-key split. A read-only mainnet scan found public executors (905 plain + 1000+ Smart Account mints in about 50 days, 95–177 s after XRPL validation); whether one picks up a low-fee payment is unmeasured, and no Flare write has been sent on mainnet.

### Security

- `RUSTSEC-2026-0387` (`crypto-bigint` 0.5.5, timing variability) is ignored in `deny.toml` and the new `.cargo/audit.toml`: it is pinned by `k256` / `ecdsa` 0.16 (xrpl-rust, kobe-xrpl, alloy) and the fixed 0.7.6 is semver-incompatible. Remove both entries once upstream moves to `elliptic-curve` 0.14 (security.md).

## [0.8.0] - 2026-10-21

### Added

- FXRP Direct Mint guards for FAssets v1.3: the C2 Payment is refused when the amount does not exceed the Direct Mint fees (a payment below the minimum fee is minted entirely to the fee receiver on Flare) or while FXRP minting is paused (`mintingPaused()` / `emergencyPauseLevel()`, shown as a badge in the FXRP panel). C3 now reports what the receipt actually did: minted, delayed by the mint rate limit (re-run with the same proof after `executionAllowedAt`), or payment lost to the fee receiver — previously any non-reverting call was shown as success.
- FXRP panel shows the Direct Mint limits (`Max now` = largest mint that is neither delayed nor over the cap; `Cap used`), read in the same Flare batch; the FXRP Mint composer refuses an amount above the global minting cap headroom (the mint would revert and the XRP would wait in the Core Vault).
- CLI `-x fxrp [--tag N]`: read-only Flare FXRP report (JSON) — Direct Mint fees / pause / limits, MintingTagManager (reservation fee, next tag, executor-change cooldown; with `--tag` the owner, minting recipient, allowed executor and any pending executor change), the Core Vault holdings, the registered agent vaults and the global redemption queue (tickets, total XRP and lots, 10 largest agents).
- FTSO panel shows each feed's age (`2s`, `5m`, `3h`) instead of the raw unix timestamp; feeds older than 60 s (or never updated) are highlighted as stale.
- Flare EVM write commands (CLI only; need `[flare.fassets] execute = true`, the Flare EVM key and `--yes` on Flare mainnet; every call estimates gas first): `-x fxrp-execute <XRPL tx hash> [--data HEX]` proves the Direct Mint Payment with the Flare Data Connector (verifier → `FdcHub` attestation, about 20 FLR on mainnet → voting round → DA layer proof) and finalizes it in one command; `-x fxrp-redeem <XRP> <r-address> [--tag N]` (`redeemAmount` / `redeemWithTag`); `-x fxrp-tag-reserve`, `fxrp-tag-set <tag> [--recipient] [--executor]`, `fxrp-tag-transfer <tag> <to>`. New env `FDC_VERIFIER_URL`, `FDC_DA_URL`, `FDC_VERIFIER_API_KEY` (https only).
- `-x sa-vault <firelight|upshift> <deposit|request-redeem|claim> <vault_id> <value>`: Smart Account vault instruction as an XRPL Payment to the operator, through the existing operator-pin / fee-bound / simulate pipeline (the vault id is checked against `getVaults()`).
- `-x sa-memo <ignore-memo|set-nonce|replace-fee|set-executor|remove-executor> <XRP>`: Smart Account memo instructions `0xE0` / `0xE1` / `0xE2` / `0xD0` / `0xD1` (layouts from upstream `MemoInstructions.sol`) as a Direct Mint Payment to the Core Vault through the existing C2 guards (Core Vault pin, fee check, simulate-first, `--yes` on mainnet). It reads the personal account first: `0xE0` / `0xE2` need `--target` not yet minted, `0xE1` needs `--target` already minted plus `newNonce > getNonce` with a jump of at most `u32::MAX`, and a pinned executor is shown (it alone can finalize; `0xD0` / `0xD1` bypass the pin). An executor finalizes with `fxrp-execute <tx> --data 0x`. Verified live on Coston2 (`0xD0`, `0xD1`, `0xE1`, `0xE2`).
- `-x sa-call <XRP> --call TARGET:0xDATA …`: Smart Account custom instruction `0xFE` (calls run from the personal account, value 0): sends the 42-byte memo with the keccak256 of the `PackedUserOperation` and prints the user-operation bytes for `fxrp-execute <tx> --data 0x…`. Verified live on Coston2. `fxrp-execute --round N` resumes a run whose attestation fee was already paid.
- `fxrp-redeem` warns when the receipt carries `RedemptionAmountIncomplete` (remaining UBA) or the older `RedemptionRequestIncomplete` (remaining lots): only part of the amount was allocated.
- FXRP panel shows the personal account's Firelight / Upshift vault positions (vault list from `MasterAccountController.getVaults()`; share balance converted with ERC-4626 `convertToAssets` when the vault has it).

### Security

- Flare writes verify the RPC `eth_chainId` once up front (every Flare subcommand) and decide the mainnet `--yes` gate from the reported chain id; the TUI pairs the XRPL network with its Flare network (`check_network_pair`) for C2 / Smart Account / C3, and C3 gates on the Flare network.
- Flare EVM writes are capped at 10 FLR of gas cost (`MAX_TX_FEE_WEI`, via `send_capped`); FDC reads round parameters before paying the attestation fee and prints the tx hash and a `--round` resume hint; `sa-memo` / `sa-call` apply the same cap checks.
- TUI FXRP Direct Mint and Smart Account (`0x01`/`0x02`) payments re-read the Flare views (fees, Core Vault, pause / mint cap, operator, instruction fee) right before signing and refuse when they differ from the composer's snapshot (`flare::verify_direct_mint_terms` / `verify_smart_account_terms`); the 300 s snapshot age limit is now only a secondary guard. Vault instructions re-check the operator pin only.
- XRPL writes carry the compose-time network and are refused after a network switch; submit is a single attempt (no blind resubmit) and a lost reply is resolved with a `tx(hash)` lookup (makes S-014 true).
- EIP-55 checksums are enforced on mixed-case EVM addresses; `tag_owner` treats only reverts as "not reserved".
- Keybindings are restricted to an allowlist (rejected at load); config permissions are checked on the file actually read; `~` is expanded in `config_dir` / `data_dir` / `LAZYXRP_*`; credentials resolve CLI > env > file, a lower source's other kind is dropped (both kinds at one level is an error).
- More zeroization of key material in `signing.rs`; release profile builds with `overflow-checks = true`.
- `RUSTSEC-2026-0235` ignore removed (`rkyv` is not in `Cargo.lock`); `cargo audit` runs without ignores.
- `install.sh`: the `NO_VERIFY=1` MITM warning is shown at run time; binary installs no longer install Rust by default (`--install-rust` opts in).

### Changed

- NFT URIs: `ipfs://ipfs/<cid>`, upper-case `IPFS://`, `/ipfs/<cid>` and bare CIDs resolve (the doubled form used to 404); gateways are now `ipfs.io`, `gateway.pinata.cloud`, `dweb.link`; base64 `data:` URIs load; the NFT table and preview display ipfs URIs as `https://ipfs.io/ipfs/…` (openable in a browser); the URI column uses the available width and the preview shows the whole URI, sanitised of control / bidi characters.
- Key and bracketed-paste events go to the visible tab only; paste is edit-only (wallet fields and the Tx History filter) and never triggers hotkeys. Overview has no wallet; Tx History `f` / `m` are reachable; the TrustSet form starts empty; NoFreeze needs a typed `NOFREEZE`; the watch account defaults to the signing address when a credential is present; the IOU currency row accepts up to 40 characters; the startup splash ends on a `server_info` error; Flare snapshots are cleared on network change and refused when older than 300 s; in-flight fetches are de-duplicated; help overlay lists the real bindings.
- XRPL coverage is now 50 / 77 (the nine `Loan*` types are Unsupported).
- Currency display: non-standard codes are never shown as standard ones; a fake `XRP` code is shown as a hex prefix.

### Fixed

- `terQUEUED` is reported as queued, not failed.
- DEX ask prices are computed correctly (`1e6 / quality`).
- `NetworkID` is injected when the network id is > 1024 (simulate and signing). Whether Xahau accepts `simulate` with it is **not verified** (docs/problems.md P-007).
- WebSocket has a 30 s read timeout and reconnects after a drop or a network switch.
- Domain verification accepts base58 `nH…` and hex node keys; activation = `account_info` success; dUNL validator-list field ids / VL lengths are decoded per spec; `parse_drops` is strict; IPv6 NFT URIs work.
- The Market oracle panel reports "not configured" (`XrplOracleNotConfigured`) when no oracles are configured.

### Deferred

- Split of `wallet.rs` / `wallet_composer.rs`, a `vendored-openssl` feature, install attestation / signing, and a confirm step for GlobalFreeze / RequireAuth.

## [0.7.0] - 2026-10-16

### Added

- Flare Smart Accounts (proof-based instruction flow). Overview FXRP panel rows show the Flare personal account of your XRPL address (FXRP balance, nonce, deployed?, operator, transfer / redeem instruction fees; `MasterAccountController` resolved via the Flare contract registry, same Flare poll batch and `[flare] display` gating as FXRP). Wallet composer `a` sends an `0x01` FXRP transfer (decimal FXRP amount → the token's raw base units using the FXRP `decimals()` read from the chain, exact integer math; `0x` recipient) or `0x02` FXRP redeem (lots) as an XRPL Payment of exactly `getInstructionFee(id)` XRP drops to the operator, no `DestinationTag`, with the 32-byte instruction as the only Memo; after submit the operator executes it on Flare. The composer refuses to queue until the Smart Account read (including `decimals()`) is loaded. Not included yet: custom instructions `0xFE` / `0xFF`.
- **New config `[flare.smart_accounts] expected_operator`**: the operator address returned by the Flare RPC is paid only when it equals this pin (verify it out of band); unset or mismatched → refused before any RPC. The instruction fee must be 1 drop – 10 XRP. Mainnet needs `--yes`; simulate runs before signing.
- **Declarative transaction specs (`src/xrpl/txspec/`)** and the first family, NFT: NFTokenMint / NFTokenBurn / NFTokenCreateOffer / NFTokenAcceptOffer / NFTokenCancelOffer, written through one generic path (one `GenericTxSubmit` Action trio, one `PollCommand`, the existing mainnet `--yes` / simulate-first / Fee-cap / submit-lock guards). Wallet composer `m` "Transaction" generates the form from the field specs (inline validation, help, preview; Burn and AcceptOffer need a typed `BURN` / `ACCEPT`). CLI `-x tx <TYPE> Field=value…`, `-x nft-mint --uri --taxon [--flags burnable,onlyXRP,transferable] [--transfer-fee bps] [--issuer]`, `-x nft-burn <NFTokenID> [--owner]`; all refused under `--watch`. Assets tab `x` opens the burn composer for the selected NFT. `tfMutable` minting and zero-price offers are not supported.
- XRPL coverage tracking: `src/coverage.rs` is the single source of truth (status Existing / Spec / Planned / Unsupported per transaction type, plus read / TUI / CLI write capability). `lazyxrp -x coverage` prints the table; ROADMAP.md "XRPL coverage" and the README count are checked against it by a test.
- More declarative transaction families (all via Wallet composer `m` and `-x tx`): Check ×3, TicketCreate, DepositPreauth, SignerListSet, Clawback, PaymentChannel ×3 (pasted claim `Signature` / `PublicKey`, nothing signed locally), AMMCreate / Vote / Bid / Delete, MPTokenIssuance ×3 + MPTokenAuthorize, Credential ×3, DID ×2, Oracle ×2, PermissionedDomain ×2, XChain ×6 (compact `XChainBridge=lockDoor,lockIssue,issueDoor,issueIssue`). Fund-moving and irreversible types need a typed confirmation word (e.g. `CASH`, `CLAWBACK`, `DESTROY`, `DELETE`, `COMMIT`). Writable types: **50 / 68**; attestation, Vault (MPT amounts) and ConfidentialMPT types stay Planned / Unsupported with reasons in the coverage table. Tx detail shows Clawback / MPT / Credential / DID / Oracle / PermissionedDomain fields.
- Fixed: `-x`/TUI `xrp_to_drops` accepted `+`/`-`-prefixed digits (`1.+5` became 1.05 XRP); `drops_to_xrp` loses no digits above 2^53 drops.

### Security

- NFT image / `xrp-ledger.toml` fetches: a redirect from https to http is refused; the private-address guard now also rejects IPv4 hidden in IPv6 (IPv4-compatible `::a.b.c.d`, NAT64 `64:ff9b::/96`, 6to4 `2002::/16`), deprecated site-local `fec0::/10` and `0.0.0.0/8`.
- Text from RPC nodes (server host / version, CLI error and engine messages) has bidi-override and zero-width format characters stripped as well as control characters, so it cannot visually reorder or hide text.
- Transaction detail: an absurd `date` / time field no longer overflows (debug panic, wrapped date in release); it shows the `----` placeholder.
- `install.sh` and the README one-liner download over https only (`--proto '=https'`, also for every redirect hop).

## [0.6.1] - 2026-10-11

### Fixed

- Market tab AMM panel stayed on "loading" forever: nothing ever fetched `amm_info`. It is now polled for the configured book pair (mainnet XRP/RLUSD shows the pool); a pair without a pool shows "no AMM pool for this pair" in the panel, without a status-bar error.

### Changed

- Internal cleanup (no CLI/TUI behavior change): shared submit helpers for TUI and `-x` writes, dead actions/events and pass-through wrappers removed, dependencies `config`, `signal-hook`, `tracing-error`, `strum`, `url`, `time` and build-dep `anyhow` dropped. User `config.toml` is now read with `toml` directly: keys are matched as written (the old loader lowercased keys and coerced quoted numbers).

## [0.6.0] - 2026-10-11

### Added

- `--watch`: read-only start. No signing key is loaded (env, config, `--seed` / `--mnemonic`, `FLARE_EVM_KEY`); the TUI shows the account panel for the key's address (or `--account`) without the composer or key generation, and `-x` writes are refused.

## [0.5.0] - 2026-10-11

### Added

- AccountDelete: Wallet composer `x` and `-x account-delete <DEST>`. Deletes the signing account and sends the remaining XRP to the destination (X-address for a destination tag). The TUI always asks you to type `DELETE` first; the CLI follows the usual simulate → `--yes` on mainnet flow. The fee (owner reserve) comes from simulate.

### Changed

- Wallet panel: an address with no account on the connected network (unfunded or deleted) now says so instead of showing "None".

## [0.4.2] - 2026-10-11

### Fixed

- FXRP Mint (C2) payments were refused at `simulate` ("Field 'Memos.Memo.MemoFormat' has bad type"): unset memo fields were sent as `null`. Null fields are now dropped before `simulate`.
- FXRP Execute (C3) called an `executeDirectMinting` signature the AssetManager does not have and could never succeed. It now sends the deployed `IXRPPayment.Proof` and takes the DA layer answer as returned (`{"response": {…}, "proof": [...]}`); the old hex-`response` form is rejected. A reverted execution is now reported as an error instead of a success. Verified on XRPL testnet + Coston2.

## [0.4.1] - 2026-10-11

### Added

- Wallet: submitting the same write with identical parameters again is refused until the first one's result arrives (double `s` / repeated confirm).
- `-x offers` and the OfferCancel list now include every open offer (`account_offers` marker paging; previously the first 200).

### Fixed

- WebSocket ledger-close and account-transaction events were never recognized (the XRPL client re-wrapped stream messages and dropped their `type`), so the TUI refreshed only on the poll interval and the Server panel showed `Reserve: - XRP`. Raw frames are now read.

## [0.4.0] - 2026-10-11

### Added

- Wallet composer `9` **EscrowCreate** (XRP, FinishAfter / optional CancelAfter as `90s` / `30m` / `2h` / `7d` from now) and `0` **Escrows**: list escrows you own or receive, `s` EscrowFinish / `c` EscrowCancel. TUI only; crypto-condition escrows can only be cancelled.
- AMM deposit / withdraw: Wallet composer `d` **AMMDeposit** (two-asset, both amounts are maxima) and `w` **AMMWithdraw** (all, or an LP-token amount), plus `-x amm-deposit <AMOUNT> <AMOUNT2>` / `-x amm-withdraw <ASSET> <ASSET2> [--lp N]`.

### Changed

- Internal: the poll task's write paths moved to `src/xrpl/submit.rs` (no behavior change).

### Fixed

- Market AMM panel and `-x amm` showed `asset2 XRP`, empty pools and `0 ?` LP against live rippled: `amm_info` fields are snake_case (`amount`, `amount2`, `lp_token`, `trading_fee`), not ledger-object casing.

## [0.3.1] - 2026-10-11

### Added

- `-x offer-create <GETS> <PAYS>` — place a DEX offer from the CLI (specs `XRP:drops` / `CUR:issuer:value`, checked before any RPC).
- `-x faucet [ADDR]` — testnet/devnet only. Without `ADDR`, keys are generated locally and only the address is sent to the faucet; the seed is printed once and never saved.
- `mise run e2e-testnet` — opt-in live testnet run of every `-x` write path (not in CI).

### Changed

- **CLI writes (`send`, `offer-create`, `offer-cancel`) now wait until the transaction is validated** and exit non-zero unless the final result is `tes…` (or the transaction expires, or 5 minutes pass). `--no-wait` restores the old return-after-submit behavior.

### Security

- Before signing, the endpoint's `server_info.network_id` must match the selected network (TUI and CLI). Previously a custom `XRPL_RPC_SERVER` / `rpc_server` / `--server` on mainnet combined with `--network testnet` skipped the `--yes` guard and still signed and submitted to mainnet.
- **Breaking (FXRP Direct Mint):** the Core Vault address returned by the Flare RPC is signed only when it equals the new `[flare.fassets] expected_core_vault` (verify it out of band and set it); unset or mismatched → refused.
- Signing refuses a `simulate` answer whose `Sequence` differs from the requested one or whose `LastLedgerSequence` is more than 100 ledgers past its `ledger_index`.
- The Payment quote (`p`) only uses path alternatives in the requested Send max currency/issuer; overflowing amounts are an error instead of wrapping.
- The transaction hash shown and waited on is computed from the signed blob, not taken from the node.
- `simulate` result strings are stripped of control characters before they reach error output.
- `-x faucet` no longer follows redirects and caps the response body.
- The JSON-RPC client no longer follows redirects (a node could otherwise forward the signed `submit` body to another URL).
- The Flare EVM executor key is read and removed from the environment at startup (it was removed lazily on first use, while other tasks ran, and lost after one failed attempt); env secret copies are zeroized.
- The TUI submit result shows the signed fee (`<hash> · fee N drops`).
- `XRP:<drops>:<extra>` amount specs are rejected; `-x send` validates the amount (> 0) before any RPC.
- The key-generation popup is cleared on network switch and its seed is zeroized on drop; `-x faucet` keeps the generated seed in a secret type.
- CI/CD actions pinned to commit SHAs; `cross` pinned.

### Fixed

- CLI wait: a transaction validated between the `tx` check and the ledger read is no longer reported as expired.

## [0.3.0] - 2026-10-10

### Added

- Wallet composer: OfferCancel (`8`), Payment **Send max** (cross-currency via default paths) and `p` quote via `ripple_path_find` + `[xrpl] slippage_bps`.
- `-x offers <ADDR>` and `-x offer-cancel <SEQ>`.
- Global keybindings can be overridden from the user config.

### Changed

- **Breaking:** bare subcommands (`lazyxrp info`) and `lazyxrp watch` were removed — use `lazyxrp -x <cmd>`; plain `lazyxrp` starts the TUI.
- `-x send` simulates before signing and exits non-zero when signing or submission fails.
- Payment validation is shared by the composer preview, submit, quote and the poll task.

### Fixed

- Every write failed against live rippled 3.x: `simulate` does not return `LastLedgerSequence`; it is now filled from `ledger_index + 20`.

### Security

- Audit hardening: GitHub token kept out of `argv` in `install.sh`, guarded `xrp-ledger.toml` fetch, no panics on oversized remote numbers or multibyte remote strings.

## Earlier versions

See [GitHub Releases](https://github.com/boborder/lazyxrp/releases) for 0.2.11 and older.

[Unreleased]: https://github.com/boborder/lazyxrp/compare/v0.13.1...HEAD
[0.13.1]: https://github.com/boborder/lazyxrp/compare/v0.13.0...v0.13.1
[0.13.0]: https://github.com/boborder/lazyxrp/compare/v0.12.1...v0.13.0
[0.12.1]: https://github.com/boborder/lazyxrp/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/boborder/lazyxrp/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/boborder/lazyxrp/compare/v0.10.2...v0.11.0
[0.10.2]: https://github.com/boborder/lazyxrp/compare/v0.10.1...v0.10.2
[0.10.1]: https://github.com/boborder/lazyxrp/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/boborder/lazyxrp/compare/v0.9.1...v0.10.0
[0.9.1]: https://github.com/boborder/lazyxrp/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/boborder/lazyxrp/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/boborder/lazyxrp/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/boborder/lazyxrp/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/boborder/lazyxrp/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/boborder/lazyxrp/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/boborder/lazyxrp/compare/v0.4.2...v0.5.0
[0.4.2]: https://github.com/boborder/lazyxrp/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/boborder/lazyxrp/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/boborder/lazyxrp/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/boborder/lazyxrp/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/boborder/lazyxrp/compare/v0.2.11...v0.3.0
