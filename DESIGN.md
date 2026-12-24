---
version: alpha
name: LazyXRP
description: Dense XRPL trading terminal — royal-blue chrome, turquoise metadata, ledger-semantic green/red.
omitted:
  - section: typography
    reason: "Terminal TUI — no shipped font; hierarchy is ratatui modifiers only (bold/underlined/italic/reversed)."
  - section: spacing
    reason: "Layout is proportional area splits (%), not a px spacing scale — see Layout."
  - section: rounded
    reason: "Panels use a single ratatui BorderType::Rounded; no radius scale."
colors:
  primary: "#1E90FF"
  border: "#4169E1"
  title: "#6495ED"
  secondary: "#40E0D0"
  muted: "#778899"
  success: "#3CB371"
  error: "#DC143C"
  warning: "#FFA500"
  flag: "#64C8FF"
  highlight-fg: "#FFFFFF"
  chart-value-fg: "#0F172A"
components:
  panel-focused:
    textColor: "{colors.title}"
  panel-unfocused:
    textColor: "{colors.muted}"
  table-selected-row:
    backgroundColor: "{colors.border}"
    textColor: "{colors.highlight-fg}"
  chart-value:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.chart-value-fg}"
  flag-chip:
    textColor: "{colors.flag}"
  badge-production:
    backgroundColor: "{colors.error}"
  badge-non-production:
    backgroundColor: "{colors.warning}"
  status-online:
    backgroundColor: "{colors.success}"
  status-offline:
    backgroundColor: "{colors.error}"
  hash-text:
    textColor: "{colors.secondary}"
---
# DESIGN — TUI look & feel

What is **seen and operated**. Behavior, poll, and submit: [`docs/architecture.md`](docs/architecture.md). Guards: [`docs/security.md`](docs/security.md). Tokens: `src/components/shared/theme.rs`.

Doc map: [`AGENTS.md`](AGENTS.md).

---

## 1. Overview

Dense XRPL dashboard in the terminal. Royal-blue chrome + turquoise metadata. Focus is a bright border; everything else stays slate-muted. No shadows, no page canvas — the terminal background is the canvas.

Mood: trading-terminal, not marketing site. One accent family (dodger/cornflower/royal). Green/red are **ledger semantics** (bid/in, ask/out, tesSUCCESS/error), not decoration.

---

## 2. Colors (`theme.rs`)

| Token | RGB | Hex | Role |
|-------|-----|-----|------|
| `ACCENT` | 30,144,255 | `#1E90FF` | Focused border, values, table header, selected-row intent |
| `BORDER` / `HIGHLIGHT_BG` | 65,105,225 | `#4169E1` | Selected row background (focused) |
| `TITLE` | 100,149,237 | `#6495ED` | Focused panel title |
| `SECONDARY` | 64,224,208 | `#40E0D0` | Hashes, metadata |
| `MUTED` | 119,136,153 | `#778899` | Unfocused chrome, dim labels, footer |
| `SUCCESS` | 60,179,113 | `#3CB371` | Bid, inbound ▲, tesSUCCESS, valid preview, ONLINE |
| `ERROR` | 220,20,60 | `#DC143C` | Ask, outbound ▼, errors, OFFLINE, **mainnet/xahau** badge |
| `WARNING` | 255,165,0 | `#FFA500` | Incomplete preview, CONNECTING, **test/dev/xahau-test** badge |
| `FLAG` | 100,200,255 | `#64C8FF` | Account flag chips |
| `HIGHLIGHT_FG` | 255,255,255 | `#FFFFFF` | Text on selected row |
| `CHART_VALUE_FG` | 15,23,42 | `#0F172A` | Text on `ACCENT` fills |

**Frontmatter mapping:** `primary` = `ACCENT`; `border` = `BORDER` = `HIGHLIGHT_BG` (identical RGB). `panel-*` `textColor` is the title color. Focused border = `ACCENT` / unfocused = `MUTED` (`borderColor` is a non-standard property, so it stays out of the frontmatter — see the Components table).

---

## 3. Typography

No shipped font — the terminal provides it. Hierarchy is ratatui modifiers only: header `bold+underlined` (`header_row_style`); focused title `bold`; selected row `bold`; splash connecting line `italic`; unfocused chrome `MUTED`; help keys `ACCENT+bold`.

---

## 4. Layout

