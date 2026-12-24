use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Tabs, Wrap},
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::{
    action::Action,
    components::{
        Component,
        panels::wallet::{is_submit_success, is_write_submit},
        shared::{
            fps::FpsCounter, help_overlay::draw_help, splash::SplashScreen, status_bar::StatusBar,
            theme,
        },
        tabs::{
            account_wallet::AccountWalletTab, assets::AssetsTab, market_oracle::MarketOracleTab,
            overview::OverviewTab,
        },
    },
    config::{Config, FlareConfig, Secrets},
    flare::DEFAULT_FLARE_FEEDS,
    network::Network,
    tui::{Event, Tui},
    xrpl::{
        BookPair, PollCommand, PollContext, TAB_ACCOUNT, TAB_ASSETS, UnsettledSubmit,
        fetch_xrpl_toml_with_meta, start_poll_task, start_ws_task,
    },
};

/// How long quit waits for the poll task (an in-flight submit) after cancelling it.
const POLL_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// Tab labels (index mirrors `panels` Vec order)
pub(crate) const TAB_TITLES: &[&str] = &["󰖟 Overview", "󰀉 Account", "󰠿 Market", "󰒍 Assets"];
const TAB_DIVIDER: &str = " │ ";

fn tab_titles() -> impl Iterator<Item = Line<'static>> {
    TAB_TITLES.iter().enumerate().map(|(i, t)| {
        Line::from(vec![
            Span::styled(format!("{} ", i + 1), theme::dim_style()),
            Span::raw(*t),
        ])
    })
}

fn tab_bar(active_tab: usize) -> Tabs<'static> {
    Tabs::new(tab_titles())
        .select(active_tab)
        .divider(Span::styled(TAB_DIVIDER, theme::dim_style()))
        .highlight_style(Style::new().fg(theme::HIGHLIGHT_BG).bold().underlined())
        .block(Block::default())
}

/// Tab under column `x` of the tab bar (0 = its left edge), mirroring `Tabs`: one space of padding
/// on each side of a title, then the divider. Divider cells belong to no tab.
fn tab_at(x: u16) -> Option<usize> {
    let divider = Span::raw(TAB_DIVIDER).width();
    let mut start = 0;
    for (i, title) in tab_titles().enumerate() {
        let end = start + title.width() + 2;
        if (start..end).contains(&usize::from(x)) {
            return Some(i);
        }
        start = end + divider;
    }
    None
}

fn footer_line(active_tab: usize) -> Line<'static> {
    let bold = Style::new().bold();
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(27);
    let mut hint = |key: &'static str, label: &'static str| {
        spans.push(Span::styled(key, bold));
        spans.push(Span::raw(label));
        spans.push(Span::raw("  "));
    };
    hint("?", ":help");
    hint("Tab", ":next");
    hint("1-4", ":jump");
    hint("↑↓/jk", ":row");
    hint("hl/←→", ":focus");
    hint("^Z", ":suspend");
    // Tab indices: 0 Overview, 1 Account, 2 Market, 3 Assets
    match active_tab {
        0 => {
            hint("r", ":refresh");
            hint("Enter", ":dUNL");
        }
        1 => {
            hint("t", ":tx");
            hint("g", ":keygen");
            hint("f", ":filter");
            hint("r", ":refresh");
        }
        2 => hint("b", ":book"),
        3 => {
            hint("o", ":objects");
            hint("x", ":burn NFT");
        }
        _ => {}
    }
    hint("q", ":quit");
    Line::from(spans)
}

/// The form a write came from, as its action variant.
type WriteForm = std::mem::Discriminant<Action>;

pub struct App {
    config: Arc<Config>,
    /// Signing credential and Flare EVM key: kept out of the shared `config`, moved into the poll
    /// task by `run()`.
    credential: Option<crate::signing::SigningCredential>,
    flare_evm_key: Option<secrecy::SecretString>,
    /// A seed or mnemonic is configured: the wallet pane (and its composer) exists. Kept after
    /// `run()` moves the credential into the poll task, so `TxComposerOpen` can still route.
    has_wallet: bool,
    /// A form/modal is typing: skip the global keymap in `on_key_event`.
    keymap_suppressed: bool,
    tick_rate: f64,
    /// One panel per tab — index matches TAB_TITLES
    panels: Vec<Box<dyn Component>>,
    status_bar: StatusBar,
    fps: FpsCounter,
    active_tab: usize,
    splash: Box<dyn Component>,
    startup_done: bool,
    show_help: bool,
    /// Submits whose outcome is not known, until the user dismisses each. While one is shown it
    /// owns all input, so nothing can be sent before its hash was on screen.
    unsettled: Vec<UnsettledSubmit>,
    /// Which form the last write came from: a submit result carries no form of its own, and the
    /// wallet allows one write in flight.
    last_write: Option<WriteForm>,
    /// Last unsettled submit per form, until a write of that form succeeds: the form's next send
    /// must be confirmed.
    may_be_applied: HashMap<WriteForm, UnsettledSubmit>,
    /// A write held back until the user confirms it against the earlier hash. Owns all input.
    resend: Option<(Action, UnsettledSubmit)>,
    /// Last debounced send per refresh kind (slot order: see `send_debounced_poll` callers).
    last_refresh: [Option<Instant>; 6],
    should_quit: bool,
    should_suspend: bool,
    /// Tab bar and panel area as last drawn, for mouse hit-testing.
    tabs_area: Rect,
    main_area: Rect,
    last_tick_key_events: Vec<KeyEvent>,
    action_tx: mpsc::UnboundedSender<Action>,
    action_rx: mpsc::UnboundedReceiver<Action>,
    poll_tx: mpsc::UnboundedSender<PollCommand>,
    rpc_server: String,
    ws_server: String,
    watch_account: String,
    network: Network,
    custom_rpc: bool,
    custom_ws: bool,
    net_tx: watch::Sender<Network>,
    tab_tx: watch::Sender<usize>,
    needs_draw: bool,
    /// NFT ids / domains whose fetch is still running (a repeat request is dropped).
    nft_images_inflight: HashSet<String>,
    toml_inflight: HashSet<String>,
}

