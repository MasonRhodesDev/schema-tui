#![cfg(unix)]

use nix::pty::{openpty, Winsize};
use nix::sys::signal::{kill, signal, SigHandler, Signal};
use nix::sys::termios::{tcflow, tcgetattr, FlowArg, LocalFlags, Termios};
use nix::sys::wait::{waitpid, WaitStatus};
use nix::unistd::{fork, ForkResult, Pid};
use schema_tui::{SchemaParser, SchemaTUI, SchemaTUIBuilder};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::{sleep, spawn, JoinHandle};
use std::time::{Duration, Instant};

const CHILD_MODE: &str = "SCHEMA_TUI_TEST_CHILD_MODE";
const ENTER_ALTERNATE_SCREEN: &str = "\u{1b}[?1049h";
const LEAVE_ALTERNATE_SCREEN: &str = "\u{1b}[?1049l";
const SHOW_CURSOR: &str = "\u{1b}[?25h";
const PANIC_MESSAGE: &str = "change handler panicked on purpose";
const FORKED_CHILD: &str = "forked child ";
const FORKED_CHILD_LIMIT: Duration = Duration::from_secs(5);
const ENDING_SIGNALS: [Signal; 3] = [Signal::SIGTERM, Signal::SIGHUP, Signal::SIGINT];
const BLOCKED_MESSAGE: &str = "blocked on purpose";

const SCHEMA: &str = r#"{
    "version": "1.0",
    "sections": [
        {
            "id": "general",
            "title": "General",
            "fields": [
                { "id": "enabled", "label": "Enabled", "description": "Toggle", "type": "boolean", "default": true, "ui_widget": "toggle" }
            ]
        }
    ]
}"#;

fn build_screen() -> SchemaTUI {
    SchemaTUIBuilder::new()
        .schema(SchemaParser::from_string(SCHEMA).unwrap())
        .build()
        .unwrap()
}

struct PanicsOnDrop;

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        panic!("second panic on purpose");
    }
}

#[test]
#[ignore = "runs as the child process of the other tests in this file"]
fn child() {
    let mode = std::env::var(CHILD_MODE).unwrap();
    for ending_signal in ENDING_SIGNALS {
        unsafe { signal(ending_signal, SigHandler::SigDfl) }.unwrap();
    }
    let mut tui = build_screen();
    match mode.as_str() {
        "panic" => tui.on_change(|_, _| panic!("{PANIC_MESSAGE}")),
        "block" => tui.on_change(|_, _| block()),
        "worker panic" => tui.on_change(|_, _| {
            spawn(|| panic!("{PANIC_MESSAGE}")).join().unwrap_err();
        }),
        "double worker panic" => tui.on_change(|_, _| {
            spawn(|| {
                let _second = PanicsOnDrop;
                panic!("{PANIC_MESSAGE}");
            })
            .join()
            .unwrap_err();
        }),
        "forked exit" => tui.on_change(|_, _| {
            let status = wait_for_forked_child(|| unsafe { libc::exit(7) });
            assert!(matches!(status, WaitStatus::Exited(_, 7)));
        }),
        "forked abort" => tui.on_change(|_, _| {
            let status = wait_for_forked_child(|| std::process::abort());
            assert!(matches!(
                status,
                WaitStatus::Signaled(_, Signal::SIGABRT, _)
            ));
        }),
        "forked panic" => tui.on_change(|_, _| {
            wait_for_forked_child(|| panic!("{PANIC_MESSAGE}"));
        }),
        "forked signals" => tui.on_change(|_, _| signals_end_forked_children()),
        "panic beside the screen" => {
            let (changed, wait_for_change) = channel();
            spawn(move || {
                let mut tui = build_screen();
                tui.on_change(move |_, _| changed.send(()).unwrap());
                tui.run().unwrap();
            });
            wait_for_change.recv().unwrap();
            panic!("{PANIC_MESSAGE}");
        }
        _ => {}
    }
    tui.run().unwrap();
    if mode == "twice" {
        build_screen().run().unwrap();
    }
    if mode == "forked signals later" {
        signals_end_forked_children();
    }
    if mode == "forked screen" {
        match unsafe { fork() }.unwrap() {
            ForkResult::Child => {
                end_after(FORKED_CHILD_LIMIT);
                build_screen().run().unwrap();
                unsafe { libc::_exit(0) }
            }
            ForkResult::Parent { child } => {
                println!("{FORKED_CHILD}{child}.");
                let status = waitpid(child, None).unwrap();
                assert!(matches!(
                    status,
                    WaitStatus::Signaled(_, Signal::SIGTERM, _)
                ));
            }
        }
    }
    if mode == "linger" {
        block();
    }
}

