use std::time::{Duration, Instant, SystemTime};

use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::{
    action::Action,
    components::{
        Component,
        shared::{fmt, theme},
    },
    network::Network,
    xrpl::{DUNL_CACHE_TTL, short_hex},
};

/// XRPL dot degrades to STALE after this long without a server_info update —
/// quiet backoff windows (no polls, no errors) must not stay green.
const XRPL_STALE_AFTER: Duration = Duration::from_secs(30);

/// Flare dot degrades to STALE after this long without a flare fetch success;
/// flare only polls on the Overview tab, so other tabs age it by design.
const FLARE_STALE_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionState {
    Online,
    Offline,
    Connecting,
    Stale,
}

impl ConnectionState {
    fn chip(self) -> &'static str {
        match self {
            Self::Online => " ● ONLINE ",
            Self::Offline => " ✖ OFFLINE ",
            Self::Connecting => " ○ CONNECTING ",
            Self::Stale => " ● STALE ",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Online | Self::Stale => "●",
            Self::Offline => "✖",
            Self::Connecting => "○",
        }
    }

    fn color(self) -> ratatui::style::Color {
        match self {
            Self::Online => theme::SUCCESS,
            Self::Offline => theme::ERROR,
            Self::Connecting | Self::Stale => theme::WARNING,
        }
    }
}

pub struct StatusBar {
    account_short: String,
    network: Network,
    pub(crate) network_badge: String,
    last_server_update: Option<Instant>,
    last_account_update: Option<Instant>,
    last_book_update: Option<Instant>,
    flare_enabled: bool,
    last_flare_update: Option<Instant>,
    flare_down: bool,
    last_any_update_wall: Option<SystemTime>,
    server_connectivity_error: bool,
    cached_wall_time: Option<String>,
    cached_wall_for: Option<SystemTime>,
    cached_error_display: Option<String>,
    refreshing_account: bool,
    refreshing_book: bool,
    tick: usize,
    cached_price_spans: Vec<Span<'static>>,
    // freshness caches: (last_elapsed_secs, formatted_string)
    freshness_srv: Option<(u64, String)>,
    freshness_acc: Option<(u64, String)>,
    freshness_book: Option<(u64, String)>,
    freshness_flr: Option<(u64, String)>,
    /// `SystemTime` of the dUNL manifest data itself (from `DunlSummary`), so
    /// the age label stays truthful while stale-on-error re-serves the cache.
    dunl_data_wall: Option<SystemTime>,
}

impl StatusBar {
    pub fn new(account: String, network: Network, flare_enabled: bool) -> Self {
        let account_short = short_hex(&account, 6, 4);
        let network_badge = format!(" {} ", network.display_name());
        Self {
            account_short,
            network,
            network_badge,
            last_server_update: None,
            last_account_update: None,
            last_book_update: None,
            last_flare_update: None,
            flare_down: false,
            flare_enabled,
            freshness_flr: None,
            dunl_data_wall: None,
            last_any_update_wall: None,
            server_connectivity_error: false,
            cached_wall_time: None,
            cached_wall_for: None,
            cached_error_display: None,
            refreshing_account: false,
            refreshing_book: false,
            tick: 0,
            cached_price_spans: Vec::new(),
            freshness_srv: None,
            freshness_acc: None,
            freshness_book: None,
        }
    }

    fn cached_freshness_label(cache: &mut Option<(u64, String)>, latest: Option<Instant>) -> &str {
        match latest {
            Some(t) => {
                let secs = t.elapsed().as_secs();
                if cache
                    .as_ref()
                    .is_none_or(|(cached_secs, _)| *cached_secs != secs)
                {
                    *cache = Some((secs, freshness_label(secs)));
                }
                cache
                    .as_ref()
                    .expect("freshness cache populated")
                    .1
                    .as_str()
            }
            None => {
                *cache = None;
                "-"
            }
        }
    }

    fn refresh_cached_labels(&mut self) {
        let _ = Self::cached_freshness_label(&mut self.freshness_srv, self.last_server_update);
        let _ = Self::cached_freshness_label(&mut self.freshness_acc, self.last_account_update);
        let _ = Self::cached_freshness_label(&mut self.freshness_book, self.last_book_update);
        let _ = Self::cached_freshness_label(&mut self.freshness_flr, self.last_flare_update);
        if self.cached_wall_for != self.last_any_update_wall {
            self.cached_wall_for = self.last_any_update_wall;
            self.cached_wall_time = self.last_any_update_wall.map(fmt::fmt_local_hms);
        }
    }