/// `FLARE_RPC_URL` (trimmed, non-empty) wins over the `[flare] network` preset, which itself
/// falls back to Flare mainnet: there is always an endpoint.
pub(crate) fn resolve_flare_rpc_url(flare: &FlareConfig) -> String {
    std::env::var("FLARE_RPC_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| flare.network.rpc_url().to_string())
}

fn resolve_flare_feeds() -> Vec<String> {
    if let Ok(raw) = std::env::var("FLARE_FEEDS") {
        let feeds: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        if !feeds.is_empty() {
            return feeds;
        }
    }
    if let Ok(one) = std::env::var("FLARE_FEED") {
        let t = one.trim().to_string();
        if !t.is_empty() {
            return vec![t];
        }
    }
    DEFAULT_FLARE_FEEDS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// The poll-task command an action asks for, if it is one of the actions forwarded to the task.
fn poll_command_for(action: &Action) -> Option<PollCommand> {
    Some(match action {
        Action::AccountSetSubmit(params) => PollCommand::AccountSetSubmit(params.clone()),
        Action::PaymentSubmit(params) => PollCommand::PaymentSubmit(params.clone()),
        Action::PaymentQuote(params) => PollCommand::PaymentQuote(params.clone()),
        Action::SetRegularKeySubmit(params) => PollCommand::SetRegularKeySubmit(params.clone()),
        Action::EscrowCreateSubmit(params) => PollCommand::EscrowCreateSubmit(params.clone()),
        Action::EscrowCloseSubmit(params) => PollCommand::EscrowCloseSubmit(params.clone()),
        Action::AmmDepositSubmit(params) => PollCommand::AmmDepositSubmit(params.clone()),
        Action::AmmWithdrawSubmit(params) => PollCommand::AmmWithdrawSubmit(params.clone()),
        Action::AccountDeleteSubmit(params) => PollCommand::AccountDeleteSubmit(params.clone()),
        Action::GenericTxSubmit(params) => PollCommand::GenericTx(params.clone()),
        Action::OfferCreateSubmit(params) => PollCommand::OfferCreateSubmit(params.clone()),
        Action::OfferCancelSubmit(params) => PollCommand::OfferCancelSubmit(params.clone()),
        Action::TrustSetSubmit(params) => PollCommand::TrustSetSubmit(params.clone()),
        Action::FxrpDirectMintPaymentSubmit(params) => {
            PollCommand::FxrpDirectMintPayment(params.clone())
        }
        Action::FxrpExecuteDirectMintSubmit(params) => {
            PollCommand::FxrpExecuteDirectMint(params.clone())
        }
        Action::SmartAccountInstructionSubmit(params) => {
            PollCommand::SmartAccountInstruction(params.clone())
        }
        Action::RefreshAccountEscrows => PollCommand::AccountEscrows,
        Action::RefreshAccountOffers => PollCommand::AccountOffers,
        Action::GenerateWalletKeys => PollCommand::GenerateWalletKeys,
        _ => return None,
    })
}

/// The resolved network and the RPC / WebSocket URLs to use for it (CLI, env and config
/// overrides already applied).
pub struct Endpoints {
    pub network: Network,
    pub rpc_url: String,
    pub ws_url: String,
}

impl App {
    fn set_active_tab(&mut self, tab: usize) {
        self.active_tab = tab;
        let _ = self.tab_tx.send(tab);
    }

    pub fn new(
        tick_rate: f64,
        endpoints: Endpoints,
        account: Option<String>,
        mut config: Config,
        secrets: Secrets,
        skip_mainnet_prompt: bool,
    ) -> color_eyre::Result<Self> {
        let Endpoints {
            network,
            rpc_url: rpc_server,
            ws_url: ws_server,
        } = endpoints;
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        // `run` replaces this channel with one the poll task reads.
        let (poll_tx, _) = mpsc::unbounded_channel();
        let (net_tx, _net_rx) = watch::channel(network);
        let (tab_tx, _tab_rx) = watch::channel(0usize);
        // Keep wallet UI / config network aligned with the resolved CLI/env network.
        config.xrpl.network = network;
        let credential = secrets.credential()?;
        // Derived once; the wallet pane gets only the address, never a key.
        let wallet = credential
            .as_ref()
            .map(|c| c.address().map_err(|e| e.to_string()));
        let has_wallet = wallet.is_some();
        let watch_account = account.unwrap_or_else(|| {
            // The wallet signs for its own address: history/refresh must follow it, not the
            // config default, or "Recent txs" would describe a different account.
            wallet
                .clone()
                .and_then(Result::ok)
                .unwrap_or_else(|| config.xrpl.account.clone())
        });
        let flare_display = config.flare.display;
        let custom_rpc = rpc_server != network.rpc_url();
        let custom_ws = ws_server != network.ws_url();
        let panels: Vec<Box<dyn Component>> = vec![
            Box::new(OverviewTab::new(rpc_server.clone(), network, flare_display)),
            Box::new(AccountWalletTab::new(skip_mainnet_prompt, wallet)),
            Box::new(MarketOracleTab::new(flare_display)),
            Box::new(AssetsTab::new()),
        ];
        // UA-1: guard against tab/panel index mismatch.
        debug_assert_eq!(
            TAB_TITLES.len(),
            panels.len(),
            "TAB_TITLES and panels must have same length"
        );
        Ok(Self {
            keymap_suppressed: false,
            tick_rate,
            panels,
            status_bar: StatusBar::new(
                watch_account.clone(),
                network,
                flare_display != crate::config::FlareDisplay::Off,
            ),
            fps: FpsCounter::default(),
            active_tab: 0,
            splash: Box::new(SplashScreen::new(rpc_server.clone())),
            startup_done: false,
            show_help: false,
            unsettled: Vec::new(),
            last_write: None,
            may_be_applied: HashMap::new(),
            resend: None,
            last_refresh: [None; 6],
            should_quit: false,
            should_suspend: false,
            tabs_area: Rect::default(),
            main_area: Rect::default(),
            config: Arc::new(config),
            credential,
            flare_evm_key: secrets.flare_evm_key,
            has_wallet,
            last_tick_key_events: Vec::new(),
            action_tx,
            action_rx,
            poll_tx,
            rpc_server,
            ws_server,
            watch_account,
            network,
            custom_rpc,
            custom_ws,
            net_tx,
            tab_tx,
            needs_draw: true,
            nft_images_inflight: HashSet::new(),
            toml_inflight: HashSet::new(),
        })
    }

    pub async fn run(&mut self) -> color_eyre::Result<()> {
        let mut tui = Tui::new(self.tick_rate, self.config.mouse)?;
        tui.enter()?;

        let action_tx = self.action_tx.clone();
        for panel in self.panels.iter_mut() {
            panel.register_action_handler(action_tx.clone())?;
            panel.register_config_handler(Arc::clone(&self.config))?;
            panel.init()?;
        }
        tui.start();

        let (poll_tx, poll_rx) = mpsc::unbounded_channel();
        let (poll_trigger_tx, poll_trigger_rx) = mpsc::unbounded_channel();
        self.poll_tx = poll_tx;
        let cancel = CancellationToken::new();

        let book_pair = BookPair::from_config(&self.config.xrpl);
        start_ws_task(
            self.ws_server.clone(),
            self.custom_ws,
            self.net_tx.subscribe(),
            Some(self.watch_account.clone()),
            action_tx.clone(),
            poll_trigger_tx,
            cancel.clone(),
        );
        let signing_credential = self.credential.take();
        let seed_address = signing_credential.as_ref().and_then(|c| c.address().ok());
        let flare_rpc_url = resolve_flare_rpc_url(&self.config.flare);
        let flare_feeds = resolve_flare_feeds();
        let poll_task = start_poll_task(
            PollContext {
                rpc_url: self.rpc_server.clone(),
                custom_rpc: self.custom_rpc,
                watch_address: self.watch_account.clone(),
                book_pair,
                poll_interval: Duration::from_millis(self.config.xrpl.poll_interval_ms),
                seed_address,
                signing_credential,
                network_watch: self.net_tx.subscribe(),
                tab_watch: self.tab_tx.subscribe(),
                oracles: self.config.xrpl.oracles.clone(),
                oracle_pairs: self.config.xrpl.oracle_pairs.clone(),
                flare_rpc_url: Some(flare_rpc_url),
                flare_feeds,
                flare_expected_core_vault: self.config.flare.fassets.expected_core_vault.clone(),
                flare_expected_operator: self.config.flare.smart_accounts.expected_operator.clone(),
                flare_fassets_execute: self.config.flare.fassets.execute,
                flare_network: self.config.flare.network,
                flare_display: self.config.flare.display,
                flare_evm_key_env: self.config.flare.fassets.evm_key_env.clone(),
                flare_evm_key: self.flare_evm_key.take(),
                flare_wallet_address: self.config.flare.wallet.address.clone(),
                submit_lock: Arc::new(tokio::sync::Mutex::new(())),
            },
            poll_rx,
            poll_trigger_rx,
            action_tx.clone(),
            cancel.clone(),
        );
        // The Oracle panel is the XRPL on-chain oracle table; without both lists nothing is ever
        // fetched, so say so instead of spinning forever.
        if (self.config.xrpl.oracles.is_empty() || self.config.xrpl.oracle_pairs.is_empty())
            && action_tx.send(Action::XrplOracleNotConfigured).is_err()
        {
            warn!("action channel closed (oracle not configured)");
        }
        loop {
            let mut next_event = None;
            let mut next_action = None;
            let mut closed = false;
            tokio::select! {
                event = tui.next_event() => match event {
                    Some(ev) => next_event = Some(ev),
                    None => closed = true,
                },
                action = self.action_rx.recv() => match action {
                    Some(act) => next_action = Some(act),
                    None => closed = true,
                },
            }
            if closed {
                self.should_quit = true;
            } else if let Some(event) = next_event {
                self.route_event(&event)?;
                self.drain_and_dispatch_actions(Some(&mut tui))?;
            } else if let Some(action) = next_action {
                self.dispatch_action(&action, Some(&mut tui))?;
                self.drain_and_dispatch_actions(Some(&mut tui))?;
            }
            if self.needs_draw && !self.should_suspend && !self.should_quit {
                self.draw_frame(&mut tui)?;
            }
            if self.should_quit {
                cancel.cancel();
                tui.stop()?;
                break;
            }
            if self.should_suspend {
                tui.suspend()?;
                action_tx.send(Action::Resume)?;
                action_tx.send(Action::ClearScreen)?;
                tui.resume()?;
            }
        }
        tui.exit()?;
        // The poll loop aborts a scheduled poll on `cancel` but checks it only between commands:
        // let an in-flight command (e.g. a submit) finish, bounded so a hung RPC cannot block quitting.
        let _ = tokio::time::timeout(POLL_SHUTDOWN_GRACE, poll_task).await;
        Ok(())
    }

    /// Keys and paste belong to the visible tab only: a hidden tab must not open modals,
    /// move selections or fire fetches from input the user typed elsewhere.
    fn route_event(&mut self, event: &Event) -> color_eyre::Result<()> {
        let action_tx = self.action_tx.clone();
        if !self.unsettled.is_empty() || self.resend.is_some() {
            match event {
                Event::Key(key) => match key.code {
                    KeyCode::Esc => {
                        if self.unsettled.pop().is_none() && self.resend.take().is_some() {
                            // The wallet waits for a result of the write it queued.
                            action_tx.send(Action::SubmitErr {
                                label: "Resend",
                                msg: "cancelled, nothing was sent".into(),
                            })?;
                        }
                        self.needs_draw = true;
                    }
                    KeyCode::Char('y') if key.modifiers.is_empty() && self.unsettled.is_empty() => {
                        if let Some((action, _)) = self.resend.take() {
                            self.last_write = Some(std::mem::discriminant(&action));
                            action_tx.send(action)?;
                        }
                    }
                    KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        action_tx.send(Action::Quit)?;
                    }
                    _ => {}
                },
                Event::Tick => action_tx.send(Action::Tick)?,
                Event::Resize(x, y) => action_tx.send(Action::Resize(*x, *y))?,
                _ => {}
            }
            return Ok(());
        }
        match event {
            Event::Tick => action_tx.send(Action::Tick)?,
            Event::Resize(x, y) => action_tx.send(Action::Resize(*x, *y))?,
            Event::Key(key) => self.on_key_event(*key)?,
            Event::Mouse(mouse) => return self.on_mouse_event(*mouse),
            _ => {}
        }
        // The help overlay owns the keyboard while open.
        if self.show_help {
            return Ok(());
        }
        if let Some(panel) = self.panels.get_mut(self.active_tab)
            && let Some(action) = panel.on_event(Some(event))?
        {
            if is_write_submit(&action) {
                let form = std::mem::discriminant(&action);
                if let Some(earlier) = self.may_be_applied.get(&form) {
                    self.resend = Some((action, earlier.clone()));
                    self.needs_draw = true;
                    return Ok(());
                }
                self.last_write = Some(form);
            }
            action_tx.send(action)?;
        }
        Ok(())
    }

    /// The mouse only emits nav / selection actions. The help overlay ignores it; while a modal or
    /// form owns input a click only reaches it as `SelectAt` (row or list pick inside it), so a
    /// click can neither confirm a write, dismiss a confirmation, nor switch tab or panel.
    fn on_mouse_event(&mut self, mouse: MouseEvent) -> color_eyre::Result<()> {
        if self.show_help {
            return Ok(());
        }
        let (column, row) = (mouse.column, mouse.row);
        let at = Position::new(column, row);
        if self.keymap_suppressed {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) && self.main_area.contains(at)
            {
                self.action_tx.send(Action::SelectAt(column, row))?;
            }
            return Ok(());
        }
        if self.tabs_area.contains(at) {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(tab) = tab_at(column - self.tabs_area.x)
            {
                self.action_tx.send(Action::TabJump(tab))?;
            }
            return Ok(());
        }
        if !self.main_area.contains(at) {
            return Ok(());
        }
        let then = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => Action::SelectAt(column, row),
            MouseEventKind::ScrollDown => Action::SelectNext,
            MouseEventKind::ScrollUp => Action::SelectPrev,
            _ => return Ok(()),
        };
        self.action_tx.send(Action::FocusAt(column, row))?;
        self.action_tx.send(then)?;
        Ok(())
    }

    fn on_key_event(&mut self, key: KeyEvent) -> color_eyre::Result<()> {
        let action_tx = self.action_tx.clone();
        if self.keymap_suppressed {
            // Modal/form has key priority (ratatui modal routing): bare `q` must
            // reach the focused composer (DangerConfirm / payment fields), not quit.
            // Force-quit remains available via Ctrl-C / Ctrl-D.
            match key.code {
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    action_tx.send(Action::Quit)?;
                }
                _ => {}
            }
            return Ok(());
        }

        // The help overlay owns the keyboard while open (Tab included).
        if self.show_help {
            if key.code == KeyCode::Esc || key.code == KeyCode::Char('?') {
                action_tx.send(Action::Help)?;
            }
            return Ok(());
        }

        // Tab / BackTab handled directly (not through config keybindings)
        match key.code {
            KeyCode::Tab => {
                action_tx.send(Action::TabNext)?;
                return Ok(());
            }
            KeyCode::BackTab => {
                action_tx.send(Action::TabPrev)?;
                return Ok(());
            }
            _ => {}
        }

        if let KeyCode::Char(c) = key.code
            && let Some(d) = c.to_digit(10)
            && d >= 1
            && (d as usize) <= TAB_TITLES.len()
        {
            action_tx.send(Action::TabJump(d as usize - 1))?;
            return Ok(());
        }
        // Assets tab: `x` starts NFTokenBurn for the selected NFT (NftTab answers with TxComposerOpen).
        if self.active_tab == TAB_ASSETS
            && key.code == KeyCode::Char('x')
            && key.modifiers.is_empty()
        {
            action_tx.send(Action::NftBurnStart)?;
            return Ok(());
        }

        let keymap = &self.config.keybindings.0;
        match keymap.get(&vec![key]) {
            Some(action) => {
                info!("Got action: {action:?}");
                action_tx.send(action.clone())?;
            }
            _ => {
                self.last_tick_key_events.push(key);
                if let Some(action) = keymap.get(&self.last_tick_key_events) {
                    info!("Got action: {action:?}");
                    action_tx.send(action.clone())?;
                    // A matched sequence is consumed: otherwise the stale prefix would make
                    // the same sequence fail to fire again until the next Tick clears it.
                    self.last_tick_key_events.clear();
                }
            }
        }
        Ok(())
    }

    /// Send a poll command, logging a warning when the channel is closed.
    fn send_poll(&self, command: PollCommand) {
        if let Err(err) = self.poll_tx.send(command) {
            warn!(?err, "poll command channel closed");
        }
    }

    /// Send a poll command only if at least 500 ms have passed since the last one.
    fn send_debounced_poll(&mut self, slot: usize, cmd: PollCommand) {
        const MIN: Duration = Duration::from_millis(500);
        let now = Instant::now();
        let last = &mut self.last_refresh[slot];
        if last.is_none_or(|t| now - t >= MIN) {
            *last = Some(now);
            self.send_poll(cmd);
        }
    }

    fn dispatch_action(
        &mut self,
        action: &Action,
        tui: Option<&mut Tui>,
    ) -> color_eyre::Result<()> {
        if !matches!(action, Action::Tick | Action::NftImageLoaded { .. }) {
            debug!("{action:?}");
        }
        self.mark_dirty(action);
        self.handle_action(action, tui)?;
        self.fan_out(action)?;
        Ok(())
    }

    fn drain_and_dispatch_actions(&mut self, mut tui: Option<&mut Tui>) -> color_eyre::Result<()> {
        while let Ok(action) = self.action_rx.try_recv() {
            self.dispatch_action(&action, tui.as_deref_mut())?;
        }
        Ok(())
    }

    /// Dirty policy: keys/resize/data/UI => always; Tick => splash only here; FPS label refresh
    /// marks dirty after fps.note_tick. `run()` draws once per loop iteration when dirty
    /// (`draw_frame`), coalescing queued actions. The FPS frame counter is fed directly by
    /// `draw_frame`.
    fn mark_dirty(&mut self, action: &Action) {
        match action {
            Action::Tick => {
                self.last_tick_key_events.drain(..);
                if !self.startup_done {
                    self.needs_draw = true;
                }
            }
            _ => {
                self.needs_draw = true;
            }
        }
    }

    /// App-level effects of one action: quit/suspend, tab and network switches, background fetches,
    /// poll commands. Panels see every action afterwards, in [`App::fan_out`].
    fn handle_action(&mut self, action: &Action, tui: Option<&mut Tui>) -> color_eyre::Result<()> {
        match action {
            Action::Tick => {}
            Action::Quit => self.should_quit = true,
            Action::Suspend => self.should_suspend = true,
            Action::Resume => self.should_suspend = false,
            Action::ClearScreen => {
                if let Some(tui) = tui {
                    tui.terminal.clear()?;
                }
            }
            Action::Resize(w, h) => {
                if let Some(tui) = tui {
                    self.on_resize(tui, *w, *h)?;
                }
            }
            Action::TabNext => self.set_active_tab((self.active_tab + 1) % TAB_TITLES.len()),
            Action::TabPrev => {
                self.set_active_tab((self.active_tab + TAB_TITLES.len() - 1) % TAB_TITLES.len());
            }
            Action::TabJump(i) if *i < TAB_TITLES.len() => self.set_active_tab(*i),
            Action::NetworkChange(net) => {
                self.network = *net;
                if let Err(err) = self.net_tx.send(*net) {
                    warn!(?err, "network watch channel closed");
                }
            }
            Action::NetworkSwitchCycle => {
                let next = self.network.next_network();
                if self.action_tx.send(Action::NetworkChange(next)).is_err() {
                    warn!("action channel closed (network switch)");
                }
            }
            Action::NftImageRequest { nft_id, uri } => self.request_nft_image(nft_id, uri),
            Action::RequestXrplToml {
                domain,
                expected_pubkey,
            } => self.request_xrpl_toml(domain, expected_pubkey),
            Action::XrplTomlFetched { domain, .. } => {
                self.toml_inflight.remove(domain);
            }
            Action::NftImageLoaded { nft_id, .. } | Action::NftImageError { nft_id, .. } => {
                self.nft_images_inflight.remove(nft_id);
            }
            Action::RefreshAccount
            | Action::RefreshBook
            | Action::RefreshNfts
            | Action::RefreshLines
            | Action::RefreshTxHistory
            | Action::RefreshLedgerObjects => {
                let (slot, cmd) = match action {
                    Action::RefreshAccount => (0, PollCommand::Account),
                    Action::RefreshBook => (1, PollCommand::Book),
                    Action::RefreshNfts => (2, PollCommand::Nfts),
                    Action::RefreshLines => (3, PollCommand::Lines),
                    Action::RefreshTxHistory => (4, PollCommand::TxHistory),
                    _ => (5, PollCommand::LedgerObjects),
                };
                self.send_debounced_poll(slot, cmd);
            }
            Action::RefreshTxHistoryMore(marker) => {
                self.send_poll(PollCommand::TxHistoryMore(marker.clone()));
            }
            Action::SetKeymapSuppression(on) => {
                self.keymap_suppressed = *on;
            }
            Action::TxComposerOpen { .. } => {
                // Only the signing wallet answers it (--watch has none): never jump to
                // an Account tab that would show no composer.
                if self.has_wallet {
                    self.set_active_tab(TAB_ACCOUNT);
                }
            }
            Action::XrplServerInfo(_) => self.startup_done = true,
            // Unreachable RPC: leave the splash so the error UI is visible. These are typed
            // actions, not string-prefix matching on XrplError.
            Action::XrplServerInfoError(_) | Action::XrplRpcInitError(_) => {
                self.startup_done = true;
            }
            Action::Help => self.show_help = !self.show_help,
            Action::SubmitUnsettled(unsettled) => {
                self.unsettled.push(unsettled.clone());
                if let Some(form) = self.last_write {
                    self.may_be_applied.insert(form, unsettled.clone());
                }
            }
            _ if is_submit_success(action) => {
                if let Some(form) = self.last_write {
                    self.may_be_applied.remove(&form);
                }
            }
            _ => {
                if let Some(command) = poll_command_for(action) {
                    self.send_poll(command);
                }
            }
        }
        Ok(())
    }

    /// Fetch an NFT image in the background; a request already in flight is ignored.
    fn request_nft_image(&mut self, nft_id: &str, uri: &str) {
        if self.nft_images_inflight.insert(nft_id.to_string()) {
            let action_tx = self.action_tx.clone();
            let nft_id = nft_id.to_string();
            let uri = uri.to_string();
            tokio::spawn(async move {
                match crate::xrpl::fetch_nft_image(&uri).await {
                    Ok(image) => {
                        if let Err(err) = action_tx.send(Action::NftImageLoaded {
                            nft_id,
                            bytes: Arc::new(image.bytes),
                        }) {
                            warn!(?err, "action channel closed (nft image)");
                        }
                    }
                    Err(err) => {
                        let _ = action_tx.send(Action::NftImageError {
                            nft_id,
                            message: err.to_string(),
                        });
                    }
                }
            });
        }
    }

    /// Fetch a validator's xrp-ledger.toml in the background; a request already in flight is ignored.
    fn request_xrpl_toml(&mut self, domain: &str, expected_pubkey: &str) {
        if self.toml_inflight.insert(domain.to_string()) {
            let domain = domain.to_string();
            let expected_pubkey = expected_pubkey.to_string();
            let action_tx = self.action_tx.clone();
            tokio::spawn(async move {
                let fetched =
                    fetch_xrpl_toml_with_meta(&domain, &expected_pubkey, Duration::from_secs(10))
                        .await;
                if action_tx
                    .send(Action::XrplTomlFetched {
                        domain,
                        status: fetched.status,
                        content_type: fetched.content_type,
                        raw: fetched.raw,
                        result: fetched.result,
                    })
                    .is_err()
                {
                    warn!("action channel closed (xrpl toml fetch)");
                }
            });
        }
    }

    /// Hand the action to the panels, the status bar and the splash.
    fn fan_out(&mut self, action: &Action) -> color_eyre::Result<()> {
        // Nav/selection/overlay actions belong to the visible tab; data and results fan out.
        let targets = if matches!(
            action,
            Action::FocusNext
                | Action::FocusPrev
                | Action::SelectNext
                | Action::SelectPrev
                | Action::FocusAt(..)
                | Action::SelectAt(..)
                | Action::TxDetailToggle
                | Action::NftBurnStart
        ) {
            self.active_tab..self.active_tab + 1
        } else {
            0..self.panels.len()
        };
        for panel in &mut self.panels[targets] {
            if let Some(a) = panel.update(action)? {
                self.action_tx.send(a)?;
            }
        }
        if let Some(a) = self.status_bar.update(action)? {
            self.action_tx.send(a)?;
        }
        // FPS tick-rate label: dirty at most once/sec when the text changes.
        if matches!(action, Action::Tick) && self.fps.note_tick() {
            self.needs_draw = true;
        }
        if !self.startup_done {
            self.splash.update(action)?;
        }
        Ok(())
    }

    fn on_resize(&mut self, tui: &mut Tui, w: u16, h: u16) -> color_eyre::Result<()> {
        tui.terminal.resize(Rect::new(0, 0, w, h))?;
        self.draw_frame(tui)?;
        Ok(())
    }

    /// Draw once and clear the dirty flag; the FPS label counts real draws only.
    fn draw_frame(&mut self, tui: &mut Tui) -> color_eyre::Result<()> {
        self.render(tui)?;
        self.needs_draw = false;
        self.fps.note_frame();
        Ok(())
    }

    fn render(&mut self, tui: &mut Tui) -> color_eyre::Result<()> {
        tui.terminal.draw(|frame| self.draw(frame))?;
        Ok(())
    }

    fn draw(&mut self, frame: &mut Frame) {
        if !self.startup_done {
            if let Err(err) = self.splash.draw(frame, frame.area()) {
                error!(?err, "failed to draw splash");
            }
            return;
        }

        let [tabs_area, main_area, hints_area, status_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        self.tabs_area = tabs_area;
        self.main_area = main_area;

        frame.render_widget(tab_bar(self.active_tab), tabs_area);

        let hints = footer_line(self.active_tab);
        frame.render_widget(Paragraph::new(hints).style(theme::dim_style()), hints_area);

        if let Some(panel) = self.panels.get_mut(self.active_tab)
            && let Err(err) = panel.draw(frame, main_area)
        {
            error!(?err, "failed to draw panel");
        }

        // "{ticks}/sec, {fps} FPS" is ~24 columns; clamp for narrow terminals
        let fps_w = main_area.width.min(28);
        let fps_area = Rect::new(
            main_area.right().saturating_sub(fps_w),
            main_area.top(),
            fps_w,
            1,
        );
        self.fps.draw(frame, fps_area);

        if let Err(err) = self.status_bar.draw(frame, status_area) {
            error!(?err, "failed to draw status");
        }

        if self.show_help {
            draw_help(frame, frame.area());
        }
        if let Some(unsettled) = self.unsettled.last() {
            draw_unsettled(frame, unsettled);
        } else if let Some((_, earlier)) = &self.resend {
            draw_resend(frame, earlier);
        }
    }
}

