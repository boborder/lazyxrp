# tech.md

[English](tech.md)

**Role:** 技術スタック・API 連携（依存クレート、環境変数、XRPL/Flare RPC の接続面）。

## 1. 言語・ランタイム

- 言語: Rust
- Edition: 2024
- ツールチェーン: `rust-toolchain.toml` で `channel = "stable"`（components: `rustfmt`, `clippy`）。MSRV 相当は `Cargo.toml` の `rust-version = "1.99"`（`kobe-xrpl` 4 と `vergen-gix` 10 が要求。実ビルドは stable 強制のため参考値）。
- 非同期ランタイム: Tokio（`Cargo.toml` は `1`、`features = ["macros", "rt-multi-thread", "sync", "time", "net", "io-util"]`。`full` は使わない）
- 対象OS: リリース対象は [`.github/workflows/cd.yml`](../.github/workflows/cd.yml)（README Requirements が引用）。現在確認しているのは macOS arm64。

## 2. 主要ライブラリ

以下のバージョン要件は `Cargo.toml` に基づく。解決された正確なパッチバージョンは `Cargo.lock` を正とする。

### UI / CLI

- `ratatui`（`0.30`; `serde`, `macros`, `unstable-rendered-line-info`）
- `crossterm`（`0.29`; `serde`, `event-stream`）
- `clap`（`4`; `derive`, `cargo`, `wrap_help`, `unicode`, `string`）
- `ratatui-image`（`12`; `default-features = false`, `features = ["crossterm"]`。`image-defaults` は `image/default`（AVIF エンコーダ `ravif`・rayon・bmp/tiff 等）を引き込み、ビルドが遅くなるため使わない）— Kitty / Sixel / iTerm2 / halfblocks 画像プレビュー。
- `image`（`0.25`; `default-features = false`, `features = ["gif", "jpeg", "png", "webp"]`）— NFT 画像デコード。

### XRPL / 通信
- `reqwest`（`0.13`; `default-features = false`, `features = ["json", "stream", "native-tls", "charset", "http2", "system-proxy"]` — JSON-RPC と上限付き NFT metadata/image ストリーミング）。TLS は既定の rustls/`aws-lc-rs` ではなく **native-tls**（`aws-lc-sys` の C ビルドだけでクリーンビルドの大半を占めたため。`xrpl-rust` 経路の `reqwest 0.12.x` も native-tls）。`xrpl-rust` 経路では **`reqwest 0.12.x` がロックに併存**しうる（解決は `Cargo.lock` を正とする）。
- `xrpl-rust`（`1.1`）
- `kobe-xrpl`（`4`）/ `kobe-core`（`4`; `default-features = false`, `features = ["bip32", "encoding"]`、4.0 より前は `kobe-primitives`） — BIP39 secp256k1 mnemonic → BIP44 `m/44'/144'/0'/0/0` アカウント導出。
- `tokio-tungstenite = 0.30` — dev-dependency のみ（`ws.rs` テスト用ローカル WS サーバ。xrpl-rust が使う 0.24 とは別ツリー）。本体の WS は xrpl-rust 経由。
- URL 解析は `reqwest::Url`（`url` crate の再 export。直接依存は持たない）
- `base64 = 0.23` — XRPLF dUNL blob / validator manifest decode（`base64::engine::general_purpose::STANDARD`）
- `hex = 0.4` — seed / domain / validator key の hex encode/decode
- Ripple epoch → `format_ripple_time_utc` の暦変換は `xrpl/format.rs` の `civil_from_days`（依存なし。旧 `time` crate は削除）
- Payment 署名はクレート公開 API の `wallet::Wallet` + `transaction::sign`（`models::transactions::payment::Payment`）を利用し、送信時は `binarycodec::encode` した `tx_blob` に変換する。既存の XRPL family seed と BIP39 mnemonic（secp256k1 only）は `SigningCredential` に統合する。
### Flare / EVM

- `alloy`（`Cargo.toml` `2`; `default-features = false`, `features = ["std", "reqwest", "reqwest-native-tls", "essentials"]` — HTTP provider + local signer。`full` は使わない。既定の `reqwest-rustls-tls` は `aws-lc-sys` を引くため避ける）
  - `ContractRegistry` 経由で `FtsoV2` / `AssetManagerFXRP` アドレスを解決。
  - FTSOv2: `getFeedsById(bytes21[])` を 1 往復で一括取得（`fetch_ftso_prices`）。batch revert 時は `calculateFeeByIds` の fee 付きリトライ（eth_call のみ・資金移動なし）→ `getFeedById` 逐次フォールバック。`FXRP/USD` 設定は `XRP/USD` フィードに正規化。
  - FXRP Direct Mint: `directMintingPaymentAddress()` / `getDirectMinting*Fee*` view を `try_join!` 並列読み取り（`fetch_fxrp_direct_mint_info`）。
  - Flare wallet read: `eth_getBalance` + `IAssetManager.fAsset()` → `IERC20.balanceOf` / `decimals`（`fetch_flare_wallet_balance`）。
  - RPC 解決: `FLARE_RPC_URL` env > `[flare] network` preset（`flare` / `songbird` / `coston2`）。実装: `app.rs::resolve_flare_rpc_url`。https 強制・http 署名拒否: `lib.rs::check_flare_endpoint`（XRPL エンドポイントと同規則）。

