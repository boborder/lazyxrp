use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{Bar, BarChart, BarGroup, Cell, Row, Table},
};

use crate::{
    action::Action,
    components::{
        Component,
        shared::{
            fmt,
            selectable_table::{SelectableTableState, render_selectable_table},
            theme,
            tx_detail::{TxDetailState, render_tx_detail},
            widgets::{render_empty, render_error, render_loading, titled_block_with_count},
        },
    },
    xrpl::{ArcValue, OfferRow},
};

#[derive(Default)]
pub struct BookPanel {
    offers: Vec<OfferRow>,
    table_state: SelectableTableState,
    tick: usize,
    has_received_offers: bool,
    error: Option<String>,
    pub is_focused: bool,
    detail: TxDetailState,
}

impl Component for BookPanel {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        let len = self.offers.len();
        let open = (matches!(action, Action::TxDetailToggle) && self.error.is_none())
            .then(|| self.table_state.selected_if_focused(self.is_focused, len))
            .flatten()
            .and_then(|idx| self.offers.get(idx))
            .map(|offer| (offer.raw_json.clone(), ArcValue::default()));
        if self.detail.handle_panel_action(action, open) {
            return Ok(None);
        }
        match action {
            Action::Tick => self.tick = self.tick.wrapping_add(1),
            Action::XrplBookOffers(offers) => {
                self.offers = offers.to_vec();
                self.table_state.reset_len(self.offers.len());
                self.has_received_offers = true;
                self.error = None;
            }
            Action::NetworkChange(_) => {
                self.offers.clear();
                self.table_state.reset_len(0);
                self.has_received_offers = false;
                self.error = None;
            }
            Action::XrplError(e) if e.starts_with("book_offers:") => {
                // The error hides the table; keep its rows (and selection) but close any detail it would hide.
                self.detail.close();
                self.has_received_offers = true;
                self.error = Some(e.to_string());
            }
            _ => {
                self.table_state
                    .handle_row_select(action, self.is_focused, len);
            }
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        if !self.has_received_offers {
            render_loading(
                frame,
                area,
                "Book Offers",
                self.tick,
                "loading order book...",
                self.is_focused,
            );
            return Ok(());
        }
        if let Some(err) = &self.error {
            render_error(frame, area, "Book Offers", err, self.is_focused);
            return Ok(());
        }
        if self.offers.is_empty() {
            render_empty(frame, area, "Book Offers", "(no offers)", self.is_focused);
            return Ok(());
        }
        let block = titled_block_with_count(
            "Book Offers",
            self.table_state.selected(),
            self.offers.len(),
            self.is_focused,
        );
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let chart_height = if self.offers.len() >= 2 { 5u16 } else { 0 };
        let [table_area, chart_area] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(chart_height)]).areas(inner);

        let header = Row::new(vec!["Quality", "Price", "TakerGets", "TakerPays"])
            .style(theme::header_row_style());
        let rows = self.offers.iter().map(|o| {
            Row::new(vec![
                Cell::from(o.quality.as_str()),
                Cell::from(o.price.as_str()),
                Cell::from(fmt::amount_label(&o.taker_gets)),
                Cell::from(fmt::amount_label(&o.taker_pays)),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(14),
                Constraint::Length(12),
                Constraint::Fill(1),
                Constraint::Fill(1),
            ],
        )
        .header(header);

        render_selectable_table(
            frame,
            table_area,
            table,
            &mut self.table_state,
            self.is_focused,
        );

        // ── BarChart — price distribution ──
        if chart_height > 0 {
            let price_bars: Vec<Bar<'_>> = scaled_prices(&self.offers)
                .into_iter()
                .enumerate()
                .map(|(i, value)| {
                    Bar::default()
                        .value(value)
                        .label(Line::from(format!("#{}", i + 1)))
                })
                .collect();
            let chart = BarChart::grouped([BarGroup::default()
                .label(Line::from("Price (‰ of max)"))
                .bars(&price_bars)])
            .bar_width(3)
            .bar_gap(1)
            .bar_style(theme::accent_style())
            .value_style(theme::dim_style());
            frame.render_widget(chart, chart_area);
        }

        render_tx_detail(frame, area, &mut self.detail);
        Ok(())
    }
}

