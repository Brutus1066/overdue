//! What `overdue run` writes down about a job: when it started, how it ended and the last
//! lines it printed. One small file for each job, readable by its owner only.

use crate::{Job, Scan, Status, ago, files, interval, span};
use jiff::{SignedDuration, Timestamp};
use kindware_core::text::plain;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// How many runs are remembered.
const KEPT: usize = 30;
/// A record is a few kilobytes. Whatever is much larger is something else.
const LARGEST: u64 = 1_000_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum End {
    /// It ended by itself with this exit code.
    Exit(i32),
    /// Another program ended it, with this signal.
    Signal(i32),
    /// It took longer than `--timeout`.
    Timeout,
    /// `overdue run` was told to stop, such as when the machine went down.
    Stopped,
    /// It could not be started, for this reason.
    NotStarted(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub start: Timestamp,
    pub seconds: u64,
    pub end: End,
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    /// When the first run was recorded.
    pub since: Timestamp,
    /// How often it should run, in seconds, when `--every` says so.
    #[serde(default)]
    pub every: Option<u64>,
    /// When the run that is not finished yet started.
    #[serde(default)]
    pub running: Option<Timestamp>,
    /// The newest last.
    #[serde(default)]
    pub runs: Vec<Run>,
    #[serde(default)]
    pub last_ok: Option<Timestamp>,
    #[serde(default)]
    pub failed_in_row: u32,
    /// Turns left out because this run was still going. Kept in a file of its own: the run
    /// that has the lock is the only one that writes the record.
    #[serde(skip)]
    pub left_out: u64,
    /// The last lines of the last run.
    #[serde(default)]
    pub output: Vec<String>,
}

impl Record {
    pub fn new(name: &str, now: Timestamp) -> Record {
        Record {
            name: name.into(),
            since: now,
            every: None,
            running: None,
            runs: Vec::new(),
            last_ok: None,
            failed_in_row: 0,
            left_out: 0,
            output: Vec::new(),
        }
    }

    pub fn finish(&mut self, run: Run, output: Vec<String>) {
        self.running = None;
        if run.ok {
            self.last_ok = Some(run.start);
            self.failed_in_row = 0;
        } else {
            self.failed_in_row = self.failed_in_row.saturating_add(1);
        }
        self.output = output;
        self.runs.push(run);
        let extra = self.runs.len().saturating_sub(KEPT);
        self.runs.drain(..extra);
    }

    pub fn last_start(&self) -> Option<Timestamp> {
        self.running.or_else(|| self.runs.last().map(|r| r.start))
    }
}

/// Letters, digits, `.`, `_` and `-`, so that it can be a file name everywhere.
pub fn name(text: &str) -> Result<String, String> {
    let good = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
    if (1..=64).contains(&text.len()) && text.bytes().all(good) {
        Ok(text.to_string())
    } else {
        Err("use 1 to 64 letters, digits, dots, - and _".into())
    }
}

/// The folder that holds the records of one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store(PathBuf);

/// Held while a job runs. The system lets go of it when the program ends, however it ends.
pub struct Lock(#[allow(dead_code)] File);

pub enum Locked {
    Mine(Lock),
    /// Another run of the same job has it.
    Taken,
}

impl Store {
    pub fn at(folder: impl Into<PathBuf>) -> Store {
        Store(folder.into())
    }

    /// Where the account that runs this keeps its records. cron does not pass on much of the
    /// environment, so only what it always sets is used.
    pub fn own() -> Result<Store, String> {
        if let Some(folder) = std::env::var_os("OVERDUE_STATE").filter(|f| !f.is_empty()) {
            return Ok(Store(folder.into()));
        }
        #[cfg(unix)]
        if rustix::process::geteuid().is_root() {
            // not root's HOME, which `sudo` may leave set to somebody else's
            return Ok(Store("/var/lib/overdue".into()));
        }
        let (variable, below) = if cfg!(windows) {
            ("LOCALAPPDATA", "overdue")
        } else {
            ("HOME", ".local/state/overdue")
        };
        std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| Store(p.join(below)))
            .ok_or_else(|| format!("{variable} is not set (OVERDUE_STATE can name a folder)"))
    }

    /// The records of the account a scheduler starts a job as. None when they are out of
    /// reach.
    #[cfg(unix)]
    pub fn of(account: Option<&str>) -> Option<Store> {
        let Some(account) = account else {
            return Store::own().ok();
        };
        let line =
            crate::output(std::process::Command::new("getent").args(["passwd", account])).ok()?;
        let fields: Vec<&str> = line.trim_end().split(':').collect();
        let uid: u32 = fields.get(2)?.parse().ok()?;
        let me = rustix::process::geteuid();
        if uid == me.as_raw() {
            return Store::own().ok();
        }
        let home = Path::new(fields.get(5)?);
        (me.is_root() && home.is_absolute()).then(|| Store(home.join(".local/state/overdue")))
    }

    #[cfg(not(unix))]
    pub fn of(_: Option<&str>) -> Option<Store> {
        Store::own().ok()
    }

    fn file(&self, name: &str, end: &str) -> PathBuf {
        // `job-` because Windows has names, such as `con`, that cannot be files
        self.0.join(format!("job-{name}.{end}"))
    }

    fn create_folder(&self) -> std::io::Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.0)
    }

    /// Takes the lock of a job.
    pub fn lock(&self, name: &str) -> Result<Locked, String> {
        let path = self.file(name, "lock");
        let error = |e: std::io::Error| format!("{}: {e}", path.display());
        self.create_folder().map_err(error)?;
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path).map_err(error)?;
        // Somebody looking at the jobs right now holds it for a moment.
        for _ in 0..20 {
            match file.try_lock() {
                Ok(()) => return Ok(Locked::Mine(Lock(file))),
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(TryLockError::Error(e)) => return Err(error(e)),
            }
        }
        Ok(Locked::Taken)
    }

    /// Whether a run of this job is going on. None when that cannot be found out.
    fn busy(&self, name: &str) -> Option<bool> {
        let file = open(&self.file(name, "lock")).ok()?;
        match file.try_lock_shared() {
            Ok(()) => Some(false),
            Err(TryLockError::WouldBlock) => Some(true),
            Err(TryLockError::Error(_)) => None,
        }
    }

    /// None when nothing was recorded for this name.
    pub fn load(&self, name: &str) -> Result<Option<Record>, String> {
        let mut record = read(&self.file(name, "json"))?;
        if let Some(record) = &mut record {
            record.left_out = open(&self.file(name, "missed"))
                .and_then(|f| f.metadata())
                .map_or(0, |m| m.len());
        }
        Ok(record)
    }

    /// Notes that a turn was left out, with one more byte in a file.
    pub fn leave_out(&self, name: &str) -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(self.file(name, "missed"))?.write_all(b".")
    }

    /// For a new run.
    pub fn none_left_out(&self, name: &str) {
        let _ = std::fs::remove_file(self.file(name, "missed"));
    }

    /// Replaces the record in one step, so that a full disk or a power cut never leaves half
    /// of one.
    pub fn save(&self, record: &Record) -> Result<(), String> {
        let path = self.file(&record.name, "json");
        let new = self.file(&record.name, "new");
        let write = || -> std::io::Result<()> {
            self.create_folder()?;
            let mut options = OpenOptions::new();
            options.create(true).truncate(true).write(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&new)?;
            file.write_all(&serde_json::to_vec(record)?)?;
            file.sync_all()?;
            std::fs::rename(&new, &path)
        };
        write().map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Removes what is known about a job. False when there was nothing.
    pub fn forget(&self, name: &str) -> Result<bool, String> {
        if self.load(name)?.is_none() {
            return Ok(false);
        }
        if self.busy(name) == Some(true) {
            return Err("it is running now".into());
        }
        let path = self.file(name, "json");
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for end in ["lock", "missed"] {
            let _ = std::fs::remove_file(self.file(name, end));
        }
        Ok(true)
    }

    /// Every record in the folder, and what could not be read.
    fn all(&self) -> (Vec<Record>, Vec<String>) {
        let (mut records, mut errors) = (Vec::new(), Vec::new());
        let entries = match std::fs::read_dir(&self.0) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (records, errors),
            Err(e) => return (records, vec![format!("{}: {e}", self.0.display())]),
        };
        for entry in entries.flatten() {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            let Some(name) = file
                .strip_prefix("job-")
                .and_then(|f| f.strip_suffix(".json"))
            else {
                continue;
            };
            match self.load(name) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => {}
                Err(e) => errors.push(e),
            }
        }
        (records, errors)
    }
}