**Shell** (`app.rs` draw): tabs 1 row → main `Fill` → hints 1 row → status 1 row. FPS counter: 10×1 at top-right of main.

| Tab | Title (shipped) | Split | Focus targets |
|-----|-----------------|-------|---------------|
| 0 | `󰖟 Overview` | Flare on: **44 / 56** horizontal; right = combined `Fill` + Flare wallet **7 rows** (not a focus target). Flare off: server full width | 2 (server, combined) or 1 |
| 1 | `󰀉 Account` | **46 / 54** vertical. Top = wallet **or** account (seed present → wallet). Bottom = tx history | 2 (top / history) |
| 2 | `󰠿 Market` | Top **70%**: book **62%** \| path/AMM/lines **38%** (34/33/33). Bottom **30%**: FTSO+oracle 50/50, or oracle full when Flare off | 6, or 5 (FTSO skipped; index 4 → oracle) |
| 3 | `󰒍 Assets` | Vertical **30 / 30 / 20 / 20** (NFT, objects, pay channels, escrows) | 4 |

Guard: `TAB_TITLES.len() == panels.len() == 4` (`debug_assert_eq!` in `App::new`).

**Flare `[flare] display`** (pixels only; poll rules: architecture §6.7):

| Level | Overview | Market |
|-------|----------|--------|
| `full` | 44/56 + full FTSO/FXRP tables + wallet strip | Full FTSO table + oracle |
| `compact` | Same split; 1-line FTSO + 1-line FXRP | 1-line FTSO + oracle |
| `off` | Server only | FTSO hidden; oracle keeps the bottom strip |

## 5. Components

| Piece | Source | States |
|-------|--------|--------|
| Panel chrome | `panel_block` / `titled_block_with_count` | Focused: `ACCENT` rounded border + `TITLE`. Unfocused: `MUTED`. The second adds an optional `(i/n)` count |
| Tabs | `app.rs` `TAB_TITLES` | 4 titles with nerd-font glyphs. Active: `HIGHLIGHT_BG` bold underline. Index prefix `MUTED`. Divider ` │ ` muted |
| Table | `render_selectable_table` | Header accent underline. Focused selection: white on royal. Unfocused selection: muted reversed |
| TX row | `tx_table_row` | Hash `SECONDARY` (16-char + `…`); ▼ `ERROR` / ▲ `SUCCESS` / · `MUTED`; type `ACCENT`; ledger muted; result success/error |
| Status bar | `status_bar.rs` | Left: connection chip reversed (`● ONLINE` green / `✖ OFFLINE` red / `○ CONNECTING` orange / `● STALE` orange — XRPL turns STALE after 30 s without `server_info`; a `server_info`-labeled error is OFFLINE even with success history) + `acct:` / `srv:` / `acc:` / `bk:` freshness + `flr:` (flare dot + freshness when flare enabled; red on `FlareFetchFailed`, orange after 30 s without a success) + `dunl:` (manifest **data** age; orange `!` once older than the 10 min `DUNL_CACHE_TTL`) + optional mid price + spinner while refresh. Right: `format!(" {} ", display_name())` reversed bold — `ERROR` if `is_production()` (mainnet **or** xahau), else `WARNING` |
| Footer hints | `footer_line` | Keys bold, labels dim. Always `?` `Tab` `1-4` `jk` `hl` `^Z` `q`. Tab extras: Overview `r` `Enter` (no wallet here); Account `t` `g` `f` `r`; Market `b`; Assets `o` `x`. Keys and paste go to the **visible** tab only |
| Loading | `render_loading` | Accent braille spinner (`⠋…`) + muted message |
| Empty | `render_empty` | Muted paragraph in titled block |
| Error | `render_error` | `error: ` in `ERROR` + message |
| Help overlay | `help_overlay.rs` | Centered ~86-col popup, `Clear` + `panel_block("Keybindings", true)` |
| TX / dUNL overlay | `centered_popup_rect` | ~80% of area, clamped; never panics on tiny terminals |
| Composer preview | `payment_preview` | Green `▸ Send/Pay …` when valid; orange need-/invalid copy when not |
| Splash | `splash.rs` | Focused `LazyXRP` block; spinner + italic `Connecting` |

**Surface stack (front → back):** help / TX detail / composer modal → focused panel → unfocused panels → tab strip / footer / status. Overlay `Clear`s its rect. While overlay or composer is open, background tables must not change selection.

---

## 6. Keys (operated)

