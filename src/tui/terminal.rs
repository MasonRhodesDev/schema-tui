use anyhow::Result;
use crossterm::{
    cursor::Show,
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

static IN_USE: AtomicBool = AtomicBool::new(false);
static EXITS_WATCHED: Mutex<bool> = Mutex::new(false);

pub(super) struct TerminalSession;

impl TerminalSession {
    pub(super) fn start() -> Result<Self> {
        watch_exits()?;
        IN_USE.store(true, Ordering::SeqCst);
        let session = Self;
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(session)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    if IN_USE.swap(false, Ordering::SeqCst) {
        disable_raw_mode().ok();
        execute!(io::stdout(), LeaveAlternateScreen, Show).ok();
    }
}

fn watch_exits() -> Result<()> {
    let mut watched = EXITS_WATCHED.lock().unwrap_or_else(PoisonError::into_inner);
    if !*watched {
        #[cfg(unix)]
        watch_signals()?;
        let report_panic = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            report_panic(info);
        }));
        *watched = true;
    }
    Ok(())
}

#[cfg(unix)]
fn watch_signals() -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

    let mut signals = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    std::thread::Builder::new().spawn(move || {
        for signal in signals.forever() {
            restore();
            signal_hook::low_level::emulate_default_handler(signal).ok();
        }
    })?;
    Ok(())
}