/// Opens a file without following a link or waiting for a pipe: root also looks into the
/// folders of others.
fn open(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, flags.bits().cast_signed());
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a file"));
    }
    Ok(file)
}

fn read(path: &Path) -> Result<Option<Record>, String> {
    let error = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let file = match open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(&e)),
    };
    let mut text = Vec::new();
    file.take(LARGEST)
        .read_to_end(&mut text)
        .map_err(|e| error(&e))?;
    let record: Record = serde_json::from_slice(&text).map_err(|e| error(&e))?;
    // The name in the file is shown and used for other files.
    name(&record.name).map_err(|e| error(&e))?;
    Ok(Some(record))
}

/// The name after `--name` in a command that goes through `overdue run`.
pub fn name_in(command: &str) -> Option<String> {
    let words = files::words(command);
    let at = words.windows(2).position(|w| {
        let program = w[0].rsplit(['/', '\\']).next().unwrap_or(&w[0]);
        matches!(program, "overdue" | "overdue.exe") && w[1] == "run"
    })?;
    let mut options = words[at + 2..].iter().take_while(|w| *w != "--");
    while let Some(word) = options.next() {
        let given = match word.strip_prefix("--name") {
            Some("") => options.next().map(String::as_str),
            Some(rest) => rest.strip_prefix('='),
            None if word == "-n" => options.next().map(String::as_str),
            None => None,
        };
        if let Some(given) = given {
            return name(given).ok();
        }
    }
    None
}