### 設定・シリアライズ

- `toml`（`1`、ユーザー `config.toml` を `std::fs` + `toml::from_str` で読み、同じ crate が埋め込み `config.default.toml` もパースする。旧 `config` crate は 0.6.1 で削除）
- `directories`（`6` — `BaseDirs`）
- `serde`（`1`; `derive`, `rc`）
- `serde_json`（`1`）

### 監視性・障害対応

- `tracing`（`0.1`）
- `tracing-subscriber`（`0.3`; `env-filter`）
- `color-eyre`（`0.6`）

### セキュリティ

- `secrecy`（`0.10`; `features = ["serde"]`）
  - 署名資格情報（family seed / BIP39 mnemonic）を `SecretString`（= `SecretBox<str>`）でラップし、`Debug`/`Display` で秘密値をマスク。drop 時にゼロ化する。
  - 読み込み優先順: CLI (`--seed` / `--mnemonic`) > 対応する env var (`XRPL_SEED` / `XRPL_MNEMONIC`) > `config.toml [xrpl.signing]` の `seed` / `mnemonic`。
  - `config.toml` に秘密値を書く場合は平文ディスク保存のリスクがあるため、env var を推奨。

### 非同期・OS

- `futures`（`0.3`）— 非同期ストリーム・フューチャのコンビネータ（`tui.rs`・`ws.rs`・`poll.rs`・`fdc.rs`・`safe_http.rs` の `StreamExt` / `FutureExt` / `join_all`）。
- `tokio-util`（`0.7`; `default-features = false`）— `CancellationToken` のみ（`codec`/`io`/`time`/`net` の既定 feature を除外）で TUI / poll / WS の終了キャンセルを扱う。
- `libc`（`0.2`）— `tui.rs` での Unix Ctrl-Z サスペンド用 `SIGTSTP`（`raise`）と、`components/shared/fmt.rs` でのローカル時刻変換（`localtime_r` / `localtime_s`）。

### 依存解決メモ（リンク安定化）

- `critical-section = 1.2.0`（`features = ["std"]`）
  - `embassy-sync` 系経由で必要になる critical section 実装を `std` で提供する目的。
- `openssl`（`0.10`; `features = ["vendored"]`、`[target.'cfg(all(target_os = "linux", target_env = "gnu"))'.dependencies]` のみ）
  - `linux-gnu` クロスビルド（`i686` / `aarch64`）でターゲット側の OpenSSL dev パッケージを不要にするための vendored OpenSSL。macOS / Windows は `native-tls` 経由で Secure Transport / Schannel を使うため対象外。

## 3. ビルド設定

- ビルドスクリプト: `build.rs`
- build-dependencies:
  - `vergen-gix`（`10`; `build`）
- Release profile:
  - `codegen-units = 1`
  - `lto = "fat"`
  - `opt-level = "s"`
  - `strip = true`
  - `panic` は unwind（color-eyre のパニックレポート）

## 4. 環境変数

