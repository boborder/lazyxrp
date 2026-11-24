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
            selectable_table::{SelectableTableState, render_selectable_table},
            theme,
            tx_detail::{TxDetailState, render_tx_detail},
            widgets::{render_empty, render_loading, titled_block_with_count},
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
    pub is_focused: bool,
    detail: TxDetailState,
}

impl Component for BookPanel {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        let len = self.offers.len();
        let open = matches!(action, Action::TxDetailToggle)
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
                Cell::from(o.taker_gets.as_str()),
                Cell::from(o.taker_pays.as_str()),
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

        // ── BarChart — quality distribution ──
        if chart_height > 0 {
            let quality_bars: Vec<Bar<'_>> = self
                .offers
                .iter()
                .take(8)
                .enumerate()
                .map(|(i, o)| {
                    let q = o.quality.parse::<f64>().unwrap_or(0.0);
                    let value = if q.is_finite() && q > 0.0 {
                        (q * 1_000.0).min(u64::MAX as f64) as u64
                    } else {
                        0
                    };
                    Bar::default()
                        .value(value)
                        .label(Line::from(format!("#{}", i + 1)))
                })
                .collect();
            let chart = BarChart::grouped([BarGroup::default()
                .label(Line::from("Quality×1k"))
                .bars(&quality_bars)])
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
    fn book_panel_quality_chart_uses_single_series_and_clamps_invalid_values() {
        let mut panel = BookPanel::default();
        let offer = |quality: &str| OfferRow {
            quality: quality.into(),
            price: "1.000000".into(),
            taker_gets: "1.000000".into(),
            taker_pays: "1 USD".into(),
            raw_json: ArcValue::default(),
        };
        panel
            .update(&Action::XrplBookOffers(vec![
                offer("0.5"),
                offer("-1.0"),
                offer("NaN"),
                offer("inf"),
            ]))
            .unwrap();
        let out = rendered(&mut panel);
        assert!(out.contains("Quality×1k"), "{out}");
        assert!(!out.contains("Gets×1k"), "{out}");
        assert!(!out.contains("Pays×0.8k"), "{out}");
    }
}