/// Like systemd's: a job that never comes back also blocks its next runs.
const HANGING: SignedDuration = SignedDuration::from_hours(24);

fn length(seconds: u64) -> String {
    match seconds {
        0 => "less than a second".into(),
        s => span(SignedDuration::from_secs(s.cast_signed())),
    }
}

/// Adds to a job what its own record says.
pub fn judge(job: &mut Job, record: &Record, busy: Option<bool>, now: Timestamp) {
    // cron only knows that it started something. This is better.
    if matches!(job.status, Status::Ran | Status::Unknown) {
        job.status = Status::Ok;
        job.reasons.clear();
    }
    job.last_run = record.last_start().max(job.last_run);
    let started = record.last_start().unwrap_or(record.since);

    if let Some(start) = record.running {
        let busy_for = now.duration_since(start);
        if busy == Some(false) {
            job.find(
                Status::Failing,
                format!(
                    "the run that started {} was cut off, or its end could not be saved",
                    ago(start, now)
                ),
            );
        } else if busy_for > HANGING {
            job.find(
                Status::Late,
                format!("it has been running for {}", span(busy_for)),
            );
        } else {
            job.reasons
                .push(format!("it has been running for {}", span(busy_for)));
        }
        if record.left_out > 0 {
            job.reasons.push(format!(
                "{} left out meanwhile, because it was still running",
                match record.left_out {
                    1 => "1 turn was".to_string(),
                    n => format!("{n} turns were"),
                }
            ));
        }
    } else if let Some(last) = record.runs.last() {
        failed(job, record, last, now);
    }

    let late = if let Some(every) = record.every.filter(|_| record.running.is_none()) {
        let every = SignedDuration::from_secs(every.cast_signed());
        let allowed = every.saturating_mul(2);
        (now.duration_since(started) > allowed).then(|| {
            format!(
                "it should run {} but last started {}",
                interval(every),
                ago(started, now)
            )
        })
    } else {
        None
    };
    if let Some(why) = late {
        job.find(Status::Late, why);
    } else if let Some(due) = &job.due
        && job.status != Status::Late
        && started < due.missed
        && record.since < due.missed
    {
        // A crontab that was changed since then may have asked for less.
        let why = format!(
            "it was due {} and once more since, but last started {}",
            ago(due.missed, now),
            ago(started, now)
        );
        if due.certain {
            job.find(Status::Late, why);
        } else {
            job.find(
                Status::Unknown,
                why + "; without root nobody can see whether the crontab was changed since",
            );
        }
    }
}

fn failed(job: &mut Job, record: &Record, last: &Run, now: Timestamp) {
    if last.ok {
        return;
    }
    let after = length(last.seconds);
    let why = match &last.end {
        End::Exit(code) => format!("the last run ended with exit code {code} after {after}"),
        End::Signal(n) => format!("the last run was killed (signal {n}) after {after}"),
        End::Timeout => format!("the last run was stopped after {after}, its --timeout"),
        End::Stopped => format!("the last run was told to stop after {after}"),
        End::NotStarted(why) => format!("the last run could not start: {why}"),
    };
    // The scheduler saw the same exit code.
    job.reasons.retain(|r| !r.starts_with("the last run"));
    job.find(Status::Failing, why);
    if let Some(line) = record.output.iter().rev().find(|l| !l.trim().is_empty()) {
        let line = plain(line);
        let line = line.trim();
        let cut: String = line.chars().take(160).collect();
        let more = if cut.len() < line.len() { "..." } else { "" };
        job.reasons
            .push(format!("the last thing it printed: {cut}{more}"));
    }
    let good = match record.last_ok {
        Some(ok) => format!("the last good run was {}", ago(ok, now)),
        None => format!(
            "no good run yet; the first try was {}",
            ago(record.since, now)
        ),
    };
    job.reasons.push(match record.failed_in_row {
        0 | 1 => good,
        n => format!("it failed {n} times in a row; {good}"),
    });
}

