//! cron. It says nothing when it ignores a file, and does not tell anyone how a job went. So
//! this checks what cron would refuse, and reads its log to see whether the jobs still start.
//!
//! What Debian's cron refuses was observed with the real program: one line it cannot read, a
//! missing line break at the end, another owner than root or write permission for the group
//! make it ignore the whole file, with the good lines in it.

use crate::cronlog::{self, Log};
use crate::schedule::{self, Parsed};
use crate::{Job, Scan, Status, ago, files};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use std::path::Path;
use std::process::Command;

/// Where a crontab comes from, as far as it matters for judging it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Source<'a> {
    pub name: &'a str,
    /// Whose crontab it is. System files have none: they name an account in every line.
    pub user: Option<&'a str>,
    /// When the file was last changed. A job cannot be late for a time before that.
    pub changed: Option<Timestamp>,
    /// Debian's cron ignores a whole file for one mistake in it.
    pub strict: bool,
}

pub struct Entry {
    pub line: usize,
    pub user: String,
    pub when: Parsed,
    pub command: String,
}

/// Reads the job lines of a crontab.
pub fn entries(text: &str, user: Option<&str>) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut own_zone = false;
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let first = line.split_whitespace().next().unwrap_or_default();
        // `PATH=/bin` and `MAILTO = ""` set the environment.
        if first.contains('=') || line[first.len()..].trim_start().starts_with('=') {
            own_zone |= first.starts_with("CRON_TZ");
            continue;
        }
        let mut rest = line;
        let mut next = || {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let word = &rest[..end];
            rest = rest[end..].trim_start();
            word
        };
        let count = if first.starts_with('@') { 1 } else { 5 };
        let fields: Vec<&str> = (0..count)
            .map(|_| next())
            .filter(|w| !w.is_empty())
            .collect();
        let user = user.map_or_else(|| next().to_string(), str::to_string);
        let when = match schedule::parse(&fields) {
            // its times are in a zone of its own, which is not looked up here
            Parsed::At(_) if own_zone => Parsed::Unsure,
            when => when,
        };
        entries.push(Entry {
            line: number + 1,
            user,
            when,
            command: rest.to_string(),
        });
    }
    entries
}

/// Why Debian's cron ignores this whole file, if it does.
pub fn refused(text: &str, entries: &[Entry], known: impl Fn(&str) -> bool) -> Option<String> {
    for e in entries {
        let why = match &e.when {
            Parsed::Bad(why) => why.clone(),
            _ if !known(&e.user) => format!(
                "there is no account \"{}\" (here the account stands before the command)",
                e.user
            ),
            _ => continue,
        };
        return Some(format!(
            "cron ignores this whole file because of line {}: {why}",
            e.line
        ));
    }
    let unfinished = !text.ends_with('\n') && text.lines().count() == entries.last()?.line;
    unfinished.then(|| {
        "cron ignores this whole file because its last line does not end with a line break".into()
    })
}

/// Judges every job in a crontab. `log` is cron's own record, or why there is none.
pub fn jobs(
    text: &str,
    source: &Source,
    known: impl Fn(&str) -> bool,
    log: Result<&Log, &str>,
    now: Timestamp,
    zone: &TimeZone,
) -> Vec<Job> {
    let entries = entries(text, source.user);
    if source.strict
        && let Some(why) = refused(text, &entries, known)
    {
        let mut job = Job::new(source.name, "cron");
        job.find(Status::Broken, why);
        return vec![job];
    }
    let mut jobs = Vec::new();
    for e in &entries {
        let mut job = Job::new(format!("{}:{}", source.name, e.line), "cron");
        job.command = e.command.clone();
        if let Parsed::Bad(why) = &e.when {
            job.find(Status::Broken, format!("cron cannot read its time: {why}"));
        }
        check(&mut job, &e.command);
        judge(&mut job, e, source, log, now, zone);
        jobs.push(job);
    }
    jobs
}

/// A clock change moves a run by up to an hour.
const SLACK: SignedDuration = SignedDuration::from_hours(1);

