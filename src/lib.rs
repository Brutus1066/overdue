//! Finds scheduled jobs that have quietly stopped working.

pub mod cron;
pub mod files;
pub mod systemd;
pub mod windows;

use jiff::Timestamp;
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
            Status::Ok => "OK",
            Status::Off => "OFF",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub name: String,
    /// Where the job is defined: "Task Scheduler", "systemd" or "cron".
    pub source: &'static str,
    pub status: Status,
    /// Why, in words. Empty when there is nothing to say.
    pub reasons: Vec<String>,
    pub command: String,
    pub last_run: Option<Timestamp>,
    pub next_run: Option<Timestamp>,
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
        }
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

/// Reads every scheduler on this machine. `system` includes Windows' own tasks.
pub fn scan(system: bool) -> Scan {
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
    scan.jobs
        .sort_by_cached_key(|j| (j.status, j.name.to_lowercase()));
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
