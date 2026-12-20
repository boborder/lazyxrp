use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState, Table, TableState},
};

use crate::action::Action;

use super::theme;

#[derive(Default)]
pub struct SelectableTableState {
    table: TableState,
    scroll: ScrollbarState,
    /// Table body as last drawn; `SelectAt` maps a click onto it.
    area: Rect,
}

impl SelectableTableState {
    pub fn selected(&self) -> Option<usize> {
        self.table.selected()
    }

    pub fn table_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    pub fn scroll_mut(&mut self) -> &mut ScrollbarState {
        &mut self.scroll
    }

    pub fn reset_len(&mut self, len: usize) {
        self.scroll = ScrollbarState::new(len);
        self.clamp(len);
    }

    pub fn select_next(&mut self, len: usize) {
        if len == 0 {
            self.table.select(None);
            self.scroll = self.scroll.position(0);
            return;
        }
        let next = self.table.selected().map_or(0, |i| (i + 1).min(len - 1));
        self.select(Some(next));
    }

    pub fn select_prev(&mut self, len: usize) {
        if len == 0 {
            self.table.select(None);
            self.scroll = self.scroll.position(0);
            return;
        }
        let prev = self.table.selected().map_or(0, |i| i.saturating_sub(1));
        self.select(Some(prev));
    }

    /// Selected row when the panel is focused and has at least one row.
    pub fn selected_if_focused(&self, is_focused: bool, len: usize) -> Option<usize> {
        (is_focused && len > 0).then(|| self.selected()).flatten()
    }

    /// Handle `SelectNext` / `SelectPrev` / `SelectAt` for a focused non-empty table.
    pub fn handle_row_select(&mut self, action: &Action, is_focused: bool, len: usize) -> bool {
        match action {
            Action::SelectAt(x, y) if is_focused && len > 0 => self.select_at(*x, *y, len),
            Action::SelectNext if is_focused && len > 0 => {
                self.select_next(len);
                true
            }
            Action::SelectPrev if is_focused && len > 0 => {
                self.select_prev(len);
                true
            }
            _ => false,
        }
    }

    /// The area's first line is the header: every table drawn here has a one-line header and
    /// no block. A taller header would shift every click by its extra lines.
    fn select_at(&mut self, x: u16, y: u16, len: usize) -> bool {
        let area = self.area;
        if !area.contains(Position::new(x, y)) || y == area.y {
            return false;
        }
        let index = self.table.offset() + usize::from(y - area.y - 1);
        if index >= len {
            return false;
        }
        self.select(Some(index));
        true
    }

    fn clamp(&mut self, len: usize) {
        if len == 0 {
            self.select(None);
            return;
        }
        let selected = self.table.selected().unwrap_or(0).min(len - 1);
        self.select(Some(selected));
    }

    fn select(&mut self, selected: Option<usize>) {
        self.table.select(selected);
        self.scroll = self.scroll.position(selected.unwrap_or(0));
    }
}

/// Table body + vertical scrollbar (1-col). Selection chrome is applied here.
///
/// Caller builds header / rows / constraints (and optional `column_spacing`).
/// Adjacent UI (charts, summaries, detail overlays) stays outside this helper.
/// Selectable-table scrollbar thumb is always [`theme::accent_style`].
/// Returns the table so callers may retain its owned rows between redraws.
pub fn render_selectable_table<'a>(
    frame: &mut Frame,
    area: Rect,
    table: Table<'a>,
    table_state: &mut SelectableTableState,
    is_focused: bool,
) -> Table<'a> {
    if area.width == 0 || area.height == 0 {
        return table;
    }

    let table = table
        .row_highlight_style(theme::selected_row_style(is_focused))
        .highlight_symbol("▶ ");

    let [tbl_area, sb_area] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    table_state.area = tbl_area;

    frame.render_stateful_widget(&table, tbl_area, table_state.table_mut());
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .style(theme::dim_style())
            .thumb_style(theme::accent_style()),
        sb_area,
        table_state.scroll_mut(),
    );
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TC-133: selection bounds — select_next stops at the last row, reset_len
    /// clamps a stale selection to the new length, and len=0 clears selection.
    #[test]
    fn selectable_table_state_bounds() {
        let mut st = SelectableTableState::default();

        // select_next from no selection enters row 0, then stops at the end.
        for _ in 0..10 {
            st.select_next(5);
        }
        assert_eq!(st.selected(), Some(4));
        st.select_prev(5);
        assert_eq!(st.selected(), Some(3));

        // Shrinking reset_len clamps the stale selection.
        st.reset_len(2);
        assert_eq!(st.selected(), Some(1));

        // Empty reset_len and navigation on an empty table deselect cleanly.
        st.reset_len(0);
        assert_eq!(st.selected(), None);
        st.select_next(0);
        st.select_prev(0);
        assert_eq!(st.selected(), None);
    }

    /// TC-377: a click selects the row drawn under it; the header line, the empty space below
    /// the rows and an unfocused table ignore it.
    #[test]
    fn click_selects_row_under_cell() {
        use ratatui::widgets::Row;
        let mut st = SelectableTableState::default();
        st.reset_len(3);
        let table = Table::new(
            [Row::new(["a"]), Row::new(["b"]), Row::new(["c"])],
            [Constraint::Fill(1)],
        )
        .header(Row::new(["H"]));
        crate::test_support::render_to_string(20, 6, |f| {
            render_selectable_table(f, f.area(), table, &mut st, true);
        });

        assert!(st.handle_row_select(&Action::SelectAt(2, 2), true, 3));
        assert_eq!(st.selected(), Some(1), "line 2 draws row b");
        assert!(
            !st.handle_row_select(&Action::SelectAt(2, 0), true, 3),
            "header"
        );
        assert!(
            !st.handle_row_select(&Action::SelectAt(2, 4), true, 3),
            "below the rows"
        );
        assert!(
            !st.handle_row_select(&Action::SelectAt(2, 3), false, 3),
            "unfocused"
        );
        assert_eq!(st.selected(), Some(1));
    }

    /// TC-379: on a table scrolled past its first rows a click selects the row drawn under it,
    /// not the row at that position from the top.
    #[test]
    fn click_on_scrolled_table_adds_offset() {
        use ratatui::widgets::Row;
        let len = 20;
        let mut st = SelectableTableState::default();
        st.reset_len(len);
        for _ in 0..len {
            st.select_next(len);
        }
        let table = Table::new(
            (0..len).map(|i| Row::new([format!("r{i}")])),
            [Constraint::Fill(1)],
        )
        .header(Row::new(["H"]));
        let lines = crate::test_support::render_to_lines(20, 6, |f| {
            render_selectable_table(f, f.area(), table, &mut st, true);
        });
        let (x, y) = crate::test_support::find_text(&lines, "r17").expect("r17 drawn");

        assert!(st.handle_row_select(&Action::SelectAt(x, y), true, len));
        assert_eq!(st.selected(), Some(17));
    }
}
