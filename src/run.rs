//! `overdue run`: starts a job for a scheduler and writes down how it went.
//!
//! The job comes first. When something here goes wrong, such as a full disk, the job runs all
//! the same and the trouble is only mentioned.

use crate::record::{End, Locked, Record, Run, Store};
use jiff::Timestamp;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Like `eprintln!`, which ends the program when nobody listens. The job must run even then.
macro_rules! say {
    ($($text:tt)*) => {
        let _ = writeln!(std::io::stderr(), $($text)*);
    };
}

#[derive(Clone, Debug)]
pub struct Options {
    pub name: String,
    pub command: Vec<OsString>,
    pub every: Option<Duration>,
    pub timeout: Option<Duration>,
    pub retries: u32,
    pub wait: Duration,
    /// Exit codes that mean it worked.
    pub ok: Vec<std::ops::RangeInclusive<i32>>,
    /// Pass on what it prints as it comes.
    pub show: bool,
    /// Do not write down what it prints.
    pub no_output: bool,
}

/// `0,24` or `0-7`.
pub fn codes(text: &str) -> Result<std::ops::RangeInclusive<i32>, String> {
    let number = |t: &str| t.parse::<i32>().ok().filter(|n| *n >= 0);
    let (from, to) = text.split_once('-').unwrap_or((text, text));
    match (number(from), number(to)) {
        (Some(from), Some(to)) if from <= to => Ok(from..=to),
        _ => Err("write exit codes as 0,24 or 0-7".into()),
    }
}

/// What the shells and `timeout` use, so that nobody has to learn new numbers.
const TIMED_OUT: i32 = 124;
const CANNOT_START: i32 = 126;
const NOT_FOUND: i32 = 127;
/// "Try again later": the run before is still going.
pub const STILL_RUNNING: i32 = 75;

/// Shown when the job fails.
const TAIL: usize = 64 * 1024;
/// Written down.
const LINES: usize = 20;
const LINE: usize = 400;

/// The end of what a job printed.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    dropped: u64,
}

impl Tail {
    fn add(&mut self, more: &[u8]) {
        self.bytes.extend_from_slice(more);
        // cut now and then, not for every line
        if self.bytes.len() > 2 * TAIL {
            let extra = self.bytes.len() - TAIL;
            self.bytes.drain(..extra);
            self.dropped += extra as u64;
        }
    }

    fn lines(&self) -> Vec<String> {
        let text = String::from_utf8_lossy(&self.bytes);
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(LINES)..]
            .iter()
            .map(|l| l.chars().take(LINE).collect())
            .collect()
    }
}

