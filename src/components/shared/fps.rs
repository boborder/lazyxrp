use std::time::Instant;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::Span,
    widgets::Paragraph,
};

/// Events per second over a rolling one-second window.
#[derive(Debug, Clone, PartialEq)]
struct Rate {
    since: Instant,
    count: u32,
    per_second: f64,
}

impl Rate {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            count: 0,
            per_second: 0.0,
        }
    }

    /// Count one event; `true` when the window closed and `per_second` changed.
    fn note(&mut self) -> bool {
        self.count += 1;
        let now = Instant::now();
        let elapsed = (now - self.since).as_secs_f64();
        if elapsed >= 1.0 {
            self.per_second = self.count as f64 / elapsed;
            self.since = now;
            self.count = 0;
            return true;
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FpsCounter {
    ticks: Rate,
    frames: Rate,
}

impl Default for FpsCounter {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            ticks: Rate::new(now),
            frames: Rate::new(now),
        }
    }
}

impl FpsCounter {
    /// Count one `Tick`; `true` when the tick-rate label should refresh.
    pub fn note_tick(&mut self) -> bool {
        self.ticks.note()
    }

    /// Count one drawn frame; `true` when the FPS label should refresh.
    pub fn note_frame(&mut self) -> bool {
        self.frames.note()
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let [top, _] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let message = format!(
            "{:.2} ticks/sec, {:.2} FPS",
            self.ticks.per_second, self.frames.per_second
        );
        let span = Span::styled(message, Style::new().dim());
        let paragraph = Paragraph::new(span).right_aligned();
        frame.render_widget(paragraph, top);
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
            ticks: Rate::new(then),
            frames: Rate::new(then),
        }
    }

    fn label(fps: &FpsCounter) -> String {
        crate::test_support::render_to_string(40, 1, |f| {
            fps.draw(f, f.area());
        })
    }

    /// TC-103: FPS overlay counts actual draws, not ticks alone.
    #[test]
    fn render_counts_frames_but_tick_alone_does_not() {
        let mut fps = counter_two_seconds_old();
        assert!(fps.note_tick());
        assert!(
            label(&fps).contains("0.00 FPS"),
            "tick must not count as a frame"
        );
        assert!(fps.note_frame());
        assert!(label(&fps).contains("0.50 FPS"), "{}", label(&fps));
    }

    /// TC-104: tick-rate label refreshes after a one-second measurement window.
    #[test]
    fn tick_rate_updates_after_one_second_window() {
        let mut fps = counter_two_seconds_old();
        fps.ticks.count = 7;
        assert!(fps.note_tick());
        assert!(label(&fps).contains("4.00 ticks/sec"), "{}", label(&fps));
    }
}