Defaults: [`config.default.toml`](config.default.toml) `keybindings.Splash`. User merge: the platform-specific `config.toml` documented in `README.md` — same-key entries override, new keys add, unlisted defaults stay (no unbind). `Tab` / `Shift+Tab` / `1`–`4` and panel-local keys below are hard-coded.

```toml
[keybindings.Splash]
"<x>" = "Help"          # add
"<r>" = "RefreshBook"   # override default RefreshAccount
```

| Key | Action |
|-----|--------|
| `q` | Quit (disabled while `keymap_suppressed`) |
| `Ctrl-c`, `Ctrl-d` | Hardcoded always-quit only while a modal sets `keymap_suppressed`; otherwise these are configurable `[keybindings.Splash]` bindings (Quit by default) |
| `Ctrl-z` | Suspend |
| `Ctrl-n` | Cycle network badge: mainnet→testnet→devnet→xahau→xahau-test (session only) |
| `r` / `b` / `o` | Refresh account / book / ledger objects |
| `j` `k` / arrows | Row select |
| `h` `l` / arrows | Panel focus in tab |
| `Enter` | TX detail overlay (dUNL detail on Overview server) |
| `?` | Help overlay; `Esc` or `?` closes |
| `1`–`4` | Jump tab |

**Mouse** (root `mouse = true` in `config.toml`; off by default because capture disables the terminal's text selection, which then needs Shift / Option). Click a tab to jump to it; click a panel to focus it and select the table row under the pointer; the wheel focuses the panel under the pointer and moves its row selection like `j` / `k`. Inside an open composer a click focuses the form row under the pointer or selects the picker / list entry under it (same as moving there with `Tab` / `j` / `k`); it never edits, opens, submits or confirms (`e` / `Enter` / `s` stay on the keyboard), and a type-to-confirm prompt ignores clicks. While a modal owns input, clicks cannot switch tab or panel and the wheel does nothing; the help overlay ignores the mouse entirely.

### Panel-local (focus / modal)

**Wallet + composer** (`wallet.rs`, `wallet_composer.rs`)

| Context | Key | Effect |
|---------|-----|--------|
| Table, modal closed | `j`/`k`, arrows | Row + scrollbar |
| Table | `Enter` | TX detail |
| Wallet | `t`, `g` | Account tab only. `t`: composer picker (Payment, AccountSet, SetRegularKey, OfferCreate, TrustSet, FXRP Mint, Execute, OfferCancel, EscrowCreate, Escrows, AMMDeposit, AMMWithdraw, AccountDelete, Smart Account); needs a funded account. `g`: key generation (works for an unfunded seed; the popup draws in every wallet state). Under `--watch` the Wallet panel is replaced by the read-only Account panel (no `t` / `g`) |
| Picker | `m` | **Transaction** (row 14): second list of spec'd types (`NFTokenMint`, `NFTokenBurn`, …; `j`/`k`/arrows, `Enter`; Esc → picker). Form is generated from the type's field specs |
| Transaction | `j`/`k`, `Tab`, `[` `]`, `e`, `Enter` | Field nav / edit like other forms; the focused row shows its help text and inline validation error; preview `▸ <summary>` green when valid, orange with the error otherwise. `s` / `Ctrl-s` queue; Esc → type list. Types with a confirm phrase (e.g. `BURN`, `ACCEPT`, `CASH`, `DELETE`; list in [`docs/architecture.md`](docs/architecture.md) §2.1): `s` opens a type-to-confirm (Esc restores the form) |
| Smart Account | `a` (picker), `i`, `e`, `Tab`, `s` | Needs the Overview Flare read (incl. FXRP `decimals()`; no read → no composer). `i` flips `0x01` FXRP transfer ↔ `0x02` redeem; rows: Flare recipient (transfer only) + Amount FXRP (decimal, converted to base units with the read `decimals()`; extra fraction digits refused) / Lots; header shows operator + pin status, fee (XRP) and personal-account FXRP balance. Overview FXRP panel gains rows: `Smart acct`, `SA FXRP`, `Nonce · deployed`, `Operator`, `SA fee` |
| FXRP Mint | `6` (picker), `e`, `Tab`, `s` | Needs the Overview Flare read (Core Vault, fees, pause). Rows: Flare recipient + Amount XRP. The recipient is prefilled with your own Smart Account personal account when the read is for the signing account and under 300 s old (full address, editable; a dim line says when it equals the personal account and that it is a Flare RPC answer to check on an explorer); otherwise empty. After the Payment the flash points to finalization (public executor, or composer `7` / `-x fxrp-execute` with an EVM key) |
| Picker | `Tab`, `j`/`k`, arrows, `1`–`9`, `0`, `d`, `w`, `x`, `a`, `m` | Phase select; the list scrolls to keep the selection visible when the wallet panel is short |
| Forms | `Tab`, `[` `]`, `Enter` | Field nav; AccountSet `e` edits |
| Payment | `i` | XRP ↔ IOU (resets row); last row **Send max** (`XRP:drops` / `CUR:issuer:value`, empty = same currency) → cross-currency via default paths, preview adds `spend ≤ …` |
| Payment | `p` | Quote Send max via `ripple_path_find` in the Send max field's currency (`XRP` or `CUR:issuer`; empty + IOU Amount → XRP), + `slippage_bps`; fills the field |
| OfferCancel | `j`/`k`, `s` | Select own open offer (fetched on open), cancel it |
| EscrowCreate | form | Destination, Amount XRP, FinishAfter, CancelAfter (optional) — times relative to submit: `90s` / `30m` / `2h` / `7d`; CancelAfter must be later than FinishAfter |
| Escrows | `j`/`k`, `s`, `c` | Escrows you own or receive (fetched on open; `?` seq = creating tx not resolved); `s` EscrowFinish, `c` EscrowCancel. Crypto-condition escrows can only be cancelled |
| AMMDeposit | form | Amount, Amount2 — `XRP:drops` / `CUR:issuer:value`, both maxima; the pair names the pool (two-asset only) |
| AMMWithdraw | form | Asset, Asset2 (`XRP` / `CUR:issuer`), LP amount — empty = withdraw all |
| AccountDelete | form, then type `DELETE` | Destination (classic, or X-address for a tag). Submit always opens a type-to-confirm; Esc keeps the destination. Remaining XRP goes to Destination; fee = owner reserve |
| Submit | `s`, `Ctrl-s` | Queue; preview color as in §5 |

**Tx history:** `f` filter (`Enter` confirm, `Esc` cancel; typing owns the keyboard — `q` / digits are filter text); `m` next page when marker. **Paste** (bracketed) inserts into the field being edited only and never triggers hotkeys.

**NFT:** `j`/`k` select (URI → image fetch); `x` (Assets tab) opens the Account-tab Transaction composer on NFTokenBurn with the selected NFTokenID prefilled (needs a signing credential; still goes through the `BURN` confirm and simulate).

**Tables** (book, lines, objects, path find): `j`/`k` + `Enter` → overlay.

**TX detail** (also the dUNL `Validator #N` overlay): `j`/`k` scroll; `Enter` closes (`TxDetailToggle`; `Esc` is not bound). A partial payment shows the delivered amount in the warning colour right below `Amount`. Consumes actions so tables underneath stay put.

New global binding: `config.default.toml` + `Action` + `app.rs` dispatch; document here and in [`docs/test.md`](docs/test.md) when user-visible.

---

## 7. Do's and Don'ts

**Do**

- Draw chrome through `theme.rs` helpers.
- Put values on `ACCENT` fills with `chart_value_style()` (`CHART_VALUE_FG`).
- Keep composer/forms behind `SetKeymapSuppression(true)` so bare `q` does not quit.
- Treat mainnet **and** xahau as the red network badge (`Network::is_production()`).

**Don't**

- Hardcode `Color::Black` or raw RGB in panels.
- Invent a fifth tab or `1`–`5` jump (runtime is `1`–`4`).
- Draw Account as three stacked panels — top is wallet **xor** account.
- Persist `Ctrl-n` into `config.toml` from the TUI.
- Change selection under an open overlay.

---

## 8. Agent prompt (when drawing TUI)

Royal-blue ratatui dashboard. Rounded panels. Focus = dodger-blue border + cornflower title; idle = slate. Selected row = white on royal. Hashes turquoise. Bid/in green, ask/out crimson. Status: reversed ONLINE/OFFLINE/CONNECTING/STALE chip left; reversed network name right (crimson on mainnet/xahau, orange otherwise). Tabs: `1 󰖟 Overview` … `4 󰒍 Assets`. Spinner `⠋` in accent. Valid composer line green `▸`; incomplete orange. Never black text on blue fills — use slate `#0F172A`.