fn judge(
    job: &mut Job,
    entry: &Entry,
    source: &Source,
    log: Result<&Log, &str>,
    now: Timestamp,
    zone: &TimeZone,
) {
    let log = match log {
        Ok(log) => log,
        Err(why) => {
            if job.status == Status::Ok {
                job.find(Status::Unknown, why);
            }
            return;
        }
    };
    let run = log.last(&entry.user, &entry.command);
    job.last_run = run.map(|r| r.at);
    if let Some(code) = run.and_then(|r| r.failed) {
        job.find(
            Status::Failing,
            format!("the last run ended with exit code {code}"),
        );
    }
    // Missing two turns in a row counts, and only those that the log and this version of the
    // crontab were there for.
    if let Parsed::At(schedule) = &entry.when
        && Log::can_find(&entry.command)
        && let Some([_, before]) = schedule.last_two(now, zone)
        && let Ok(limit) = before.checked_sub(SLACK)
        && log.from.is_some_and(|from| from <= limit)
        && source.changed.is_some_and(|changed| changed <= limit)
        && run.is_none_or(|r| r.at < limit)
    {
        let due = ago(before, now);
        job.find(
            Status::Late,
            match run {
                Some(r) => format!(
                    "it was due {due} and once more since, but last started {}",
                    ago(r.at, now)
                ),
                None => format!(
                    "it was due {due} and once more since, but cron's log shows no start at all"
                ),
            },
        );
    }
    if job.status != Status::Ok {
        return;
    }
    match run {
        Some(r) => job.find(
            Status::Ran,
            format!(
                "last started {}; cron does not say how it ended",
                ago(r.at, now)
            ),
        ),
        None => job.find(
            Status::Unknown,
            match (source.changed, log.from) {
                (Some(changed), Some(from)) if changed > from => format!(
                    "no start in cron's log yet; the crontab was changed {}",
                    ago(changed, now)
                ),
                (_, Some(from)) => format!(
                    "no start in cron's log, which began {}; too short to tell",
                    ago(from, now)
                ),
                (_, None) => "cron's log is empty".into(),
            },
        ),
    }
}

fn check(job: &mut Job, command: &str) {
    let words = files::words(command);
    // Leading `NAME=value` words are not the program.
    let mut words = words.into_iter().skip_while(|w| w.contains('='));
    let Some(program) = words.next() else {
        return;
    };
    // `~`, `$VAR` and wildcards cannot be resolved here, so they are not judged.
    let plain = |path: &str| !path.contains(['$', '~', '*', '?', '`']);
    if plain(&program) && files::is_missing(&program) {
        job.find(Status::Broken, format!("the program is gone: {program}"));
    }
    let arguments: Vec<String> = words.collect();
    if let Some(script) = files::script_in(&program, &arguments)
        && plain(script)
        && files::is_missing(script)
    {
        job.find(Status::Broken, format!("the script is gone: {script}"));
    }
}

fn daemon_running() -> Option<bool> {
    // systemd-cron turns crontabs into systemd timers, so there is no daemon to find.
    let generator = "systemd/system-generators/systemd-crontab-generator";
    if ["/usr/lib", "/lib"]
        .iter()
        .any(|d| Path::new(d).join(generator).exists())
    {
        return Some(true);
    }
    // Some servers hide other users' processes. Then cron cannot be looked for.
    std::fs::read_to_string("/proc/1/comm").ok()?;
    let processes = std::fs::read_dir("/proc").ok()?;
    Some(processes.flatten().any(|p| {
        std::fs::read_to_string(p.path().join("comm"))
            .is_ok_and(|name| matches!(name.trim(), "cron" | "crond" | "fcron"))
    }))
}

/// What an editor or a package manager left behind, or somebody put aside on purpose.
fn leftover(name: &str) -> bool {
    const ENDS: [&str; 14] = [
        "~",
        ".bak",
        ".old",
        ".orig",
        ".save",
        ".swp",
        ".disabled",
        ".off",
        ".rpmsave",
        ".rpmnew",
        ".rpmorig",
        ".dpkg-old",
        ".dpkg-dist",
        ".dpkg-new",
    ];
    name.starts_with(['.', '#']) || ENDS.iter().any(|e| name.ends_with(e))
}

/// The names Debian's cron and run-parts accept. Anything else they pass over without a word.
fn plain_name(name: &str) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[cfg(unix)]
fn refused_mode(meta: &std::fs::Metadata) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt;
    if meta.uid() != 0 {
        Some("cron ignores this file because it does not belong to root")
    } else if meta.mode() & 0o022 != 0 {
        Some("cron ignores this file because others than its owner may write to it (chmod 644)")
    } else {
        None
    }
}

#[cfg(not(unix))]
fn refused_mode(_: &std::fs::Metadata) -> Option<&'static str> {
    None
}

fn broken(name: &str, why: &str) -> Job {
    let mut job = Job::new(name, "cron");
    job.find(Status::Broken, why);
    job
}