/// "12 runs known, 1 failed; a good one takes about 4 minutes"
pub fn summary(record: &Record) -> Option<String> {
    let failed = record.runs.iter().filter(|r| !r.ok).count();
    let mut good: Vec<u64> = record
        .runs
        .iter()
        .filter(|r| r.ok)
        .map(|r| r.seconds)
        .collect();
    good.sort_unstable();
    let mut text = match record.runs.len() {
        0 => return None,
        1 => "1 run".to_string(),
        n => format!("the last {n} runs"),
    };
    text.push_str(&match failed {
        0 => ", none failed".to_string(),
        n => format!(", {n} failed"),
    });
    if let Some(usual) = good.get(good.len() / 2) {
        text.push_str(&match usual {
            0 => "; a good one takes less than a second".into(),
            s => format!("; a good one takes about {}", length(*s)),
        });
    }
    Some(text)
}

/// Finds the records that belong to the jobs of the schedulers, and adds those that no
/// scheduler here knows.
pub(crate) fn attach(scan: &mut Scan, now: Timestamp) {
    let own = Store::own().ok();
    let mut used = Vec::new();
    let mut stores: Vec<(Option<String>, Option<Store>)> = Vec::new();
    for job in &mut scan.jobs {
        let Some(name) = name_in(&job.command) else {
            continue;
        };
        // "your crontab:3" says little when the job has a name of its own
        if !job.name.contains(&name) {
            job.name = format!("{} ({name})", job.name);
        }
        let store = match stores.iter().find(|(a, _)| *a == job.account) {
            Some((_, store)) => store.clone(),
            None => {
                let store = Store::of(job.account.as_deref());
                stores.push((job.account.clone(), store.clone()));
                store
            }
        };
        let Some(store) = store else { continue };
        match store.load(&name) {
            Ok(Some(record)) => {
                if job.status != Status::Off {
                    judge(job, &record, store.busy(&name), now);
                }
                job.record = Some(record);
                if Some(&store) == own.as_ref() {
                    used.push(name);
                }
            }
            Ok(None) => {}
            Err(e) => scan.errors.push(e),
        }
    }
    let Some(own) = own else { return };
    let (records, errors) = own.all();
    for e in errors {
        if !scan.errors.contains(&e) {
            scan.errors.push(e);
        }
    }
    for record in records {
        if used.contains(&record.name) {
            continue;
        }
        let mut job = Job::new(record.name.clone(), "overdue run");
        judge(&mut job, &record, own.busy(&record.name), now);
        job.record = Some(record);
        scan.jobs.push(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Due;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    const NOW: &str = "2026-12-23T12:00:00Z";

    fn run(start: &str, code: i32) -> Run {
        Run {
            start: at(start),
            seconds: 240,
            end: End::Exit(code),
            ok: code == 0,
        }
    }

    fn record(runs: &[(&str, i32)]) -> Record {
        let mut record = Record::new("backup", at("2026-12-01T03:00:00Z"));
        for (start, code) in runs {
            let output = vec!["copying".into(), "disk \u{1b}[31mfull".into(), " ".into()];
            record.finish(run(start, *code), output);
        }
        record
    }

    fn judged(status: Status, record: &Record, busy: bool, due: Option<Due>) -> Job {
        let mut job = Job::new("x", "cron");
        job.due = due;
        job.find(status, "cron does not say");
        judge(&mut job, record, Some(busy), at(NOW));
        job
    }

    #[test]
    fn a_job_that_cron_only_started_is_fine_or_failing() {
        let good = record(&[("2026-12-23T03:00:00Z", 0)]);
        let job = judged(Status::Ran, &good, false, None);
        assert_eq!((job.status, job.reasons.len()), (Status::Ok, 0));
        assert_eq!(
            judged(Status::Unknown, &good, false, None).status,
            Status::Ok
        );
        // a crontab that cannot work stays broken
        let broken = judged(Status::Broken, &good, false, None);
        assert_eq!(broken.status, Status::Broken);

        let bad = record(&[
            ("2026-12-20T03:00:00Z", 0),
            ("2026-12-22T03:00:00Z", 2),
            ("2026-12-23T03:00:00Z", 2),
        ]);
        let job = judged(Status::Ran, &bad, false, None);
        assert_eq!(job.status, Status::Failing);
        assert_eq!(
            job.reasons,
            [
                "the last run ended with exit code 2 after 4 minutes",
                "the last thing it printed: disk  [31mfull",
                "it failed 2 times in a row; the last good run was 3 days ago"
            ]
        );
        assert_eq!(
            summary(&bad).unwrap(),
            "the last 3 runs, 2 failed; a good one takes about 4 minutes"
        );
    }

    #[test]
    fn a_run_that_never_ended() {
        let mut r = record(&[("2026-12-22T03:00:00Z", 0)]);
        r.running = Some(at("2026-12-23T11:00:00Z"));
        assert_eq!(judged(Status::Ran, &r, true, None).status, Status::Ok);
        let cut = judged(Status::Ran, &r, false, None);
        assert_eq!(cut.status, Status::Failing);
        assert!(cut.reasons[0].contains("was cut off"), "{:?}", cut.reasons);
        r.running = Some(at("2026-12-21T11:00:00Z"));
        r.left_out = 2;
        let hangs = judged(Status::Ran, &r, true, None);
        assert_eq!(hangs.status, Status::Late);
        assert!(hangs.reasons[1].starts_with("2 turns were left out"));
    }

    #[test]
    fn late_by_its_own_word_or_by_the_crontab() {
        let mut r = record(&[("2026-12-20T03:00:00Z", 0)]);
        assert_eq!(judged(Status::Ran, &r, false, None).status, Status::Ok);
        r.every = Some(86_400);
        assert_eq!(judged(Status::Ran, &r, false, None).status, Status::Late);
        r.every = Some(7 * 86_400);
        assert_eq!(judged(Status::Ran, &r, false, None).status, Status::Ok);
        r.every = None;
        let due = |certain| {
            Some(Due {
                missed: at("2026-12-22T02:00:00Z"),
                certain,
            })
        };
        assert_eq!(
            judged(Status::Ran, &r, false, due(true)).status,
            Status::Late
        );
        assert_eq!(
            judged(Status::Unknown, &r, false, due(false)).status,
            Status::Unknown
        );
        let fresh = record(&[("2026-12-23T03:00:00Z", 0)]);
        assert_eq!(
            judged(Status::Ran, &fresh, false, due(true)).status,
            Status::Ok
        );
    }

    #[test]
    fn names_in_commands() {
        for (command, want) in [
            ("/usr/local/bin/overdue run --name db -- /opt/x", Some("db")),
            (
                "cd / && nice overdue run --timeout 1h --name=db -- x",
                Some("db"),
            ),
            (r#""C:\a b\overdue.exe" run -n db -- x"#, Some("db")),
            ("overdue run -- x --name db", None),
            ("overdue run --name ../db -- x", None),
            ("overdue --quiet", None),
        ] {
            assert_eq!(name_in(command).as_deref(), want, "{command}");
        }
        assert!(name("a/b").is_err() && name("").is_err() && name("a b").is_err());
    }

    #[test]
    fn kept_on_disk_and_forgotten() {
        let folder = std::env::temp_dir().join(format!("overdue-record-{}", std::process::id()));
        let store = Store::at(&folder);
        assert_eq!(store.load("con"), Ok(None));
        let mut r = record(&[("2026-12-22T03:00:00Z", 0)]);
        r.name = "con".into();
        store.save(&r).unwrap();
        assert_eq!(store.load("con"), Ok(Some(r.clone())));
        for _ in 0..40 {
            r.finish(run("2026-12-22T03:00:00Z", 1), Vec::new());
        }
        assert_eq!((r.runs.len(), r.failed_in_row), (KEPT, 40));

        let Ok(Locked::Mine(lock)) = store.lock("con") else {
            panic!("the lock is free")
        };
        assert!(matches!(store.lock("con"), Ok(Locked::Taken)));
        assert_eq!(store.busy("con"), Some(true));
        assert!(store.forget("con").is_err());
        drop(lock);
        assert_eq!(store.busy("con"), Some(false));

        std::fs::write(store.file("bad", "json"), "{").unwrap();
        let (records, errors) = store.all();
        assert_eq!((records.len(), errors.len()), (1, 1));
        store.leave_out("con").unwrap();
        store.leave_out("con").unwrap();
        assert_eq!(store.load("con").unwrap().unwrap().left_out, 2);
        assert_eq!(store.forget("con"), Ok(true));
        assert_eq!(store.forget("con"), Ok(false));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
