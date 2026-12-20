use std::{
    io::{Stdout, stdout},
    time::Duration,
};

use crossterm::{
    cursor,
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event as CrosstermEvent, EventStream, KeyEvent, KeyEventKind, MouseButton, MouseEvent,
        MouseEventKind,
    },
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use futures::{FutureExt, StreamExt};
use ratatui::backend::CrosstermBackend as Backend;
use tokio::{
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinHandle,
    time::interval,
};
use tokio_util::sync::CancellationToken;
use tracing::error;

#[derive(Debug)]
pub enum Event {
    Error,
    Tick,
    Key(KeyEvent),
    Paste(String),
    Resize(u16, u16),
    /// Left click or wheel only, and only with `mouse = true`.
    Mouse(MouseEvent),
}

pub struct Tui {
    pub terminal: ratatui::Terminal<Backend<Stdout>>,
    pub task: JoinHandle<()>,
    pub cancellation_token: CancellationToken,
    pub event_rx: UnboundedReceiver<Event>,
    pub event_tx: UnboundedSender<Event>,
    pub tick_rate: f64,
    pub mouse: bool,
}

impl Tui {
    pub fn new() -> color_eyre::Result<Self> {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        Ok(Self {
            terminal: ratatui::Terminal::new(Backend::new(stdout()))?,
            task: tokio::spawn(async {}),
            cancellation_token: CancellationToken::new(),
            event_rx,
            event_tx,
            tick_rate: 4.0,
            mouse: false,
        })
    }

    pub fn tick_rate(mut self, tick_rate: f64) -> Self {
        self.tick_rate = tick_rate;
        self
    }

    pub fn mouse(mut self, mouse: bool) -> Self {
        self.mouse = mouse;
        self
    }

    pub fn start(&mut self) {
        let _ = self.stop();
        self.cancellation_token = CancellationToken::new();
        let event_loop = Self::event_loop(
            self.event_tx.clone(),
            self.cancellation_token.clone(),
            self.tick_rate,
        );
        self.task = tokio::spawn(event_loop);
    }

    async fn event_loop(
        event_tx: UnboundedSender<Event>,
        cancellation_token: CancellationToken,
        tick_rate: f64,
    ) {
        let mut event_stream = EventStream::new();
        let mut tick_interval = interval(Duration::from_secs_f64(1.0 / tick_rate));
        // After a suspend (Ctrl-Z) or a stall, do not burst the missed ticks.
        tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            let event = tokio::select! {
                _ = cancellation_token.cancelled() => {
                    break;
                }
                _ = tick_interval.tick() => Event::Tick,
                crossterm_event = event_stream.next().fuse() => match crossterm_event {
                    Some(Ok(event)) => match event {
                        CrosstermEvent::Key(key) if key.kind == KeyEventKind::Press => Event::Key(key),
                        CrosstermEvent::Paste(text) => Event::Paste(text),
                        CrosstermEvent::Resize(x, y) => Event::Resize(x, y),
                        // Capture reports every pointer move; forwarding them would redraw on each one.
                        CrosstermEvent::Mouse(m)
                            if matches!(
                                m.kind,
                                MouseEventKind::Down(MouseButton::Left)
                                    | MouseEventKind::ScrollUp
                                    | MouseEventKind::ScrollDown
                            ) =>
                        {
                            Event::Mouse(m)
                        }
                        _ => continue,
                    }
                    Some(Err(e)) => {
                        // The variant carries no payload, so log the cause here; the app just
                        // keeps running on the next event.
                        error!(?e, "terminal event stream error");
                        Event::Error
                    }
                    None => break,
                },
            };
            if event_tx.send(event).is_err() {
                break;
            }
        }
        cancellation_token.cancel();
    }

    pub fn stop(&self) -> color_eyre::Result<()> {
        self.cancel();
        if self.task.is_finished() {
            return Ok(());
        }
        // Avoid blocking an async runtime worker thread with a sleep loop.
        // If we're outside tokio, it's safe to sleep briefly and wait.
        if tokio::runtime::Handle::try_current().is_err() {
            for _ in 0..50 {
                if self.task.is_finished() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if !self.task.is_finished() {
            self.task.abort();
        }
        Ok(())
    }
    /// Raw mode + alternate screen only. Call [`Tui::start`] afterwards: components may query
    /// the terminal over stdin during `init` (ratatui-image `Picker::from_query_stdio`), and a
    /// running `EventStream` would steal those replies, leaving the picker's reader thread
    /// blocked on stdin, where it later swallows user keystrokes.
    pub fn enter(&mut self) -> color_eyre::Result<()> {
        crossterm::terminal::enable_raw_mode()?;
        crossterm::execute!(
            stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            cursor::Hide
        )?;
        if self.mouse {
            crossterm::execute!(stdout(), EnableMouseCapture)?;
        }
        Ok(())
    }

    pub fn exit(&mut self) -> color_eyre::Result<()> {
        self.stop()?;
        if crossterm::terminal::is_raw_mode_enabled()? {
            self.terminal.flush()?;
            crossterm::execute!(
                stdout(),
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen,
                cursor::Show
            )?;
            crossterm::terminal::disable_raw_mode()?;
        }
        Ok(())
    }

    pub fn cancel(&self) {
        self.cancellation_token.cancel();
    }

    pub fn suspend(&mut self) -> color_eyre::Result<()> {
        self.exit()?;
        #[cfg(not(windows))]
        {
            // SAFETY: `raise` has no memory-safety preconditions; SIGTSTP stops the process
            // until the shell resumes it.
            if unsafe { libc::raise(libc::SIGTSTP) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(())
    }

    pub fn resume(&mut self) -> color_eyre::Result<()> {
        self.enter()?;
        self.start();
        Ok(())
    }

    pub async fn next_event(&mut self) -> Option<Event> {
        self.event_rx.recv().await
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        // Security/stability (S-006): never panic in Drop — a panic during drop
        // would leave the terminal in raw mode and skip cleanup of alternate screen.
        if let Err(e) = self.exit() {
            eprintln!("lazyxrp: failed to restore terminal on exit: {e}");
        }
    }
}