    fn connection_state(&self) -> ConnectionState {
        // Only typed server_info / RPC initialization failures mean connectivity is down;
        // generic request errors are fetch-specific, not connectivity.
        if self.server_connectivity_error {
            ConnectionState::Offline
        } else if let Some(t) = self.last_server_update {
            if t.elapsed() > XRPL_STALE_AFTER {
                ConnectionState::Stale
            } else {
                ConnectionState::Online
            }
        } else {
            ConnectionState::Connecting
        }
    }

    /// Flare health dot state; `None` renders nothing (flare disabled).
    fn flare_state(&self) -> Option<ConnectionState> {
        if !self.flare_enabled {
            return None;
        }
        if self.flare_down {
            return Some(ConnectionState::Offline);
        }
        Some(match self.last_flare_update {
            Some(t) if t.elapsed() <= FLARE_STALE_AFTER => ConnectionState::Online,
            Some(_) => ConnectionState::Stale,
            None => ConnectionState::Connecting,
        })
    }
}

impl Component for StatusBar {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::XrplServerInfo(_) => {
                self.last_server_update = Some(Instant::now());
                self.last_any_update_wall = Some(SystemTime::now());
                self.server_connectivity_error = false;
                self.cached_error_display = None;
            }
            Action::XrplAccount(_) | Action::XrplAccountNotFound => {
                self.last_account_update = Some(Instant::now());
                self.last_any_update_wall = Some(SystemTime::now());
                self.refreshing_account = false;
            }
            Action::XrplBookOffers(_) => {
                self.last_book_update = Some(Instant::now());
                self.last_any_update_wall = Some(SystemTime::now());
                self.refreshing_book = false;
            }
            Action::BookMidPrice(p) => {
                self.last_any_update_wall = Some(SystemTime::now());
                self.cached_error_display = None;
                self.cached_price_spans = vec![
                    Span::raw("  "),
                    Span::styled(p.pair.clone(), theme::dim_style()),
                    Span::raw(" "),
                    Span::styled(format!("M:{}", p.mid), theme::accent_style()),
                    Span::raw(" "),
                    Span::styled(format!("B:{}", p.bid), theme::success_style()),
                    Span::raw(" "),
                    Span::styled(format!("A:{}", p.ask), theme::error_style()),
                ];
            }
            Action::XrplError(msg) => {
                if msg.starts_with("account_info") {
                    self.refreshing_account = false;
                }
                if msg.starts_with("book_offers:") {
                    self.refreshing_book = false;
                }
                self.cached_error_display = Some(format!("err:{msg}"));
            }
            Action::XrplServerInfoError(msg) | Action::XrplRpcInitError(msg) => {
                self.server_connectivity_error = true;
                self.cached_error_display = Some(format!("err:{msg}"));
            }
            Action::NetworkChange(net) => {
                self.network = *net;
                self.network_badge = format!(" {} ", (*net).display_name());
                self.cached_price_spans.clear();
                self.last_server_update = None;
                self.last_account_update = None;
                self.last_book_update = None;
                self.last_any_update_wall = None;
                self.cached_error_display = None;
                self.server_connectivity_error = false;
                self.dunl_data_wall = None;
                self.refreshing_book = false;
                self.refreshing_account = false;
            }
            Action::XrplDunl(summary) => {
                self.dunl_data_wall = Some(summary.fetched_at);
            }
            Action::FlareOraclePrices(_)
            | Action::FxrpDirectMintInfo(_)
            | Action::SmartAccountInfo(_)
            | Action::FlareWalletBalance(_) => {
                self.last_flare_update = Some(Instant::now());
                self.flare_down = false;
            }
            Action::FlareFetchFailed => {
                self.flare_down = true;
            }
            Action::RefreshAccount => self.refreshing_account = true,
            Action::RefreshBook => self.refreshing_book = true,
            _ => {}
        }
        self.refresh_cached_labels();
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        let state = self.connection_state();
        let state_style = Style::new().fg(state.color()).bold().reversed();
        let label_style = theme::dim_style();
        let flr_state = self.flare_state();
        let mut spans = vec![
            Span::styled(state.chip(), state_style),
            Span::raw(" "),
            Span::styled("acct:", label_style),
            Span::styled(self.account_short.as_str(), theme::accent_style()),
            Span::raw("  "),
            Span::styled("srv:", label_style),
            Span::raw(
                self.freshness_srv
                    .as_ref()
                    .map_or("-", |(_, label)| label.as_str()),
            ),
            Span::raw("  "),
            Span::styled("acc:", label_style),
            Span::raw(
                self.freshness_acc
                    .as_ref()
                    .map_or("-", |(_, label)| label.as_str()),
            ),
            Span::raw("  "),
            Span::styled("bk:", label_style),
            Span::raw(
                self.freshness_book
                    .as_ref()
                    .map_or("-", |(_, label)| label.as_str()),
            ),
        ];
        if let Some(flr_state) = flr_state {
            spans.push(Span::raw("  "));
            spans.push(Span::styled("flr:", label_style));
            spans.push(Span::styled(
                flr_state.icon(),
                Style::new().fg(flr_state.color()),
            ));
            spans.push(Span::raw(" "));
            spans.push(Span::raw(
                self.freshness_flr
                    .as_ref()
                    .map_or("-", |(_, label)| label.as_str()),
            ));
        }
        if let Some(data_wall) = self.dunl_data_wall {
            // dUNL data age: the manifest itself, not the last receive (the
            // poll task re-sends the cached summary on every tick).
            let age_secs = SystemTime::now()
                .duration_since(data_wall)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let stale = age_secs > DUNL_CACHE_TTL.as_secs();
            let style = if stale {
                Style::new().fg(theme::WARNING)
            } else {
                theme::dim_style()
            };
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                format!(
                    "dunl:{}{}",
                    freshness_label(age_secs),
                    if stale { "!" } else { "" }
                ),
                style,
            ));
        }
        if self.last_any_update_wall.is_some() {
            spans.push(Span::raw("  "));
            spans.push(Span::styled("@", label_style));
            let wall_str = self.cached_wall_time.as_deref().expect("wall time cached");
            spans.push(Span::styled(wall_str, theme::accent_style()));
        }
        if !self.cached_price_spans.is_empty() {
            spans.extend(self.cached_price_spans.clone());
        }
        if self.refreshing_account || self.refreshing_book {
            let spin = crate::components::shared::widgets::spinner(self.tick);
            spans.push(Span::raw("  "));
            spans.push(Span::styled(spin, theme::accent_style()));
            spans.push(Span::styled(" refreshing", label_style));
        }
        if let Some(err_display) = &self.cached_error_display {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(err_display.as_str(), theme::error_style()));
        }
        let net_color = if self.network.is_production() {
            theme::ERROR
        } else {
            theme::WARNING
        };
        let net_style = Style::new().fg(net_color).bold().reversed();
        let badge_len = self.network_badge.len() as u16;
        let [left_area, right_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(badge_len)])
                .flex(Flex::SpaceBetween)
                .areas(area);
        frame.render_widget(Paragraph::new(Line::from(spans)), left_area);
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(
                self.network_badge.as_str(),
                net_style,
            )])),
            right_area,
        );
        Ok(())
    }
}