/// Scripts in `/etc/cron.daily` and its siblings that run-parts leaves out. run-parts itself
/// is asked, so this is what would really happen.
fn run_parts(dir: &str, found: &mut Vec<Job>) {
    let Ok(listed) = std::fs::read_dir(dir) else {
        return;
    };
    let Ok(runs) = crate::output(Command::new("run-parts").args(["--test", dir])) else {
        return;
    };
    for entry in listed.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = format!("{dir}/{name}");
        let is_file = std::fs::metadata(entry.path()).is_ok_and(|m| m.is_file());
        if !is_file || leftover(&name) || runs.lines().any(|l| l.trim() == path) {
            continue;
        }
        if plain_name(&name) {
            // taking the permission away is the usual way to switch one off
            let mut job = Job::new(path, "cron");
            job.status = Status::Off;
            job.reasons.push("it is not executable".into());
            found.push(job);
        } else {
            found.push(broken(
                &path,
                "it never runs: run-parts passes over names with anything but letters, digits, - and _ (no .sh)",
            ));
        }
    }
}

fn account_exists(name: &str) -> bool {
    let listed = std::fs::read_to_string("/etc/passwd").is_ok_and(|t| {
        t.lines()
            .any(|l| l.split(':').next().is_some_and(|n| n == name))
    });
    // accounts from a directory service are not in that file
    listed || crate::output(Command::new("getent").args(["passwd", "--", name])).is_ok()
}

struct Crontab {
    name: String,
    user: Option<String>,
    changed: Option<Timestamp>,
    text: String,
}

fn changed(path: &Path) -> Option<Timestamp> {
    let time = std::fs::metadata(path).ok()?.modified().ok()?;
    Timestamp::try_from(time).ok()
}

/// Everybody's crontabs, when this account may read them.
fn spool() -> Option<Vec<Crontab>> {
    let dir = ["/var/spool/cron/crontabs", "/var/spool/cron"]
        .into_iter()
        .find(|d| Path::new(d).is_dir())?;
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let user = entry.file_name().to_string_lossy().into_owned();
        if !entry.path().is_file() || user.contains('.') {
            continue;
        }
        all.push(Crontab {
            name: format!("crontab of {user}"),
            changed: changed(&entry.path()),
            text: std::fs::read_to_string(entry.path()).ok()?,
            user: Some(user),
        });
    }
    Some(all)
}

fn own_crontab(scan: &mut Scan) -> Option<Crontab> {
    // `crontab -l` fails when you simply have no crontab, which is not an error.
    match crate::output(Command::new("crontab").arg("-l").env("LC_ALL", "C")) {
        Ok(text) => Some(Crontab {
            name: "your crontab".into(),
            user: crate::output(Command::new("id").arg("-un"))
                .ok()
                .map(|u| u.trim().to_string()),
            changed: None,
            text,
        }),
        Err(e) => {
            if !e.contains("no crontab") && !e.starts_with("could not run") {
                scan.errors.push(format!("your crontab: {e}"));
            }
            None
        }
    }
}

pub fn collect(scan: &mut Scan) {
    let strict = Path::new("/etc/debian_version").exists();
    let mut found = Vec::new();
    let mut tabs = spool().unwrap_or_else(|| own_crontab(scan).into_iter().collect());

    let mut system = vec![Path::new("/etc/crontab").to_path_buf()];
    match std::fs::read_dir("/etc/cron.d") {
        Ok(dir) => system.extend(dir.flatten().map(|f| f.path())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => scan.errors.push(format!("/etc/cron.d: {e}")),
    }
    for path in system {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let shown = path.to_string_lossy().into_owned();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if leftover(&name) || !meta.is_file() {
            continue;
        }
        if strict && !plain_name(&name) {
            found.push(broken(
                &shown,
                "cron passes over this file without a word: its name may only have letters, digits, - and _",
            ));
            continue;
        }
        if let Some(why) = refused_mode(&meta).filter(|_| strict) {
            found.push(broken(&shown, why));
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => tabs.push(Crontab {
                name: shown,
                user: None,
                changed: changed(&path),
                text,
            }),
            Err(e) => scan.errors.push(format!("{shown}: {e}")),
        }
    }

    let now = Timestamp::now();
    let zone = TimeZone::system();
    let log = if tabs.is_empty() {
        Err(String::new())
    } else {
        cronlog::read(now)
    };
    for tab in &tabs {
        let source = Source {
            name: &tab.name,
            user: tab.user.as_deref(),
            changed: tab.changed,
            strict,
        };
        let log = log.as_ref().map_err(String::as_str);
        found.extend(jobs(&tab.text, &source, account_exists, log, now, &zone));
    }
    for every in ["hourly", "daily", "weekly", "monthly"] {
        run_parts(&format!("/etc/cron.{every}"), &mut found);
    }
    if daemon_running() == Some(false) {
        for job in found.iter_mut().filter(|j| j.status != Status::Off) {
            job.find(
                Status::Broken,
                "no cron service is running, so nothing will start it",
            );
        }
    }
    scan.jobs.append(&mut found);
}