fn end_after(limit: Duration) {
    unsafe { libc::alarm(limit.as_secs() as u32) };
}

fn wait_for_forked_child(end: fn() -> !) -> WaitStatus {
    match unsafe { fork() }.unwrap() {
        ForkResult::Child => {
            end_after(FORKED_CHILD_LIMIT);
            end()
        }
        ForkResult::Parent { child } => waitpid(child, None).unwrap(),
    }
}

fn signals_end_forked_children() {
    for signal in ENDING_SIGNALS {
        match unsafe { fork() }.unwrap() {
            ForkResult::Child => {
                end_after(FORKED_CHILD_LIMIT);
                sleep(Duration::from_secs(60));
                unsafe { libc::_exit(0) }
            }
            ForkResult::Parent { child } => {
                kill(child, signal).unwrap();
                let status = waitpid(child, None).unwrap();
                assert!(
                    matches!(status, WaitStatus::Signaled(_, ended_by, _) if ended_by == signal)
                );
            }
        }
    }
}

fn block() {
    println!("{BLOCKED_MESSAGE}");
    sleep(Duration::from_secs(60));
}

struct KilledOnDrop(Child);

impl Drop for KilledOnDrop {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

struct Session {
    child: KilledOnDrop,
    keyboard: File,
    terminal: OwnedFd,
    before: Termios,
    output: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl Session {
    fn start(mode: &str) -> Self {
        let size = Winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(&size, None).unwrap();
        let before = tcgetattr(&pty.slave).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--ignored", "--nocapture"])
            .env(CHILD_MODE, mode)
            .stdin(pty.slave.try_clone().unwrap())
            .stdout(pty.slave.try_clone().unwrap())
            .stderr(pty.slave.try_clone().unwrap())
            .spawn()
            .map(KilledOnDrop)
            .unwrap();
        let keyboard = File::from(pty.master);
        let output = Arc::new(Mutex::new(Vec::new()));
        let reader = spawn({
            let mut screen = keyboard.try_clone().unwrap();
            let output = Arc::clone(&output);
            move || {
                let mut chunk = [0; 4096];
                while let Ok(count @ 1..) = screen.read(&mut chunk) {
                    output.lock().unwrap().extend_from_slice(&chunk[..count]);
                }
            }
        });
        let session = Self {
            child,
            keyboard,
            terminal: pty.slave,
            before,
            output,
            reader,
        };
        session.wait_for("quit");
        assert!(session.is_raw());
        session
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.text().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "no {needle:?} in {}",
                self.text()
            );
            sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_second_screen(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.text().matches(ENTER_ALTERNATE_SCREEN).count() < 2 || !self.is_raw() {
            assert!(Instant::now() < deadline, "{}", self.text());
            sleep(Duration::from_millis(10));
        }
    }

    fn is_raw(&self) -> bool {
        !tcgetattr(&self.terminal)
            .unwrap()
            .local_flags
            .intersects(LocalFlags::ICANON | LocalFlags::ECHO)
    }

    fn press(&mut self, key: &str) {
        self.keyboard.write_all(key.as_bytes()).unwrap();
    }

    fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.child.0.id() as i32), signal).unwrap();
    }

    fn wait_for_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.child.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the child did not exit: {}",
                self.text()
            );
            sleep(Duration::from_millis(10));
        };
        let after = tcgetattr(&self.terminal).unwrap();
        assert_eq!(after.local_flags, self.before.local_flags);
        assert_eq!(after.input_flags, self.before.input_flags);
        assert_eq!(after.output_flags, self.before.output_flags);
        status
    }

    fn finish(mut self) -> (ExitStatus, String) {
        let status = self.wait_for_exit();
        drop(self.terminal);
        self.reader.join().unwrap();
        let text = String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned();
        assert!(text.contains(ENTER_ALTERNATE_SCREEN));
        assert!(text.contains(LEAVE_ALTERNATE_SCREEN));
        assert!(text.rfind(SHOW_CURSOR) > text.rfind("\u{1b}[?25l"));
        (status, text)
    }
}

#[test]
fn quitting_restores_the_terminal() {
    let mut session = Session::start("idle");
    session.press("q");
    let (status, _) = session.finish();
    assert!(status.success());
}

#[test]
fn a_panic_restores_the_terminal_and_shows_its_message() {
    let mut session = Session::start("panic");
    session.press(" ");
    let (status, text) = session.finish();
    assert!(!status.success());
    let (_, after_restore) = text.split_once(LEAVE_ALTERNATE_SCREEN).unwrap();
    assert!(after_restore.contains(PANIC_MESSAGE), "{text}");
}