/// Runs the job and returns the exit code to end with.
pub fn run(options: &Options, store: Result<Store, String>) -> i32 {
    let trouble = |what: &str, why: &str| {
        say!(
            "overdue: {what} for \"{}\" ({why}); the job runs anyway",
            options.name
        );
    };
    let mut keep = match store {
        Ok(store) => Some(store),
        Err(why) => {
            trouble("nothing can be written down", &why);
            None
        }
    };
    let mut _lock = None;
    if let Some(store) = &keep {
        match store.lock(&options.name) {
            Ok(Locked::Mine(lock)) => _lock = Some(lock),
            Ok(Locked::Taken) => {
                say!(
                    "overdue: \"{}\" is still running, so this turn is left out",
                    options.name
                );
                let _ = store.leave_out(&options.name);
                return STILL_RUNNING;
            }
            Err(why) => {
                trouble("nothing can be written down", &why);
                keep = None;
            }
        }
    }

    let begun = Timestamp::now();
    let mut record = match keep.as_ref().map(|s| s.load(&options.name)) {
        Some(Ok(Some(record))) => record,
        Some(Err(why)) => {
            trouble("the old record cannot be read and a new one is begun", &why);
            Record::new(&options.name, begun)
        }
        _ => Record::new(&options.name, begun),
    };
    if record.running.is_some() {
        // The run before never came to its end, and nobody else holds the lock.
        record.failed_in_row = record.failed_in_row.saturating_add(1);
    }
    record.every = options.every.map(|e| e.as_secs());
    record.running = Some(begun);
    if let Some(store) = &keep {
        store.none_left_out(&options.name);
        if let Err(why) = store.save(&record) {
            trouble("the start cannot be written down", &why);
        }
    }

    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        let _ = signal_hook::flag::register(signal, Arc::clone(&stop));
    }

    let clock = Instant::now();
    let mut attempt = 0;
    let (end, ok, tail) = loop {
        let (end, tail) = once(options, &stop);
        let ok = matches!(end, End::Exit(code) if options.ok.iter().any(|r| r.contains(&code)));
        if ok || attempt >= options.retries || matches!(end, End::Stopped) {
            break (end, ok, tail);
        }
        attempt += 1;
        say!(
            "overdue: \"{}\" failed ({}); try {} of {} follows",
            options.name,
            words(&end),
            attempt + 1,
            options.retries + 1
        );
        if !pause(options.wait, &stop) {
            break (End::Stopped, false, tail);
        }
    };

    if !ok {
        if !options.show {
            let mut out = std::io::stdout().lock();
            if tail.dropped > 0 {
                let _ = writeln!(out, "[{} bytes before this are left out]", tail.dropped);
            }
            let _ = out.write_all(&tail.bytes).and_then(|()| out.flush());
        }
        say!("overdue: \"{}\" failed ({})", options.name, words(&end));
    }

    let code = match &end {
        _ if ok => 0,
        End::Exit(code) => *code,
        End::Signal(n) => 128 + n,
        End::Timeout => TIMED_OUT,
        End::Stopped => 128 + 15,
        End::NotStarted(why) if why.starts_with(GONE) => NOT_FOUND,
        End::NotStarted(_) => CANNOT_START,
    };
    if let Some(store) = &keep {
        let output = if options.no_output {
            Vec::new()
        } else {
            tail.lines()
        };
        let run = Run {
            start: begun,
            seconds: clock.elapsed().as_secs(),
            end,
            ok,
        };
        record.finish(run, output);
        if let Err(why) = store.save(&record) {
            say!(
                "overdue: the end of \"{}\" cannot be written down ({why})",
                options.name
            );
        }
    }
    code
}

fn words(end: &End) -> String {
    match end {
        End::Exit(code) => format!("exit code {code}"),
        End::Signal(n) => format!("killed by signal {n}"),
        End::Timeout => "it took longer than --timeout".into(),
        End::Stopped => "told to stop".into(),
        End::NotStarted(why) => why.clone(),
    }
}

/// False when it was told to stop meanwhile.
fn pause(time: Duration, stop: &AtomicBool) -> bool {
    let clock = Instant::now();
    while clock.elapsed() < time {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(time));
    }
    !stop.load(Ordering::Relaxed)
}

const GONE: &str = "there is no program";