| 変数 | 内容 |
|---|---|
| `XRPL_NETWORK` | ネットワークプリセット（`mainnet` / `testnet` / `devnet` / `xahau` / `xahau-test`。空でない無効値は起動時に fail closed でエラー終了） |
| `XRPL_RPC_SERVER` | カスタム RPC エンドポイント（ネットワークプリセットを上書き） |
| `XRPL_WS_SERVER` | カスタム WS エンドポイント（ネットワークプリセットを上書き） |
| `XRPL_SEED` | XRPL family seed（署名用） |
| `XRPL_MNEMONIC` | BIP39 mnemonic（secp256k1、署名用） |
| `FLARE_RPC_URL` | Flare RPC URL（`[flare] network` preset より優先） |
| `FLARE_FEEDS` | Overview / Market 用 Flare フィード一覧（カンマ区切り） |
| `FLARE_FEED` | 旧互換の単一フィード指定（`FLARE_FEEDS` 未設定時のみ） |
| `FLARE_EVM_KEY` | Flare EVM 鍵（`[flare.fassets] execute=true` 時のみ。env 名は `[flare.fassets] evm_key_env`）: C3 `executeDirectMinting`（composer `7`、`-x fxrp-execute`）、`fxrp-redeem`、`fxrp-tag-*` |
| `FDC_VERIFIER_URL` | FDC proof 取得（`-x fxrp-execute`）用の FDC verifier ベース URL。既定は Flare ネットワーク別（`fdc-verifiers-mainnet` / `-testnet.flare.network`）。`https://` 必須 |
| `FDC_DA_URL` | FDC Data Availability layer のベース URL。既定は Flare ネットワーク別（`flr-` / `ctn2-data-availability.flare.network`）。`https://` 必須 |
| `FDC_VERIFIER_API_KEY` | FDC verifier の API キー。未設定時は公開用の全ゼロキーを使う |
| `LAZYXRP_CONFIG` | 設定ディレクトリの明示オーバーライド（`..` は拒否） |
| `LAZYXRP_DATA` | データディレクトリの明示オーバーライド |
| `LAZYXRP_LOG_LEVEL` | ファイルログの既定フィルタ（`tracing-subscriber` の `EnvFilter`） |

起動順は `Config::new()` → `logging::init(config.resolved_data_dir())`。`Config::new()` は `XRPL_SEED` / `XRPL_MNEMONIC` に続けて `XRPL_NETWORK` / `XRPL_RPC_SERVER` / `XRPL_WS_SERVER` を読み、設定ファイルの同項目より優先して `xrpl` に反映する。両方の署名資格情報が設定された場合は起動時にエラーにする。空でない無効な `XRPL_NETWORK` は mainnet へフォールバックせず起動時にエラー終了（fail closed）する。

```
--network CLI > XRPL_NETWORK > config.toml [xrpl] network > デフォルト (mainnet)
--server  CLI > XRPL_RPC_SERVER > config.toml rpc_server  > Network::rpc_url()
FLARE_RPC_URL env > config.toml [flare] network preset > Flare mainnet default
FLARE_FEEDS env > FLARE_FEED env > DEFAULT_FLARE_FEEDS (`FXRP/USD`, `FLR/USD`, `BTC/USD`, `ETH/USD`)
```

`config.toml` の Flare キー（詳細は [`architecture-ja.md`](architecture-ja.md) §6）:

| Key | Values | Notes |
|-----|--------|-------|
| `[flare] network` | `flare` / `songbird` / `coston2` | FTSO / FXRP / wallet read の RPC preset |
| `[flare] display` | `full` / `compact` / `off` | Overview / Market の Flare パネル密度 |
| `[flare.wallet] address` | `0x…` EVM | Overview 読み取りパネル（invalid hex は起動失敗） |
| `[flare.fassets] execute` | `true` / `false` | C3 `executeDirectMinting` ゲート（既定 `false`） |
| `[flare.fassets] expected_core_vault` | XRPL `r…` | C2 Direct Mint の Core Vault 宛先ピン。Flare RPC が返す値と一致しなければ署名拒否（未設定も拒否）。別経路で確認した値を設定 |
| `[flare.fassets] expected_tag_manager` | `0x…` EVM | 全 minting-tag 書き込み（`fxrp-tag-reserve` / `fxrp-tag-set` / `fxrp-tag-transfer`）用の Minting Tag Manager ピン。未設定または Flare RPC の回答と不一致なら署名拒否 |
| `[flare.smart_accounts] expected_operator` | XRPL `r…` | Smart Account instruction Payment の operator 宛先ピン。Flare RPC の `getXrplProviderWallets()[0]` と一致しなければ署名拒否（未設定も拒否）。別経路で確認した値を設定 |

TUI セッション内の `<Ctrl-n>` は `Network::next_network()` で XRPL ネットワークを循環（config へは永続化しない）。`xahau` は mainnet 同等の書き込みガード（`--yes`）対象。

**常駐運用:** 既定 `poll_interval_ms = 5000` はインタラクティブ向け。24/7 で公開 RPC（`xrplcluster.com` 等）を叩く場合は `15000`〜`30000` を推奨（[`architecture-ja.md`](architecture-ja.md) §3）。dUNL は 10 分 TTL キャッシュ、Flare registry 解決はプロセス内キャッシュ。

## 5. 開発コマンド

