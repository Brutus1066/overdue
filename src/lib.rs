//! Finds scheduled jobs that have quietly stopped working.

pub mod command;
pub mod cron;
pub mod cronlog;
pub mod demo;
pub mod files;
pub mod fresh;
pub mod record;
pub mod report;
pub mod run;
pub mod schedule;
pub mod systemd;
pub mod windows;

use jiff::Timestamp;
use kindware_core::{Finding, Severity, text::clean};
use serde::Serialize;

/// How a job is doing. The order is the order of the report, worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// It cannot work: what it runs is not there, or nothing will start it.
    Broken,
    /// Its last run did not succeed.
    Failing,
    /// It should have run by now.
    Late,
    /// There is nothing to judge it by.
    Unknown,
    /// It started when it should. How it ended is not recorded.
    Ran,
    Ok,
    /// Switched off, which somebody presumably meant.
    Off,
}

impl Status {
    pub fn is_problem(self) -> bool {
        matches!(self, Status::Broken | Status::Failing | Status::Late)
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Broken => "BROKEN",
            Status::Failing => "FAILING",
            Status::Late => "LATE",
            Status::Unknown => "CAN'T TELL",
            Status::Ran => "STARTED",
            Status::Ok => "OK",
            Status::Off => "OFF",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub name: String,
    /// Where the job is defined: "Task Scheduler", "systemd", "cron", or "files" for what
    /// `--fresh` looks at.
    pub source: &'static str,
    pub status: Status,
    /// Why, in words. Empty when there is nothing to say.
    pub reasons: Vec<String>,
    pub command: String,
    pub last_run: Option<Timestamp>,
    pub next_run: Option<Timestamp>,
    /// Whose job it is, when that is somebody else's than the one who asks.
    #[serde(skip)]
    pub account: Option<String>,
    #[serde(skip)]
    pub due: Option<Due>,
    /// What `overdue run` wrote down about it.
    #[serde(skip)]
    pub record: Option<record::Record>,
}

/// By when a job must have run, or it has missed two turns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub missed: Timestamp,
    /// The timetable is known to be at least that old.
    pub certain: bool,
}

impl Job {
    pub fn new(name: impl Into<String>, source: &'static str) -> Self {
        Job {
            name: name.into(),
            source,
            status: Status::Ok,
            reasons: Vec::new(),
            command: String::new(),
            last_run: None,
            next_run: None,
            account: None,
            due: None,
            record: None,
        }
    }

    /// The same in the shape every Kindware tool uses.
    pub fn to_core(&self) -> Finding {
        let (severity, kind) = match self.status {
            Status::Broken => (Severity::High, "job-broken"),
            Status::Failing => (Severity::High, "job-failing"),
            Status::Late => (Severity::High, "job-late"),
            Status::Unknown => (Severity::Low, "job-unknown"),
            Status::Ran => (Severity::Info, "job-started"),
            Status::Ok => (Severity::Info, "job-ok"),
            Status::Off => (Severity::Info, "job-off"),
        };
        let reasons = clean(&self.reasons.join("; "), 400);
        Finding::new(severity, kind, clean(&self.name, 200), reasons).distinguished_by(self.source)
    }

    /// Records a finding. The worst one decides the status.
    pub fn find(&mut self, status: Status, reason: impl Into<String>) {
        self.status = self.status.min(status);
        self.reasons.push(reason.into());
    }
}

/// What was found, and what could not be looked at.
#[derive(Debug, Default, Serialize)]
pub struct Scan {
    pub jobs: Vec<Job>,
    /// A place that holds jobs but could not be read. Never treated as "all fine".
    pub errors: Vec<String>,
}

impl Scan {
    /// Worst first, then by name.
    pub(crate) fn sort(&mut self) {
        self.jobs
            .sort_by_cached_key(|j| (j.status, j.name.to_lowercase()));
    }
}

/// Reads every scheduler on this machine. `system` includes Windows' own tasks. `fresh` are
/// the folders that jobs should keep filling.
pub fn scan(system: bool, fresh: &[fresh::Rule]) -> Scan {
    let mut scan = Scan::default();
    if cfg!(windows) {
        windows::collect(system, &mut scan);
    } else if cfg!(target_os = "linux") {
        systemd::collect(&mut scan);
        cron::collect(&mut scan);
    } else {
        scan.errors
            .push("only Windows and Linux are supported".into());
    }
    record::attach(&mut scan, Timestamp::now());
    for rule in fresh {
        match fresh::check(rule, Timestamp::now()) {
            Ok(job) => scan.jobs.push(job),
            Err(e) => scan.errors.push(e),
        }
    }
    scan.sort();
    scan
}

pub fn ago(then: Timestamp, now: Timestamp) -> String {
    format!("{} ago", span(now.duration_since(then)))
}

pub(crate) fn span(d: jiff::SignedDuration) -> String {
    let (n, unit) = match d.as_secs().max(0) {
        s if s >= 172_800 => (s / 86_400, "day"),
        s if s >= 7_200 => (s / 3_600, "hour"),
        s if s >= 120 => (s / 60, "minute"),
        s => (s, "second"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// "every day", "every 36 hours".
pub(crate) fn interval(d: jiff::SignedDuration) -> String {
    let text = match d.as_secs() {
        s if s % 86_400 == 0 => format!("{} days", s / 86_400),
        s if s % 3_600 == 0 => format!("{} hours", s / 3_600),
        _ => span(d),
    };
    match text.strip_prefix("1 ") {
        Some(unit) => format!("every {}", unit.trim_end_matches('s')),
        None => format!("every {text}"),
    }
}

/// `90s`, `15m`, `36h`, `2d` or `1w`.
pub fn time_span(text: &str) -> Option<jiff::SignedDuration> {
    let split = text.len() - text.chars().last().map_or(0, char::len_utf8);
    let (n, unit) = text.split_at(split);
    let seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    let n: i64 = n.parse().ok().filter(|n| (1..=100_000).contains(n))?;
    Some(jiff::SignedDuration::from_secs(n * seconds))
}

/// Runs a system program and returns what it printed.
pub(crate) fn output(command: &mut std::process::Command) -> Result<String, String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run {name}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = err
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let text = lines.join(" ");
        Err(if text.is_empty() {
            "it failed".into()
        } else {
            text.chars().take(300).collect()
        })
    }
}