/// "59s" / "1m" / "59m" / "1h" freshness bucket for an elapsed-secs value.
/// The `None` (never updated) case renders `-` in the caller, not here.
fn freshness_label(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h", secs / 3600)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Freshness labels at their boundaries; no timestamp shows a dash.
    ///
    /// TC-136: freshness_label bucket boundaries — 59s/1m/59m/1h.
    ///
    /// TC-136: cached_freshness_label keeps the `-` path when no update was seen.
    #[test]
    fn freshness_label_contract() {
        // freshness label boundaries
        assert_eq!(freshness_label(0), "0s");
        assert_eq!(freshness_label(59), "59s");
        assert_eq!(freshness_label(60), "1m");
        assert_eq!(freshness_label(3599), "59m");
        assert_eq!(freshness_label(3600), "1h");

        // cached freshness label none uses dash
        let mut cache = None;
        assert_eq!(StatusBar::cached_freshness_label(&mut cache, None), "-");
        assert!(cache.is_none());
    }

    /// Connection and Flare states go stale on schedule and recover.
    ///
    /// TC-174: staleness-aware connection state — server_info error wins
    /// (Offline), an aged server update degrades (Stale), fresh stays Online.
    ///
    /// TC-174: flare dot — disabled renders nothing, failure arms Offline,
    /// fresh success restores Online, aged success degrades to Stale.
    #[test]
    fn status_state_staleness_transitions() {
        // connection state staleness transitions
        let mut bar = StatusBar::new(
            "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh".into(),
            Network::Testnet,
            false,
        );
        assert_eq!(bar.connection_state(), ConnectionState::Connecting);
        bar.server_connectivity_error = true;
        assert_eq!(bar.connection_state(), ConnectionState::Offline);
        bar.last_server_update = Some(Instant::now() - Duration::from_secs(31));
        assert_eq!(bar.connection_state(), ConnectionState::Offline);
        bar.server_connectivity_error = false;
        assert_eq!(bar.connection_state(), ConnectionState::Stale);
        bar.last_server_update = Some(Instant::now());
        assert_eq!(bar.connection_state(), ConnectionState::Online);

        // flare state tracks enabled failure and staleness
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, true);
        assert_eq!(bar.flare_state(), Some(ConnectionState::Connecting));
        bar.last_flare_update = Some(Instant::now());
        assert_eq!(bar.flare_state(), Some(ConnectionState::Online));
        bar.last_flare_update = Some(Instant::now() - Duration::from_secs(31));
        assert_eq!(bar.flare_state(), Some(ConnectionState::Stale));
        bar.flare_down = true;
        assert_eq!(bar.flare_state(), Some(ConnectionState::Offline));
        bar.flare_enabled = false;
        assert_eq!(bar.flare_state(), None);
    }

    #[test]
    fn typed_server_errors_control_connectivity() {
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, false);
        bar.update(&Action::XrplError("server_info: legacy error".into()))
            .expect("generic error");
        assert_eq!(bar.connection_state(), ConnectionState::Connecting);

        for (error, expected) in [
            (
                Action::XrplServerInfoError("connection refused".into()),
                "err:connection refused",
            ),
            (
                Action::XrplRpcInitError("invalid endpoint".into()),
                "err:invalid endpoint",
            ),
        ] {
            bar.update(&error).expect("connectivity error");
            assert_eq!(bar.connection_state(), ConnectionState::Offline);
            let rendered = crate::test_support::render_to_string(120, 1, |frame| {
                bar.draw(frame, frame.area()).expect("draw");
            });
            assert!(rendered.contains(expected), "{rendered}");
        }

        bar.update(&Action::XrplServerInfo(Box::new(
            crate::xrpl::ServerInfoSummary {
                ledger_index: 100,
                hostid: String::new(),
                build_version: String::new(),
                validation_quorum: None,
                validator_list: None,
            },
        )))
        .expect("server recovery");
        assert_eq!(bar.connection_state(), ConnectionState::Online);
        let rendered = crate::test_support::render_to_string(120, 1, |frame| {
            bar.draw(frame, frame.area()).expect("draw");
        });
        assert!(!rendered.contains("err:"), "{rendered}");
    }

    #[test]
    fn tick_ages_freshness_and_draw_does_not_mutate_caches() {
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, false);
        bar.last_server_update = Some(Instant::now() - Duration::from_secs(2));
        bar.update(&Action::Tick).expect("tick");
        assert_eq!(bar.freshness_srv.as_ref().unwrap().1, "2s");
        let cached = bar.freshness_srv.clone();
        let tick = bar.tick;
        let wall_cache = bar.cached_wall_time.clone();

        crate::test_support::render_to_string(120, 1, |frame| {
            bar.draw(frame, frame.area()).expect("draw");
        });
        assert_eq!(bar.freshness_srv, cached);
        assert_eq!(bar.cached_wall_time, wall_cache);
        assert_eq!(bar.tick, tick);

        bar.last_server_update = Some(Instant::now() - Duration::from_secs(3));
        crate::test_support::render_to_string(120, 1, |frame| {
            bar.draw(frame, frame.area()).expect("draw");
        });
        assert_eq!(bar.freshness_srv, cached, "draw must not age the cache");
        bar.update(&Action::Tick).expect("next tick");
        assert_eq!(bar.freshness_srv.as_ref().unwrap().1, "3s");
    }

    /// TC-174: draw renders the flare dot and dUNL data-age marker when fed
    /// their actions; disabled flare renders no `flr:` track.
    #[test]
    fn draw_shows_flr_and_dunl_tracks() {
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, true);
        bar.update(&Action::XrplServerInfo(Box::new(
            crate::xrpl::ServerInfoSummary {
                ledger_index: 100,
                hostid: String::new(),
                build_version: String::new(),
                validation_quorum: None,
                validator_list: None,
            },
        )))
        .expect("update");
        bar.update(&Action::FlareOraclePrices(Vec::new()))
            .expect("update");
        let dunl = crate::xrpl::DunlSummary {
            fetched_at: SystemTime::now(),
            sequence: 1,
            expiration_ripple: 0,
            expiration_utc: String::new(),
            validators: Vec::new(),
        };
        bar.update(&Action::XrplDunl(dunl.clone())).expect("update");
        let rendered = crate::test_support::render_to_string(120, 1, |frame| {
            bar.draw(frame, frame.area()).expect("draw");
        });
        assert!(rendered.contains("ONLINE"), "chip: {rendered}");
        assert!(rendered.contains("flr:"), "flare track: {rendered}");
        assert!(rendered.contains("dunl:"), "dUNL track: {rendered}");
        assert!(
            !rendered.contains('!'),
            "fresh dUNL has no marker: {rendered}"
        );

        // Characterization (TC-174): a manifest older than DUNL_CACHE_TTL
        // renders the WARNING-colored `!` marker from its preserved data age.
        let aged_dunl = crate::xrpl::DunlSummary {
            fetched_at: SystemTime::now() - Duration::from_secs(601),
            ..dunl
        };
        bar.update(&Action::XrplDunl(aged_dunl)).expect("update");
        let rendered = crate::test_support::render_to_string(120, 1, |frame| {
            bar.draw(frame, frame.area()).expect("draw");
        });
        assert!(rendered.contains('!'), "stale marker: {rendered}");

        let mut muted = StatusBar::new("acct".into(), Network::Testnet, false);
        let rendered = crate::test_support::render_to_string(120, 1, |frame| {
            muted.draw(frame, frame.area()).expect("draw");
        });
        assert!(!rendered.contains("flr:"), "no flare track when disabled");
    }

    #[test]
    fn price_label_follows_book_pair() {
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, false);
        bar.update(&Action::BookMidPrice(crate::xrpl::BookMidPrice {
            pair: "XRP/USD".into(),
            bid: "1".into(),
            ask: "2".into(),
            mid: "1.5".into(),
        }))
        .expect("update");
        let rendered = crate::test_support::render_to_string(120, 1, |frame| {
            bar.draw(frame, frame.area()).expect("draw");
        });
        assert!(rendered.contains("XRP/USD"), "pair label: {rendered}");
        assert!(!rendered.contains("RLUSD"), "no fixed label: {rendered}");
    }

    #[test]
    fn network_change_clears_price_and_network_state() {
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, false);
        bar.update(&Action::BookMidPrice(crate::xrpl::BookMidPrice {
            pair: "XRP/USD".into(),
            bid: "1".into(),
            ask: "2".into(),
            mid: "1.5".into(),
        }))
        .expect("update");
        bar.update(&Action::XrplServerInfoError("boom".into()))
            .expect("update");
        bar.refreshing_book = true;
        bar.refreshing_account = true;
        assert!(!bar.cached_price_spans.is_empty() && bar.server_connectivity_error);
        bar.update(&Action::NetworkChange(Network::Devnet))
            .expect("update");
        assert!(bar.cached_price_spans.is_empty());
        assert!(bar.cached_error_display.is_none());
        assert!(!bar.server_connectivity_error);
        assert!(!bar.refreshing_book && !bar.refreshing_account);
        assert_eq!(bar.network, Network::Devnet);
    }

    #[test]
    fn book_read_error_clears_refreshing_book() {
        let mut bar = StatusBar::new("acct".into(), Network::Testnet, false);
        bar.update(&Action::RefreshBook).expect("update");
        assert!(bar.refreshing_book);
        bar.update(&Action::XrplError("book_offers: timeout".into()))
            .expect("update");
        assert!(!bar.refreshing_book);
    }
}
