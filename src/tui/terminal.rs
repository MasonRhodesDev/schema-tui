use anyhow::Result;
use crossterm::{
    cursor::Show,
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};

static SCREEN_THREAD: Mutex<Option<ThreadId>> = Mutex::new(None);
static EXITS_WATCHED: Mutex<bool> = Mutex::new(false);

pub(super) struct TerminalSession;

impl TerminalSession {
    pub(super) fn start() -> Result<Self> {
        watch_exits()?;
        *lock(&SCREEN_THREAD) = Some(thread::current().id());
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn restore() {
    let screen_thread = lock(&SCREEN_THREAD).take();
    if screen_thread.is_some() {
        disable_raw_mode().ok();
        execute!(io::stdout(), LeaveAlternateScreen, Show).ok();
    }
}

fn watch_exits() -> Result<()> {
    let mut watched = lock(&EXITS_WATCHED);
    if !*watched {
        #[cfg(unix)]
        watch_signals()?;
        let report_panic = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let ends_the_screen = *lock(&SCREEN_THREAD) == Some(thread::current().id());
            if ends_the_screen || cfg!(panic = "abort") {
                restore();
            }
            report_panic(info);
        }));
        *watched = true;
    }
    Ok(())
}

#[cfg(unix)]
fn watch_signals() -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    use std::sync::mpsc::channel;
    use std::time::Duration;

    const RESTORE_LIMIT: Duration = Duration::from_millis(500);

    let mut signals = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    thread::Builder::new().spawn(move || {
        for signal in signals.forever() {
            let (restored, wait_until_restored) = channel();
            let restoring = thread::Builder::new().spawn(move || {
                restore();
                restored.send(()).ok();
            });
            if restoring.is_ok() {
                wait_until_restored.recv_timeout(RESTORE_LIMIT).ok();
            }
            signal_hook::low_level::emulate_default_handler(signal).ok();
        }
    })?;
    Ok(())
}