#[test]
fn a_signal_restores_the_terminal_and_ends_the_process() {
    for signal in ENDING_SIGNALS {
        let session = Session::start("idle");
        session.signal(signal);
        let (status, _) = session.finish();
        assert_eq!(status.signal(), Some(signal as i32));
    }
}

#[test]
fn a_signal_ends_the_process_while_the_event_loop_is_blocked() {
    let mut session = Session::start("block");
    session.press(" ");
    session.wait_for(BLOCKED_MESSAGE);
    session.signal(Signal::SIGHUP);
    let (status, _) = session.finish();
    assert_eq!(status.signal(), Some(Signal::SIGHUP as i32));
}

#[test]
fn a_signal_after_the_screen_closed_still_ends_the_process() {
    let mut session = Session::start("linger");
    session.press("q");
    session.wait_for(LEAVE_ALTERNATE_SCREEN);
    session.wait_for(BLOCKED_MESSAGE);
    session.signal(Signal::SIGTERM);
    let (status, _) = session.finish();
    assert_eq!(status.signal(), Some(Signal::SIGTERM as i32));
}

#[test]
fn a_signal_restores_the_terminal_when_the_screen_opened_a_second_time() {
    let mut session = Session::start("twice");
    session.press("q");
    session.wait_for(LEAVE_ALTERNATE_SCREEN);
    session.wait_for_second_screen();
    session.signal(Signal::SIGTERM);
    let (status, _) = session.finish();
    assert_eq!(status.signal(), Some(Signal::SIGTERM as i32));
}

#[test]
fn a_signal_ends_the_process_while_terminal_output_is_stalled() {
    let mut session = Session::start("idle");
    tcflow(&session.terminal, FlowArg::TCOOFF).unwrap();
    session.press("jjjj");
    sleep(Duration::from_millis(500));
    session.signal(Signal::SIGTERM);
    let status = session.wait_for_exit();
    assert_eq!(status.signal(), Some(Signal::SIGTERM as i32));
}

#[test]
fn a_panic_on_another_thread_leaves_the_running_screen_alone() {
    let mut session = Session::start("worker panic");
    session.press(" ");
    session.wait_for(PANIC_MESSAGE);
    session.wait_for("false");
    assert!(session.is_raw());
    assert!(!session.text().contains(LEAVE_ALTERNATE_SCREEN));
    session.press("q");
    let (status, _) = session.finish();
    assert!(status.success());
}

#[test]
fn a_panic_that_ends_the_process_beside_the_screen_restores_the_terminal() {
    let mut session = Session::start("panic beside the screen");
    session.press(" ");
    let (status, text) = session.finish();
    assert_eq!(status.code(), Some(101));
    let (_, after_restore) = text.split_once(LEAVE_ALTERNATE_SCREEN).unwrap();
    assert!(after_restore.contains(PANIC_MESSAGE), "{text}");
}

#[test]
fn a_double_panic_on_another_thread_restores_the_terminal_and_aborts() {
    let mut session = Session::start("double worker panic");
    session.press(" ");
    let (status, text) = session.finish();
    assert_eq!(status.signal(), Some(Signal::SIGABRT as i32));
    let (_, after_restore) = text.split_once(LEAVE_ALTERNATE_SCREEN).unwrap();
    assert!(after_restore.contains(PANIC_MESSAGE), "{text}");
}

#[test]
fn a_forked_child_that_ends_leaves_the_running_screen_alone() {
    for mode in [
        "forked exit",
        "forked abort",
        "forked panic",
        "forked signals",
    ] {
        let mut session = Session::start(mode);
        session.press(" ");
        session.wait_for("false");
        assert!(session.is_raw(), "{mode}");
        assert!(!session.text().contains(LEAVE_ALTERNATE_SCREEN), "{mode}");
        assert!(!session.text().contains(SHOW_CURSOR), "{mode}");
        session.press("q");
        let (status, _) = session.finish();
        assert!(status.success(), "{mode}");
    }
}

#[test]
fn a_signal_ends_a_child_forked_after_the_screen_closed() {
    let mut session = Session::start("forked signals later");
    session.press("q");
    let (status, _) = session.finish();
    assert!(status.success());
}

#[test]
fn a_signal_restores_the_terminal_and_ends_a_forked_child_with_its_own_screen() {
    let mut session = Session::start("forked screen");
    session.press("q");
    session.wait_for_second_screen();
    session.wait_for(FORKED_CHILD);
    let text = session.text();
    let (_, after) = text.split_once(FORKED_CHILD).unwrap();
    let child = after.split('.').next().unwrap().parse().unwrap();
    kill(Pid::from_raw(child), Signal::SIGTERM).unwrap();
    let (status, text) = session.finish();
    assert!(status.success());
    assert_eq!(text.matches(LEAVE_ALTERNATE_SCREEN).count(), 2);
}
