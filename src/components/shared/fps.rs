use std::time::Instant;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::Span,
    widgets::Paragraph,
};

use crate::action::Action;
use crate::components::Component;

#[derive(Debug, Clone, PartialEq)]
pub struct FpsCounter {
    last_tick_update: Instant,
    tick_count: u32,
    ticks_per_second: f64,

    last_frame_update: Instant,
    frame_count: u32,
    frames_per_second: f64,
}

impl Default for FpsCounter {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            last_tick_update: now,
            tick_count: 0,
            ticks_per_second: 0.0,
            last_frame_update: now,
            frame_count: 0,
            frames_per_second: 0.0,
        }
    }
}

impl FpsCounter {
    /// Returns `true` when the on-screen tick-rate label should refresh.
    fn app_tick(&mut self) -> bool {
        self.tick_count += 1;
        let now = Instant::now();
        let elapsed = (now - self.last_tick_update).as_secs_f64();
        if elapsed >= 1.0 {
            self.ticks_per_second = self.tick_count as f64 / elapsed;
            self.last_tick_update = now;
            self.tick_count = 0;
            return true;
        }
        false
    }

    /// Count one drawn frame; returns `true` when the on-screen FPS label should refresh.
    pub fn note_frame(&mut self) -> bool {
        self.frame_count += 1;
        let now = Instant::now();
        let elapsed = (now - self.last_frame_update).as_secs_f64();
        if elapsed >= 1.0 {
            self.frames_per_second = self.frame_count as f64 / elapsed;
            self.last_frame_update = now;
            self.frame_count = 0;
            return true;
        }
        false
    }

    /// Update tick counter; `true` if the tick-rate label text changed.
    pub fn note_action(&mut self, action: &Action) -> bool {
        match action {
            Action::Tick => self.app_tick(),
            _ => false,
        }
    }
}

impl Component for FpsCounter {
    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        let _ = self.note_action(action);
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        let [top, _] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let message = format!(
            "{:.2} ticks/sec, {:.2} FPS",
            self.ticks_per_second, self.frames_per_second
        );
        let span = Span::styled(message, Style::new().dim());
        let paragraph = Paragraph::new(span).right_aligned();
        frame.render_widget(paragraph, top);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Both measurement windows opened 2 s ago, so the next event closes them deterministically.
    fn counter_two_seconds_old() -> FpsCounter {
        let then = Instant::now() - Duration::from_secs(2);
        FpsCounter {
            last_tick_update: then,
            last_frame_update: then,
            ..FpsCounter::default()
        }
    }

    fn label(fps: &mut FpsCounter) -> String {
        crate::test_support::render_to_string(40, 1, |f| {
            fps.draw(f, f.area()).expect("draw");
        })
    }

    /// TC-103: FPS overlay counts actual draws, not ticks alone.
    #[test]
    fn render_counts_frames_but_tick_alone_does_not() {
        let mut fps = counter_two_seconds_old();
        assert!(fps.note_action(&Action::Tick));
        assert!(
            label(&mut fps).contains("0.00 FPS"),
            "tick must not count as a frame"
        );
        assert!(fps.note_frame());
        assert!(label(&mut fps).contains("0.50 FPS"), "{}", label(&mut fps));
    }

    /// TC-104: tick-rate label refreshes after a one-second measurement window.
    #[test]
    fn tick_rate_updates_after_one_second_window() {
        let mut fps = FpsCounter {
            tick_count: 7,
            ..counter_two_seconds_old()
        };
        assert!(fps.note_action(&Action::Tick));
        assert!(
            label(&mut fps).contains("4.00 ticks/sec"),
            "{}",
            label(&mut fps)
        );
    }
}