/// Notice for a submit whose outcome is not known.
fn draw_unsettled(frame: &mut Frame, unsettled: &UnsettledSubmit) {
    let rest = vec![
        Line::from("The transaction may still be applied. Check this hash before resending.")
            .style(theme::warning_style()),
        Line::from(unsettled.cause.as_str()).style(theme::dim_style()),
        Line::from("Esc dismiss").style(theme::secondary_style()),
    ];
    draw_hash_notice(frame, "Submit outcome not settled", &unsettled.hash, rest);
}

/// Question before a form whose last submit is not settled sends again.
fn draw_resend(frame: &mut Frame, earlier: &UnsettledSubmit) {
    let rest = vec![
        Line::from("This earlier transaction may already have been applied.")
            .style(theme::warning_style()),
        Line::from("Check its hash first: sending again can apply it twice.")
            .style(theme::warning_style()),
        Line::from("y send again   Esc cancel").style(theme::secondary_style()),
    ];
    draw_hash_notice(frame, "Send again?", &earlier.hash, rest);
}

/// Popup over the whole screen. The hash comes first so that a small terminal cuts the rest.
fn draw_hash_notice(frame: &mut Frame, title: &str, hash: &str, rest: Vec<Line>) {
    let area = frame.area();
    let mut lines = vec![Line::from(hash).style(theme::accent_style().bold())];
    lines.extend(rest);
    let body = Paragraph::new(lines).wrap(Wrap { trim: true });
    let width = area.width.min(84);
    let rows = body.line_count(width.saturating_sub(2));
    let height = u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(body.block(theme::panel_block(title, true)), popup);
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::{config::Config, network::Network};

    /// Builds the app from the embedded default config only: holds the env lock and points
    /// XDG at an empty dir so parallel env-mutating tests and a developer's real
    /// `config.toml` cannot leak in.
    async fn test_app() -> color_eyre::Result<App> {
        test_app_seeded(None).await
    }

    async fn test_app_seeded(seed: Option<&str>) -> color_eyre::Result<App> {
        use crate::config::DEFAULT_FLARE_EVM_KEY_ENV;
        use crate::signing::{MNEMONIC_ENV, SEED_ENV};
        use crate::test_support::{TestEnvGuard, env_lock_async};
        let config = {
            let _lock = env_lock_async().await;
            // `Config::new` consumes secret env vars: guard them so the caller's env survives.
            let removed = [
                "LAZYXRP_CONFIG",
                "LAZYXRP_DATA",
                "XRPL_NETWORK",
                "XRPL_RPC_SERVER",
                "XRPL_WS_SERVER",
                SEED_ENV,
                MNEMONIC_ENV,
                DEFAULT_FLARE_EVM_KEY_ENV,
            ];
            let env = TestEnvGuard::new(&[removed.as_slice(), &["XDG_CONFIG_HOME"]].concat());
            for key in removed {
                env.remove(key);
            }
            env.set(
                "XDG_CONFIG_HOME",
                std::env::temp_dir()
                    .join(format!("lazyxrp-app-test-{}", std::process::id()))
                    .to_str()
                    .expect("temp xdg path"),
            );
            let mut config = Config::new()?;
            // Drop whatever the environment supplied; the test's own seed is the only secret.
            drop(config.take_secrets());
            config
        };
        let secrets = Secrets {
            seed: seed.map(|s| secrecy::SecretString::from(s.to_string())),
            ..Secrets::default()
        };
        App::new(
            4.0,
            Endpoints {
                network: Network::Mainnet,
                rpc_url: "https://xrplcluster.com".into(),
                ws_url: "wss://xrplcluster.com".into(),
            },
            Some("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh".into()),
            config,
            secrets,
            false,
        )
    }

    /// `q` quits; while the keymap is suppressed (text entry) only Ctrl+C does.
    ///
    /// TC-061: the `q` key (via the keymap) quits.
    ///
    /// Form/modal typing must not treat bare `q` as quit (modal key priority).
    #[tokio::test]
    async fn quit_keys() -> color_eyre::Result<()> {
        // q key quits
        let mut app = test_app().await?;
        assert!(!app.should_quit);
        app.on_key_event(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty()))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(app.should_quit);

        // keymap suppressed ignores bare q but allows ctrl c
        let mut app = test_app().await?;
        app.keymap_suppressed = true;

        app.on_key_event(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::empty()))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(!app.should_quit);

        app.on_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(app.should_quit);
        Ok(())
    }

    /// TC-062-063: `r`/`b` send one PollCommand; a second press inside the 500 ms debounce
    /// window enqueues nothing.
    #[tokio::test]
    async fn refresh_keys_send_poll_commands_debounced() -> color_eyre::Result<()> {
        for (key, expected) in [('r', PollCommand::Account), ('b', PollCommand::Book)] {
            let mut app = test_app().await?;
            let (poll_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.poll_tx = poll_tx;
            for _ in 0..2 {
                app.on_key_event(KeyEvent::new(KeyCode::Char(key), KeyModifiers::empty()))?;
                app.drain_and_dispatch_actions(None)?;
            }
            assert_eq!(rx.try_recv().expect("first press enqueues"), expected);
            assert!(rx.try_recv().is_err(), "second press must be debounced");
        }
        Ok(())
    }

    /// TC-064: TabNext / TabPrev wrap around all panels
    #[tokio::test]
    async fn tab_next_and_prev_cycle_all_panels() -> color_eyre::Result<()> {
        let mut app = test_app().await?;
        assert_eq!(app.active_tab, 0);
        for i in 1..=TAB_TITLES.len() {
            app.action_tx.send(Action::TabNext)?;
            app.drain_and_dispatch_actions(None)?;
            assert_eq!(app.active_tab, i % TAB_TITLES.len());
        }
        assert_eq!(app.active_tab, 0);
        app.action_tx.send(Action::TabPrev)?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, TAB_TITLES.len() - 1);
        app.action_tx.send(Action::TabPrev)?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, TAB_TITLES.len() - 2);
        Ok(())
    }

    /// TC-065 (help overlay visibility is driven by `show_help` + `Action::Help`);
    /// `?` opens and Esc closes via the config keymap.
    #[tokio::test]
    async fn help_overlay_opens_and_closes_via_keys_and_actions() -> color_eyre::Result<()> {
        let mut app = test_app().await?;
        assert!(!app.show_help);
        app.action_tx.send(Action::Help)?;
        app.drain_and_dispatch_actions(None)?;
        assert!(app.show_help);
        app.action_tx.send(Action::Help)?;
        app.drain_and_dispatch_actions(None)?;
        assert!(!app.show_help);

        // `?` opens via keybinding; Esc closes when help is shown.
        let q = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::empty());
        app.on_key_event(q)?;
        app.drain_and_dispatch_actions(None)?;
        assert!(app.show_help);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
        app.on_key_event(esc)?;
        app.drain_and_dispatch_actions(None)?;
        assert!(!app.show_help);

        // Tab does not switch tabs behind the open overlay.
        app.on_key_event(q)?;
        app.drain_and_dispatch_actions(None)?;
        let tab = app.active_tab;
        app.on_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()))?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, tab);
        Ok(())
    }

    /// TC-115: NetworkSwitchCycle advances to the next network via net_tx.
    #[tokio::test]
    async fn network_switch_cycle_sends_next_network() -> color_eyre::Result<()> {
        let mut app = test_app().await?;
        let net_rx = app.net_tx.subscribe();
        app.action_tx.send(Action::NetworkSwitchCycle)?;
        app.drain_and_dispatch_actions(None)?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(*net_rx.borrow(), Network::Testnet);
        assert_eq!(app.network, Network::Testnet);
        assert_eq!(app.status_bar.network_badge, format!(" {} ", "TESTNET"));
        app.action_tx.send(Action::NetworkSwitchCycle)?;
        app.drain_and_dispatch_actions(None)?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(*net_rx.borrow(), Network::Devnet);
        assert_eq!(app.network, Network::Devnet);
        Ok(())
    }

    /// TC-256: Assets tab `x` starts an NFTokenBurn for the selected NFT — the NFT tab answers
    /// with `TxComposerOpen` and the app jumps to the Account tab (signing credential only);
    /// other tabs ignore `x`, and an empty NFT list opens nothing.
    #[tokio::test]
    async fn x_on_assets_tab_opens_burn_composer_for_selected_nft() -> color_eyre::Result<()> {
        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty());
        let nft = crate::xrpl::NftRow {
            nft_id: "000B013A95F14B0044F78A264E41713C64B5F89242540EE208C3098E00000D65".into(),
            taxon: 0,
            serial: 1,
            transfer_fee: 0,
            uri: String::new(),
            is_mutable: false,
            raw_json: Default::default(),
        };

        let mut app = test_app_seeded(Some(crate::test_support::TEST_SEED)).await?;
        app.action_tx
            .send(Action::XrplAccountNfts(vec![nft.clone()]))?;
        app.drain_and_dispatch_actions(None)?;

        app.active_tab = 2;
        app.on_key_event(x)?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, 2, "x is an Assets-tab key");

        app.active_tab = TAB_ASSETS;
        app.on_key_event(x)?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, TAB_ACCOUNT);

        let mut empty = test_app_seeded(Some(crate::test_support::TEST_SEED)).await?;
        empty.active_tab = TAB_ASSETS;
        empty.on_key_event(x)?;
        empty.drain_and_dispatch_actions(None)?;
        assert_eq!(
            empty.active_tab, TAB_ASSETS,
            "no NFT selected → nothing opens"
        );
        Ok(())
    }

    /// Funded wallet + seed, handlers registered the way `run()` does, then Overview active.
    async fn seeded_app() -> color_eyre::Result<App> {
        let mut app = test_app_seeded(Some(crate::test_support::TEST_SEED)).await?;
        let tx = app.action_tx.clone();
        for panel in app.panels.iter_mut() {
            panel.register_action_handler(tx.clone())?;
            panel.register_config_handler(Arc::clone(&app.config))?;
        }
        app.action_tx.send(Action::XrplWalletOverview(Some(
            crate::xrpl::AccountSummary {
                account: "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh".into(),
                balance_xrp: "100".into(),
                balance_drops: 100_000_000,
                sequence: 1,
                owner_count: 0,
                flags: 0,
                regular_key: None,
                domain_hex: None,
            },
        )))?;
        app.drain_and_dispatch_actions(None)?;
        Ok(app)
    }

    fn press(app: &mut App, c: char) -> color_eyre::Result<()> {
        app.route_event(&Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::empty(),
        )))?;
        app.drain_and_dispatch_actions(None)
    }

    /// Keys belong to the visible tab: `t` on Overview must not open the (invisible) wallet
    /// composer or suppress the global keymap; on the Account tab it does.
    ///
    /// TC-360
    #[tokio::test]
    async fn overview_t_key_does_not_open_hidden_composer() -> color_eyre::Result<()> {
        let mut app = seeded_app().await?;
        assert_eq!(app.active_tab, 0);
        press(&mut app, 't')?;
        assert!(
            !app.keymap_suppressed,
            "hidden composer must not capture keys"
        );
        let account_tab = crate::test_support::render_to_string(120, 40, |f| {
            app.panels[TAB_ACCOUNT].draw(f, f.area()).unwrap();
        });
        assert!(!account_tab.contains("Choose action"), "{account_tab}");
        press(&mut app, 'q')?;
        assert!(
            app.should_quit,
            "keymap must still work after `t` on Overview"
        );

        let mut app = seeded_app().await?;
        app.active_tab = TAB_ACCOUNT;
        press(&mut app, 't')?;
        assert!(app.keymap_suppressed, "composer opens on the Account tab");
        Ok(())
    }

    const HASH: &str = "DC71B939905587CDF8410B02ACA9CC5E2BED966CC46C2D524EA08B62E2437A7D";
    const DEST: &str = "rPT1Sjq2YGrBMTttX4GZHjKu9dyfzbpAYe";

    /// Route `event` and return what it queued, without handing it on.
    fn queued_by(app: &mut App, event: Event) -> Vec<Action> {
        app.route_event(&event).unwrap();
        std::iter::from_fn(|| app.action_rx.try_recv().ok()).collect()
    }

    fn key_code(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::empty()))
    }

    fn char_key(c: char) -> Event {
        key_code(KeyCode::Char(c))
    }

    fn route(app: &mut App, event: Event) {
        app.route_event(&event).unwrap();
        app.drain_and_dispatch_actions(None).unwrap();
    }

    /// The two actions the poll task sends for one unsettled submit, in its order.
    fn unsettled_result(app: &mut App, label: &'static str) {
        let unsettled = UnsettledSubmit::new(
            HASH.into(),
            "submit failed: tecPATH_DRY Path could not send partial amount.",
        );
        let msg = format!("submit: {unsettled}");
        for action in [
            Action::SubmitUnsettled(unsettled),
            Action::SubmitErr { label, msg },
        ] {
            app.action_tx.send(action).unwrap();
        }
        app.drain_and_dispatch_actions(None).unwrap();
    }

    fn screen(app: &mut App) -> String {
        crate::test_support::render_to_string(80, 24, |f| app.draw(f))
    }

    /// While the notice is up: the whole hash is on screen and no input queues or changes
    /// anything. Esc dismisses it and uncovers `form`.
    fn assert_notice_owns_input_until_esc(app: &mut App, form: &[&str]) {
        // A later failure (network error, validation) must not replace the hash.
        for _ in 0..500 {
            app.action_tx.send(Action::Tick).unwrap();
        }
        app.action_tx
            .send(Action::SubmitErr {
                label: "AMM",
                msg: "later failure".into(),
            })
            .unwrap();
        app.drain_and_dispatch_actions(None).unwrap();
        for event in [
            char_key('s'),
            Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            key_code(KeyCode::Enter),
            key_code(KeyCode::Tab),
            char_key('q'),
            char_key('?'),
            Event::Paste("9".into()),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 3,
                row: 0,
                modifiers: KeyModifiers::empty(),
            }),
        ] {
            let what = format!("{event:?}");
            assert_eq!(queued_by(app, event), [], "{what}");
        }
        let out = screen(app);
        for text in [HASH, "before resending", "tecPATH_DRY", "Esc dismiss"] {
            assert!(out.contains(text), "{text} missing:\n{out}");
        }
        assert_eq!(queued_by(app, key_code(KeyCode::Esc)), []);
        let out = screen(app);
        assert!(!out.contains("Esc dismiss"), "{out}");
        for text in form {
            assert!(out.contains(text), "{text} hidden:\n{out}");
        }
    }

    /// The first send after an unsettled one queues nothing: it repeats the hash and waits for
    /// `y`. Esc cancels it and leaves the form usable, and the next send asks again. Returns what
    /// `y` queued; `send` is the key that sends the form.
    fn confirmed_resend(app: &mut App, send: KeyCode) -> Vec<Action> {
        let asks = |app: &mut App| {
            assert_eq!(queued_by(app, key_code(send)), [], "sent without asking");
            let out = screen(app);
            for text in [HASH, "may already have been applied", "y send again"] {
                assert!(out.contains(text), "{text} missing:\n{out}");
            }
        };
        asks(app);
        for event in [
            key_code(send),
            char_key('s'),
            key_code(KeyCode::Enter),
            Event::Paste("y".into()),
            Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
        ] {
            let what = format!("{event:?}");
            assert_eq!(queued_by(app, event), [], "{what}");
        }
        route(app, key_code(KeyCode::Esc));
        let out = screen(app);
        assert!(!out.contains("y send again"), "{out}");
        asks(app);
        queued_by(app, char_key('y'))
    }

    /// TC-384: once an unsettled submit is followed by a success of the same form, that form sends
    /// without asking again; another form was never held.
    #[tokio::test]
    async fn resend_confirmation_ends_with_a_success() -> color_eyre::Result<()> {
        let mut app = seeded_app().await?;
        app.startup_done = true;
        app.active_tab = TAB_ACCOUNT;
        let fill = |app: &mut App| {
            for c in ['1', 'e'] {
                route(app, char_key(c));
            }
            for text in [DEST, "5"] {
                route(app, Event::Paste(text.into()));
                route(app, key_code(KeyCode::Enter));
            }
            route(app, key_code(KeyCode::Esc));
        };
        let is_payment = |a: &[Action]| matches!(a, [Action::PaymentSubmit(_)]);
        route(&mut app, char_key('t'));
        fill(&mut app);
        assert!(is_payment(&queued_by(&mut app, char_key('s'))));
        unsettled_result(&mut app, "Payment");
        route(&mut app, key_code(KeyCode::Esc));

        // Another form is not held.
        route(&mut app, key_code(KeyCode::Esc));
        route(&mut app, char_key('8'));
        app.action_tx.send(Action::XrplAccountOffers(vec![
            crate::xrpl::AccountOfferRow {
                seq: 4242,
                taker_gets: "1 XRP".into(),
                taker_pays: "2 USD".into(),
            },
        ]))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(matches!(
            &queued_by(&mut app, char_key('s'))[..],
            [Action::OfferCancelSubmit(_)]
        ));
        app.action_tx.send(Action::SubmitErr {
            label: "OfferCancel",
            msg: "refused".into(),
        })?;
        app.drain_and_dispatch_actions(None)?;

        // The Payment form, reopened and refilled, still is.
        route(&mut app, key_code(KeyCode::Esc));
        fill(&mut app);
        assert!(is_payment(&confirmed_resend(&mut app, KeyCode::Char('s'))));
        app.action_tx.send(Action::PaymentSubmitOk("ABC".into()))?;
        app.drain_and_dispatch_actions(None)?;
        route(&mut app, char_key('t'));
        fill(&mut app);
        assert!(is_payment(&queued_by(&mut app, char_key('s'))));
        Ok(())
    }

    /// TC-383: an unsettled submit owns the screen and all input at 80x24 until Esc, for a form
    /// that stays open behind it (IOU Payment, OfferCancel, AccountDelete); then every field is
    /// visible again, sending the form again needs a confirmation (TC-384), and a new form opens
    /// uncovered.
    #[tokio::test]
    async fn unsettled_submit_blocks_input_until_dismissed() -> color_eyre::Result<()> {
        // IOU Payment
        let mut app = seeded_app().await?;
        app.startup_done = true;
        app.active_tab = TAB_ACCOUNT;
        for c in ['t', '1', 'i', 'e'] {
            route(&mut app, char_key(c));
        }
        for text in [DEST, "USD", DEST, "5"] {
            route(&mut app, Event::Paste(text.into()));
            route(&mut app, key_code(KeyCode::Enter));
        }
        route(&mut app, key_code(KeyCode::Esc));
        let is_payment = |a: &[Action]| matches!(a, [Action::PaymentSubmit(_)]);
        assert!(is_payment(&queued_by(&mut app, char_key('s'))));
        unsettled_result(&mut app, "Payment");
        assert_notice_owns_input_until_esc(
            &mut app,
            &["Destination", "Currency", "Issuer", "Amount", "Send max"],
        );
        assert!(is_payment(&confirmed_resend(&mut app, KeyCode::Char('s'))));

        // OfferCancel
        let mut app = seeded_app().await?;
        app.startup_done = true;
        app.active_tab = TAB_ACCOUNT;
        for c in ['t', '8'] {
            route(&mut app, char_key(c));
        }
        app.action_tx.send(Action::XrplAccountOffers(vec![
            crate::xrpl::AccountOfferRow {
                seq: 4242,
                taker_gets: "1 XRP".into(),
                taker_pays: "2 USD".into(),
            },
        ]))?;
        app.drain_and_dispatch_actions(None)?;
        let is_cancel = |a: &[Action]| matches!(a, [Action::OfferCancelSubmit(_)]);
        assert!(is_cancel(&queued_by(&mut app, char_key('s'))));
        unsettled_result(&mut app, "OfferCancel");
        assert_notice_owns_input_until_esc(&mut app, &["4242"]);
        assert!(is_cancel(&confirmed_resend(&mut app, KeyCode::Char('s'))));

        // AccountDelete
        let mut app = seeded_app().await?;
        app.startup_done = true;
        app.active_tab = TAB_ACCOUNT;
        for c in ['t', 'x', 'e'] {
            route(&mut app, char_key(c));
        }
        route(&mut app, Event::Paste(DEST.into()));
        route(&mut app, key_code(KeyCode::Esc));
        for c in "sDELETE".chars() {
            route(&mut app, char_key(c));
        }
        let sent = queued_by(&mut app, key_code(KeyCode::Enter));
        assert!(matches!(&sent[..], [Action::AccountDeleteSubmit(_)]));
        unsettled_result(&mut app, "AccountDelete");
        assert_notice_owns_input_until_esc(&mut app, &[DEST]);
        for c in "sDELETE".chars() {
            assert_eq!(queued_by(&mut app, char_key(c)), []);
        }
        assert_eq!(queued_by(&mut app, key_code(KeyCode::Enter)), []);
        let out = screen(&mut app);
        assert!(out.contains(HASH) && out.contains("y send again"), "{out}");
        route(&mut app, key_code(KeyCode::Esc));

        // A new form after dismissal is not covered.
        route(&mut app, key_code(KeyCode::Esc));
        route(&mut app, char_key('1'));
        let out = screen(&mut app);
        for text in ["Payment (XRP)", "Destination", "Amount XRP", "Send max"] {
            assert!(out.contains(text), "{text} hidden:\n{out}");
        }
        Ok(())
    }

    /// TC-383: the notice survives a tab change and an open help overlay, shows the newest of two
    /// first, still lets Ctrl+C quit, and draws at any size.
    #[tokio::test]
    async fn unsettled_notice_is_independent_of_tab_help_and_size() -> color_eyre::Result<()> {
        let mut app = seeded_app().await?;
        app.startup_done = true;
        app.show_help = true;
        for hash in ["FIRST", "SECOND"] {
            app.action_tx
                .send(Action::SubmitUnsettled(UnsettledSubmit::new(
                    hash.into(),
                    "timeout",
                )))?;
        }
        app.action_tx.send(Action::TabJump(2))?;
        app.action_tx
            .send(Action::NetworkChange(Network::Testnet))?;
        app.drain_and_dispatch_actions(None)?;
        for (w, h) in [(0, 0), (1, 1), (3, 2), (20, 5), (69, 13), (200, 60)] {
            crate::test_support::render_to_string(w, h, |f| app.draw(f));
        }
        assert!(screen(&mut app).contains("SECOND"));
        route(&mut app, key_code(KeyCode::Esc));
        assert!(screen(&mut app).contains("FIRST"));
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(queued_by(&mut app, Event::Key(ctrl_c)), [Action::Quit]);
        route(&mut app, key_code(KeyCode::Esc));
        assert!(app.unsettled.is_empty());
        assert!(app.show_help, "Esc went to the notice only");
        Ok(())
    }

    /// TC-377: `tab_at` agrees with the drawn tab bar: a tab's digit and its left padding select
    /// it, a divider cell selects none.
    #[test]
    fn tab_at_matches_rendered_tab_bar() {
        let area = Rect::new(0, 0, 120, 1);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        ratatui::widgets::Widget::render(tab_bar(0), area, &mut buf);
        let column_of = |s: &str| (0..120).find(|&x| buf[(x, 0)].symbol() == s).unwrap();

        assert_eq!(tab_at(column_of("1")), Some(0));
        let third = column_of("3");
        assert_eq!(tab_at(third), Some(2));
        assert_eq!(tab_at(third - 1), Some(2));
        assert_eq!(buf[(third - 3, 0)].symbol(), "│");
        assert_eq!(tab_at(third - 3), None);
    }

    /// TC-377: a tab click switches tabs; while the help overlay or a modal owns input the
    /// mouse does nothing.
    #[tokio::test]
    async fn tab_click_switches_tabs_unless_input_is_owned() -> color_eyre::Result<()> {
        let mut app = seeded_app().await?;
        app.tabs_area = Rect::new(0, 0, 120, 1);
        let click = |column| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row: 0,
                modifiers: KeyModifiers::empty(),
            })
        };
        let market = (0..120).find(|&x| tab_at(x) == Some(2)).unwrap();

        app.route_event(&click(market))?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, 2);

        app.show_help = true;
        app.route_event(&click(0))?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, 2, "help overlay owns input");

        app.show_help = false;
        app.keymap_suppressed = true;
        app.route_event(&click(0))?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, 2, "modal owns input");

        app.keymap_suppressed = false;
        app.route_event(&click(0))?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, 0);
        Ok(())
    }

    /// TC-378: with the composer open (keymap suppressed) a click still reaches it and picks
    /// the entry under the pointer; it does not open it.
    #[tokio::test]
    async fn click_reaches_open_composer() -> color_eyre::Result<()> {
        let mut app = seeded_app().await?;
        app.active_tab = TAB_ACCOUNT;
        press(&mut app, 't')?;
        assert!(app.keymap_suppressed);
        let area = Rect::new(0, 0, 120, 40);
        app.main_area = area;
        let draw = |app: &mut App| {
            crate::test_support::render_to_lines(120, 40, |f| {
                app.panels[TAB_ACCOUNT].draw(f, area).unwrap()
            })
        };
        let screen = draw(&mut app);
        let (x, y) = crate::test_support::find_text(&screen, "[3]").unwrap();

        app.route_event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::empty(),
        }))?;
        app.drain_and_dispatch_actions(None)?;
        let screen = draw(&mut app);
        assert!(
            screen[usize::from(y)].contains("⟩ [3]"),
            "{}",
            screen.join("\n")
        );
        assert!(app.keymap_suppressed, "the picker is still open");
        Ok(())
    }

    const TAB_MARKET: usize = 2;

    /// The Market tab with three trust lines (USD, EUR, JPY) drawn on a 120x40 main area;
    /// returns the screen cell of the Trust Lines panel's first data row.
    async fn market_app_with_trust_lines() -> color_eyre::Result<(App, u16, u16)> {
        let mut app = seeded_app().await?;
        let row = |currency: &str| crate::xrpl::TrustLineRow {
            currency: currency.into(),
            account: "rIssuer".into(),
            balance: "1".into(),
            limit: "100".into(),
            raw_json: Default::default(),
        };
        app.action_tx.send(Action::XrplTrustLines(vec![
            row("USD"),
            row("EUR"),
            row("JPY"),
        ]))?;
        app.drain_and_dispatch_actions(None)?;
        app.active_tab = TAB_MARKET;
        app.main_area = Rect::new(0, 0, 120, 40);
        let screen = market_screen(&mut app);
        let (x, header) = crate::test_support::find_text(&screen, "Trust Lines").unwrap();
        let y = (header as usize + 1..screen.len())
            .find(|&r| {
                screen[r]
                    .chars()
                    .skip(x as usize)
                    .collect::<String>()
                    .contains("USD")
            })
            .unwrap();
        Ok((app, x, y as u16))
    }

    fn market_screen(app: &mut App) -> Vec<String> {
        crate::test_support::render_to_lines(120, 40, |f| {
            app.panels[TAB_MARKET].draw(f, f.area()).unwrap()
        })
    }

    /// Currency of the Trust Lines row drawn with the selection marker.
    fn market_trust_selected(app: &mut App) -> String {
        let screen = market_screen(app);
        ["USD", "EUR", "JPY"]
            .into_iter()
            .find(|c| screen.iter().any(|l| l.contains(&format!("▶ {c}"))))
            .unwrap_or("none")
            .to_string()
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) -> color_eyre::Result<()> {
        app.route_event(&Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }))?;
        app.drain_and_dispatch_actions(None)
    }

    /// TC-381: the wheel over a Market panel focuses it and moves its selection; while a modal
    /// owns input, or while the Market tab is not the visible one, the wheel changes nothing.
    #[tokio::test]
    async fn wheel_focuses_panel_and_moves_selection() -> color_eyre::Result<()> {
        let (mut app, x, y) = market_app_with_trust_lines().await?;
        assert_eq!(market_trust_selected(&mut app), "USD");

        mouse(&mut app, MouseEventKind::ScrollDown, x, y)?;
        assert_eq!(market_trust_selected(&mut app), "EUR");
        mouse(&mut app, MouseEventKind::ScrollUp, x, y)?;
        mouse(&mut app, MouseEventKind::ScrollDown, x, y)?;
        mouse(&mut app, MouseEventKind::ScrollDown, x, y)?;
        assert_eq!(market_trust_selected(&mut app), "JPY");
        mouse(&mut app, MouseEventKind::ScrollUp, x, y)?;
        assert_eq!(market_trust_selected(&mut app), "EUR");

        app.keymap_suppressed = true;
        mouse(&mut app, MouseEventKind::ScrollDown, x, y)?;
        app.keymap_suppressed = false;
        assert_eq!(market_trust_selected(&mut app), "EUR", "modal owns input");

        app.active_tab = 0;
        mouse(&mut app, MouseEventKind::ScrollDown, x, y)?;
        app.active_tab = TAB_MARKET;
        assert_eq!(
            market_trust_selected(&mut app),
            "EUR",
            "Market tab not visible"
        );
        Ok(())
    }

    /// TC-381: a click reaches only the visible tab: with Overview shown, a click where the
    /// Market tab drew a trust line neither focuses nor selects it.
    #[tokio::test]
    async fn click_reaches_only_visible_tab() -> color_eyre::Result<()> {
        let (mut app, x, y) = market_app_with_trust_lines().await?;
        let down = MouseEventKind::Down(MouseButton::Left);

        app.active_tab = 0;
        mouse(&mut app, down, x, y + 2)?;
        app.active_tab = TAB_MARKET;
        assert_eq!(market_trust_selected(&mut app), "USD", "Overview shown");

        mouse(&mut app, down, x, y + 2)?;
        assert_eq!(market_trust_selected(&mut app), "JPY", "positive control");
        Ok(())
    }

    /// Tx History `f` reaches the focused pane; filter typing suppresses the keymap.
    ///
    /// TC-360
    #[tokio::test]
    async fn account_tab_filter_key_reaches_tx_history() -> color_eyre::Result<()> {
        let mut app = seeded_app().await?;
        app.active_tab = TAB_ACCOUNT;
        app.action_tx.send(Action::FocusNext)?;
        app.drain_and_dispatch_actions(None)?;
        press(&mut app, 'f')?;
        assert!(app.keymap_suppressed, "filter typing must own the keyboard");
        press(&mut app, 'q')?;
        assert!(!app.should_quit, "`q` is filter text, not quit");
        app.route_event(&Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::empty(),
        )))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(!app.keymap_suppressed);
        Ok(())
    }

    /// An unreachable RPC (`server_info` error) ends the splash; unrelated errors do not.
    ///
    /// TC-360
    #[tokio::test]
    async fn startup_ends_when_server_info_errors() -> color_eyre::Result<()> {
        let mut app = test_app().await?;
        assert!(!app.startup_done);
        app.action_tx
            .send(Action::XrplError("account_tx: timeout".into()))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(!app.startup_done, "unrelated errors keep the splash");
        app.action_tx.send(Action::XrplServerInfoError(
            "server_info: connection refused".into(),
        ))?;
        app.drain_and_dispatch_actions(None)?;
        assert!(app.startup_done, "unreachable RPC must reach the error UI");
        Ok(())
    }

    /// `TxComposerOpen` without a signing credential (--watch) does not jump to Account.
    ///
    /// TC-360
    #[tokio::test]
    async fn composer_open_without_credential_stays_on_tab() -> color_eyre::Result<()> {
        let mut app = test_app().await?;
        app.action_tx.send(Action::TxComposerOpen {
            tx_type: "NFTokenBurn".into(),
            fields: vec![],
        })?;
        app.drain_and_dispatch_actions(None)?;
        assert_eq!(app.active_tab, 0);
        Ok(())
    }

    /// TC-373: the actions the poll task serves are forwarded as their own poll command; the
    /// debounced refreshes and everything else are not (payload-carrying ones are matched to their
    /// command by type at compile time).
    #[test]
    fn poll_command_for_forwards_only_poll_task_actions() {
        assert!(matches!(
            poll_command_for(&Action::RefreshAccountEscrows),
            Some(PollCommand::AccountEscrows)
        ));
        assert!(matches!(
            poll_command_for(&Action::RefreshAccountOffers),
            Some(PollCommand::AccountOffers)
        ));
        assert!(matches!(
            poll_command_for(&Action::GenerateWalletKeys),
            Some(PollCommand::GenerateWalletKeys)
        ));
        for action in [Action::Tick, Action::RefreshAccount, Action::Help] {
            assert!(poll_command_for(&action).is_none(), "{action:?}");
        }
    }
}