- 依存解決: `cargo build`
- タスクランナー: ルート `mise.toml`（`mise run <task>`）。`check` / `fmt` / `lint`（fmt+clippy が CI 基準）/ `test` / `test-serial` / `e2e-testnet`（opt-in の live write、[`test-ja.md`](test-ja.md)）/ `doc` / `audit`（cargo-audit + cargo-deny — CI と同一、無視リストは cargo-deny が `deny.toml`、cargo-audit が `.cargo/audit.toml`）/ `update`（`cargo update` 後に check + audit を再実行し、続けて `gc-auto`）/ `clean`（target/ と benchmark 出力を削除）/ `gates`（lint + test + doc のあと `gc-auto`）/ `gc [days]` と `gc-auto`（ローカル専用で CI は使わない。古いビルドキャッシュを解放する — macOS の孤立したデバッグオブジェクト、放置された incremental セッション、`days` 日（既定 3）どのビルドにも読まれなかったファイル。`gc-auto` は `target/` が `GC_MAX_GB`（既定 8）を超えるか、ディスクの空きが `GC_MIN_FREE_GB`（既定 20）未満のときだけ `gc` を実行）/ `bench*` / `demo`（vhs で `docs/demo.gif` を生成）/ `install` / `tags` / `release` / `tag-push`（[`maintenance-ja.md`](maintenance-ja.md)）。ツール実体は `[tools]`（rust は [`rust-toolchain.toml`](../rust-toolchain.toml) と同一チャンネル `stable`、`hyperfine`、`cargo-audit`、`cargo-deny`、`cargo-bloat`、`vhs`）。
- コンパイルチェック: `cargo check`
- ローカルインストール（任意）: ルート `./install.sh`（**HTTP 取得には `curl` または `wget` のいずれかが必須**）。英語プロンプト。`--help` でオプション確認（`--method cargo|binary`、`--install-rust` / `--no-install-rust` など）。ソースビルドはクローン済みツリーのルートから（`Cargo.toml` / `rust-toolchain.toml` と同階）。`curl | bash` だけのとき rustup で入れる既定ツールチェーンは **リポにある `rust-toolchain.toml` の `channel` を読めるかぎりそれ**で揃える（読めずに素の stdin 経路なら **`stable`** フォールバック）。GitHub Releases REST は **公開 API の無認証だと環境によりレート制限**になりうるので、任意で **`GITHUB_TOKEN` / `GITHUB_API_TOKEN`**。バイナリ配置は INSTALL_DIR 上の **`*.partial.*` にコピーしてから `mv`（失敗や中断時の掃除は EXIT の `cleanup`）。** **手動アンインストール**は `./install.sh --uninstall-help`（**PATH 上のバイナリから** `lazyxrp --self-uninstall` / `--yes` も可。バイナリ／`cargo uninstall` に加え、任意でユーザ設定・データ directory の削除例 Linux/macOS 別、`LAZYXRP_CONFIG` / `LAZYXRP_DATA` と `config.toml` の `data_dir` / `config_dir` 上書きの注意。README の Uninstall と同様）。TTY は対話 + アニメ; `-q` または非 TTY は非対話。ダウンロードは `curl` 優先（無ければ `wget`）でリトライ／タイムアウトあり。GitHub のタグ／コミット SHA 解決は **`jq` があれば優先**（無ければ従来の grep/sed）。`BINARY_INSTALL=1 ./install.sh -q` でプリビルト優先の例は従来どおり。または **[mise](https://mise.jdx.dev/)** `mise run install`（`mise.toml` のタスク経由; 詳細は `README.md`）
- 実行（TUI）: `cargo run --bin lazyxrp -- --account <r-address>`
- seed / mnemonic 指定実行（非推奨 — argv/history に露出。`XRPL_SEED` / `XRPL_MNEMONIC` か `config.toml` を推奨）: `cargo run --bin lazyxrp -- --account <r-address> --mnemonic "abandon ... about"`
- スクリプト CLI（例）:
  - `cargo run --bin lazyxrp -- -x info`
  - `cargo run --bin lazyxrp -- -x account <r-address>`
  - `cargo run --bin lazyxrp -- -x summary --account <r-address>`
  - `cargo run --bin lazyxrp -- -x book --base XRP --quote USD --issuer <r-issuer> --limit 5`（片側は XRP。IOU 同士は拒否）
  - `cargo run --bin lazyxrp -- -x nfts <r-address>`
  - `cargo run --bin lazyxrp -- -x lines <r-address>`
  - `cargo run --bin lazyxrp -- -x amm --asset1 XRP --asset2 USD --issuer2 <r-issuer>`
  - `cargo run --bin lazyxrp -- -x tx-history <r-address> --limit 20`
- ネットワーク指定例:
  - `cargo run --bin lazyxrp -- --network testnet --account <r-address>`
  - `XRPL_NETWORK=testnet cargo run --bin lazyxrp -- -x info`

## 6. 技術的制約・注意点

- macOS で一部依存に「newer macOS version でビルドされた object」のリンク警告が出る場合があるが、致命エラーは別途切り分ける。