/// Prices of the first 8 offers as ‰ of their max. Raw quality is per drop in XRP books, so
/// charting quality ×1k rounded every bar to 0; the display price does not.
fn scaled_prices(offers: &[OfferRow]) -> Vec<u64> {
    let prices: Vec<f64> = offers
        .iter()
        .take(8)
        .map(|o| {
            o.price
                .parse::<f64>()
                .ok()
                .filter(|p| p.is_finite() && *p > 0.0)
                .unwrap_or(0.0)
        })
        .collect();
    let max = prices.iter().copied().fold(0.0, f64::max);
    prices
        .iter()
        .map(|p| {
            if max > 0.0 {
                (p / max * 1_000.0) as u64
            } else {
                0
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xrpl::ArcValue;

    fn rendered(panel: &mut BookPanel) -> String {
        crate::test_support::render_to_string(100, 14, |f| panel.draw(f, f.area()).unwrap())
    }

    /// TC-160: Book panel loading / empty / populated
    #[test]
    fn book_panel_renders_loading_empty_and_offer_states() {
        let mut panel = BookPanel::default();
        assert!(rendered(&mut panel).contains("loading order book"));

        panel.update(&Action::XrplBookOffers(Vec::new())).unwrap();
        assert!(rendered(&mut panel).contains("(no offers)"));

        panel
            .update(&Action::XrplBookOffers(vec![OfferRow {
                quality: "0.5".into(),
                price: "500000.000000".into(),
                taker_gets: "1.000000".into(),
                taker_pays: "2 USD".into(),
                raw_json: ArcValue::default(),
            }]))
            .unwrap();
        let out = rendered(&mut panel);
        assert!(out.contains("Book Offers"));
        assert!(out.contains("500000"));
        assert!(out.contains("2 USD"));
    }

    #[test]
    fn book_panel_shows_read_error_instead_of_loading() {
        let mut panel = BookPanel::default();
        panel
            .update(&Action::XrplError("book_offers: timeout".into()))
            .unwrap();
        let out = rendered(&mut panel);
        assert!(out.contains("timeout") && !out.contains("loading"), "{out}");
    }

    #[test]
    fn book_read_error_closes_detail_and_keeps_selection() {
        let mut panel = BookPanel {
            is_focused: true,
            ..BookPanel::default()
        };
        let offer = OfferRow {
            quality: "1".into(),
            price: "1".into(),
            taker_gets: "1.000000".into(),
            taker_pays: "1 USD".into(),
            raw_json: ArcValue::default(),
        };
        let offers = vec![offer.clone(), offer];
        panel
            .update(&Action::XrplBookOffers(offers.clone()))
            .unwrap();
        panel.update(&Action::SelectNext).unwrap();
        panel.update(&Action::TxDetailToggle).unwrap();
        let error = Action::XrplError("book_offers: timeout".into());
        // An open detail closes with the error, and the selection survives it.
        panel.update(&error).unwrap();
        panel
            .update(&Action::XrplBookOffers(offers.clone()))
            .unwrap();
        assert_eq!(panel.table_state.selected(), Some(1));
        panel.update(&Action::SelectPrev).unwrap();
        assert_eq!(panel.table_state.selected(), Some(0));
        // While the error is shown, the toggle must not open a detail nobody can see.
        panel.update(&error).unwrap();
        panel.update(&Action::TxDetailToggle).unwrap();
        panel.update(&Action::XrplBookOffers(offers)).unwrap();
        panel.update(&Action::SelectNext).unwrap();
        assert_eq!(panel.table_state.selected(), Some(1));
    }

    #[test]
    fn book_panel_price_chart_scales_xrp_book_prices_and_clamps_invalid_values() {
        let mut panel = BookPanel::default();
        // XRP-gets book: raw quality is IOU per drop (~1e-6), which ×1k charted as all zeros.
        let offer = |price: &str| OfferRow {
            quality: "0.0000005".into(),
            price: price.into(),
            taker_gets: "1.000000".into(),
            taker_pays: "1 USD".into(),
            raw_json: ArcValue::default(),
        };
        panel
            .update(&Action::XrplBookOffers(vec![
                offer("0.5"),
                offer("0.25"),
                offer("-1.0"),
                offer("NaN"),
                offer("inf"),
            ]))
            .unwrap();
        assert_eq!(scaled_prices(&panel.offers), [1000, 500, 0, 0, 0]);
        let out = rendered(&mut panel);
        assert!(out.contains("Price (‰ of max)"), "{out}");
        assert!(out.contains("1.000000 XRP"), "{out}");
    }
}
