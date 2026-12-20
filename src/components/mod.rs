use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::{
    Frame,
    layout::{Rect, Size},
};
use tokio::sync::mpsc::UnboundedSender;

use crate::{action::Action, config::Config, tui::Event};

pub mod panels;
pub mod shared;
pub mod tabs;

/// `Component` is a trait that represents a visual and interactive element of the user interface.
///
/// Implementors of this trait can be registered with the main application loop and will be able to
/// receive events, update state, and be rendered on the screen.
pub trait Component {
    /// Register an action handler that can send actions for processing if necessary.
    ///
    /// # Arguments
    ///
    /// * `tx` - An unbounded sender that can send actions.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<()>`] - An Ok result or an error.
    fn register_action_handler(&mut self, tx: UnboundedSender<Action>) -> color_eyre::Result<()> {
        let _ = tx; // silence rustc unused-variable in the default impl
        Ok(())
    }
    /// Register a configuration handler that provides configuration settings if necessary.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration settings.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<()>`] - An Ok result or an error.
    fn register_config_handler(&mut self, config: Arc<Config>) -> color_eyre::Result<()> {
        let _ = config; // silence rustc unused-variable in the default impl
        Ok(())
    }
    /// Initialize the component with a specified area if necessary.
    ///
    /// # Arguments
    ///
    /// * `area` - Rectangular area to initialize the component within.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<()>`] - An Ok result or an error.
    fn init(&mut self, area: Size) -> color_eyre::Result<()> {
        let _ = area; // silence rustc unused-variable in the default impl
        Ok(())
    }
    /// Handle incoming events and produce actions if necessary.
    ///
    /// # Arguments
    ///
    /// * `event` - An optional event to be processed.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<Option<Action>>`] - An action to be processed or none.
    fn on_event(&mut self, event: Option<&Event>) -> color_eyre::Result<Option<Action>> {
        let action = match event {
            Some(Event::Key(key_event)) => self.on_key_event(*key_event)?,
            _ => None,
        };
        Ok(action)
    }
    /// Handle key events and produce actions if necessary.
    ///
    /// # Arguments
    ///
    /// * `key` - A key event to be processed.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<Option<Action>>`] - An action to be processed or none.
    fn on_key_event(&mut self, key: KeyEvent) -> color_eyre::Result<Option<Action>> {
        let _ = key; // silence rustc unused-variable in the default impl
        Ok(None)
    }
    /// Update the state of the component based on a received action.
    ///
    /// # Arguments
    ///
    /// * `action` - An action that may modify the state of the component.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<Option<Action>>`] - An action to be processed or none.
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        let _ = action; // silence rustc unused-variable in the default impl
        Ok(None)
    }
    /// Render the component on the screen. (REQUIRED)
    ///
    /// # Arguments
    ///
    /// * `frame` - A frame used for rendering.
    /// * `area` - The area in which the component should be drawn.
    ///
    /// # Returns
    ///
    /// * [`color_eyre::Result<()>`] - An Ok result or an error.
    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()>;
}

/// Index of the area holding the cell: tab containers map a mouse `FocusAt` to a focus slot.
pub(crate) fn area_at(areas: &[Rect], column: u16, row: u16) -> Option<usize> {
    areas
        .iter()
        .position(|a| a.contains(ratatui::layout::Position::new(column, row)))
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