fn once(options: &Options, stop: &AtomicBool) -> (End, Tail) {
    let tail = Arc::new(Mutex::new(Tail::default()));
    let take = |tail: &Mutex<Tail>| {
        std::mem::take(&mut *tail.lock().unwrap_or_else(PoisonError::into_inner))
    };
    let not_started = |why: String| (End::NotStarted(why), Tail::default());
    let [program, arguments @ ..] = options.command.as_slice() else {
        return not_started("no command was given".into());
    };
    // One pipe for both, so that the lines stay in the order they were printed.
    let pipe = std::io::pipe().and_then(|(r, w)| Ok((r, w.try_clone()?, w)));
    let (mut reader, out, err) = match pipe {
        Ok(pipe) => pipe,
        Err(e) => return not_started(e.to_string()),
    };
    let mut command = Command::new(program);
    command.args(arguments).stdout(out).stderr(err);
    // A group of its own, so that everything it started can be ended with it. Not when
    // somebody sits at the keyboard: only the group in front may read from it.
    #[cfg(unix)]
    let own_group = {
        use std::io::IsTerminal;
        let own = !std::io::stdin().is_terminal();
        if own {
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        own
    };
    #[cfg(not(unix))]
    let own_group = true;
    let clock = Instant::now();
    let spawned = command.spawn();
    // The writing ends in it would keep the pipe open for ever.
    drop(command);
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || nowhere(program) => {
            return not_started(format!("{GONE} {}", program.to_string_lossy()));
        }
        Err(e) => return not_started(format!("{}: {e}", program.to_string_lossy())),
    };

    let (done, reading) = std::sync::mpsc::channel::<()>();
    let filled = Arc::clone(&tail);
    let show = options.show;
    std::thread::spawn(move || {
        let _done = done;
        let mut buffer = [0; 16 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    if show {
                        let mut out = std::io::stdout().lock();
                        let _ = out.write_all(&buffer[..n]).and_then(|()| out.flush());
                    }
                    filled
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .add(&buffer[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });

    let mut nap = Duration::from_millis(2);
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break ended(status),
            Ok(None) => {}
            Err(e) => break End::NotStarted(format!("its end cannot be seen: {e}")),
        }
        let why = if stop.load(Ordering::Relaxed) {
            Some(End::Stopped)
        } else {
            options
                .timeout
                .filter(|t| clock.elapsed() >= *t)
                .map(|_| End::Timeout)
        };
        if let Some(why) = why {
            end_all(&mut child, own_group);
            break why;
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(200));
    };
    // Something it left in the background may hold the pipe open. That is not waited for.
    let _ = reading.recv_timeout(Duration::from_secs(2));
    (end, take(&tail))
}

/// Whether no folder in PATH has this program. A folder that may not be read makes the system
/// say "permission denied" instead.
fn nowhere(program: &OsString) -> bool {
    let name = std::path::Path::new(program);
    name.components().count() == 1
        && !std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|folder| folder.join(name).exists())
}

fn ended(status: ExitStatus) -> End {
    #[cfg(unix)]
    if let Some(n) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return End::Signal(n);
    }
    End::Exit(status.code().unwrap_or(1))
}

/// How long a job may take to tidy up after it was asked to end.
const TIDY: Duration = Duration::from_secs(10);

/// Asks the job and everything it started to end, and after a while ends them.
#[cfg(unix)]
fn end_all(child: &mut Child, own_group: bool) {
    use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process_group};
    let Some(pid) = Pid::from_raw(child.id().cast_signed()) else {
        return;
    };
    let send = |signal| {
        let _ = if own_group {
            kill_process_group(pid, signal)
        } else {
            kill_process(pid, signal)
        };
    };
    send(Signal::TERM);
    let clock = Instant::now();
    let mut gone = false;
    while clock.elapsed() < TIDY {
        gone = gone || matches!(child.try_wait(), Ok(Some(_)));
        if gone && (!own_group || test_kill_process_group(pid).is_err()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    send(Signal::KILL);
    let _ = child.wait();
}

#[cfg(not(unix))]
fn end_all(child: &mut Child, _: bool) {
    // `/T` ends what it started as well. The full path, so that nothing else is run.
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let _ = Command::new(format!(r"{root}\System32\taskkill.exe"))
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let _ = child.kill();
    let clock = Instant::now();
    while clock.elapsed() < TIDY && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_that_count_as_good() {
        assert_eq!(codes("24"), Ok(24..=24));
        assert_eq!(codes("0-7"), Ok(0..=7));
        for bad in ["", "-1", "7-0", "x", "0-"] {
            assert!(codes(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_end_is_kept() {
        let mut tail = Tail::default();
        for n in 0..50_000 {
            tail.add(format!("line {n}\n").as_bytes());
        }
        assert!(tail.bytes.len() <= 2 * TAIL && tail.dropped > 0);
        let lines = tail.lines();
        assert_eq!(lines.len(), LINES);
        assert_eq!(lines.last().unwrap(), "line 49999");
    }
}
