use anyhow::Result;
use crossterm::{
    cursor::Show,
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};

struct Screen {
    thread: ThreadId,
    kept_reports: Vec<String>,
}

static SCREEN: Mutex<Option<Screen>> = Mutex::new(None);
static SCREEN_PROCESS: AtomicU32 = AtomicU32::new(0);
static EXITS_WATCHED: Mutex<bool> = Mutex::new(false);

pub(super) struct TerminalSession;

impl TerminalSession {
    pub(super) fn start() -> Result<Self> {
        watch_exits()?;
        *lock(&SCREEN) = Some(Screen {
            thread: thread::current().id(),
            kept_reports: Vec::new(),
        });
        SCREEN_PROCESS.store(std::process::id(), Ordering::Release);
        let session = Self;
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(session)
    }

    pub(super) fn draw_while_open(&self, draw: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let _output = io::stdout().lock();
        if lock(&SCREEN).is_none() {
            return Ok(());
        }
        draw()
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
    let closed = lock(&SCREEN).take();
    if let Some(screen) = closed {
        disable_raw_mode().ok();
        execute!(io::stdout(), LeaveAlternateScreen, Show).ok();
        for report in screen.kept_reports {
            writeln!(io::stderr(), "{report}").ok();
        }
    }
}

fn keep_report_until_closed(report: String) -> bool {
    match lock(&SCREEN).as_mut() {
        Some(screen) if screen.thread != thread::current().id() => {
            if io::stderr().is_terminal() {
                screen.kept_reports.push(report);
            }
            true
        }
        _ => false,
    }
}

fn watch_exits() -> Result<()> {
    let mut watched = lock(&EXITS_WATCHED);
    if !*watched {
        #[cfg(unix)]
        process_end::watch()?;
        let report_panic = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if cfg!(panic = "abort") || !keep_report_until_closed(info.to_string()) {
                restore();
            }
            report_panic(info);
        }));
        *watched = true;
    }
    Ok(())
}

#[cfg(unix)]
mod process_end {
    use super::{lock, restore, SCREEN, SCREEN_PROCESS};
    use anyhow::{ensure, Result};
    use signal_hook::consts::{SIGABRT, SIGHUP, SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;
    use signal_hook::low_level::{emulate_default_handler, register};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    const RESTORE_LIMIT: Duration = Duration::from_millis(500);
    const ABORT_LIMIT: Duration = Duration::from_millis(1000);
    const POLL_INTERVAL: Duration = Duration::from_millis(1);

    static RESTORED_FOR_ABORT: AtomicBool = AtomicBool::new(false);

    pub(super) fn watch() -> Result<()> {
        let mut signals = Signals::new([SIGABRT, SIGHUP, SIGINT, SIGTERM])?;
        thread::Builder::new().spawn(move || {
            for signal in signals.forever() {
                restore_within_limit();
                if signal == SIGABRT {
                    RESTORED_FOR_ABORT.store(true, Ordering::Release);
                } else {
                    emulate_default_handler(signal).ok();
                }
            }
        })?;
        unsafe { register(SIGABRT, finish_abort) }?;
        let registered = unsafe { libc::atexit(restore_at_exit) };
        ensure!(registered == 0, "could not register the exit handler");
        Ok(())
    }

    fn finish_abort() {
        if opened_the_screen() {
            wait_until(ABORT_LIMIT, || RESTORED_FOR_ABORT.load(Ordering::Acquire));
        }
        emulate_default_handler(SIGABRT).ok();
    }

    extern "C" fn restore_at_exit() {
        if opened_the_screen() {
            restore_within_limit();
        }
    }

    fn opened_the_screen() -> bool {
        SCREEN_PROCESS.load(Ordering::Acquire) == std::process::id()
    }

    fn restore_within_limit() {
        if lock(&SCREEN).is_none() {
            return;
        }
        if let Ok(restoring) = thread::Builder::new().spawn(restore) {
            wait_until(RESTORE_LIMIT, || restoring.is_finished());
        }
    }

    fn wait_until(limit: Duration, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() && started.elapsed() < limit {
            thread::sleep(POLL_INTERVAL);
        }
    }
}
