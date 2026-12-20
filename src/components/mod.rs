use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::{Frame, layout::Rect};
use tokio::sync::mpsc::UnboundedSender;

use crate::{action::Action, config::Config, tui::Event};

pub mod panels;
pub mod shared;
pub mod tabs;

/// A visual, interactive element driven by the main loop: receives events, updates state, renders.
pub trait Component {
    fn register_action_handler(&mut self, _tx: UnboundedSender<Action>) -> color_eyre::Result<()> {
        Ok(())
    }
    fn register_config_handler(&mut self, _config: Arc<Config>) -> color_eyre::Result<()> {
        Ok(())
    }
    /// One-time setup after handlers are registered.
    fn init(&mut self) -> color_eyre::Result<()> {
        Ok(())
    }
    /// Map an event to an action; the default forwards key events to [`Self::on_key_event`].
    fn on_event(&mut self, event: Option<&Event>) -> color_eyre::Result<Option<Action>> {
        let action = match event {
            Some(Event::Key(key_event)) => self.on_key_event(*key_event)?,
            _ => None,
        };
        Ok(action)
    }
    fn on_key_event(&mut self, _key: KeyEvent) -> color_eyre::Result<Option<Action>> {
        Ok(None)
    }
    fn update(&mut self, _action: &Action) -> color_eyre::Result<Option<Action>> {
        Ok(None)
    }
    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()>;
}

/// Index of the area holding the cell: tab containers map a mouse `FocusAt` to a focus slot.
pub(crate) fn area_at(areas: &[Rect], column: u16, row: u16) -> Option<usize> {
    areas
        .iter()
        .position(|a| a.contains(ratatui::layout::Position::new(column, row)))
}

/// Apply `FocusNext`/`FocusPrev` (over `n` slots) or a hit `FocusAt` to `focus`; true when changed.
pub(crate) fn cycle_focus(action: &Action, focus: &mut usize, n: usize, areas: &[Rect]) -> bool {
    match action {
        Action::FocusNext => *focus = (*focus + 1) % n,
        Action::FocusPrev => *focus = (*focus + n - 1) % n,
        Action::FocusAt(x, y) => match area_at(areas, *x, *y) {
            Some(i) => *focus = i,
            None => return false,
        },
        _ => return false,
    }
    true
}

/// Fan `action` out to every child. The first emitted action is returned; further ones go out
/// on `tx`, so no sibling is skipped (or its output dropped) because an earlier one answered.
pub(crate) fn update_children(
    children: &mut [&mut dyn Component],
    action: &Action,
    tx: Option<&UnboundedSender<Action>>,
) -> color_eyre::Result<Option<Action>> {
    let mut first = None;
    for child in children {
        match (child.update(action)?, &first) {
            (Some(a), None) => first = Some(a),
            (Some(a), Some(_)) => {
                if let Some(tx) = tx {
                    let _ = tx.send(a);
                }
            }
            (None, _) => {}
        }
    }
    Ok(first)
}
