//! What cron wrote down. It records every start (`(root) CMD (command)`), and with the log
//! level that includes 4 also a failure (`grandchild #925 failed with exit status 3`), so the
//! system log can tell whether a job still runs.

use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub at: Timestamp,
    /// The exit code, when cron wrote down that it failed.
    pub failed: Option<i32>,
}

/// The starts found in the log, by account and command.
#[derive(Debug, Default)]
pub struct Log {
    /// The oldest thing cron wrote: nothing is known about the time before it.
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
    last: HashMap<(String, String), Run>,
    /// Process number -> what it was running.
    running: HashMap<u32, (String, String)>,
}

/// A command as cron writes it into the log: up to the first `%` (what follows is the job's
/// input), with tabs spelled out.
fn as_logged(command: &str) -> String {
    let mut out = String::new();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'%') => {
                chars.next();
                out.push('%');
            }
            '%' => break,
            '\t' => out.push_str("^I"),
            c => out.push(c),
        }
    }
    out.trim_matches(|c| c == ' ').to_string()
}

impl Log {
    /// Takes one message. `pid` is the process that wrote it.
    pub fn add(&mut self, at: Timestamp, pid: Option<u32>, message: &str) {
        self.from = Some(self.from.map_or(at, |f| f.min(at)));
        self.to = Some(self.to.map_or(at, |t| t.max(at)));
        if let Some((user, rest)) = message
            .strip_prefix('(')
            .and_then(|m| m.split_once(") CMD ("))
        {
            let mut command = rest.strip_suffix(')').unwrap_or(rest);
            let mut pid = pid;
            // `[925] command` when cron logs process numbers
            if let Some((n, c)) = command.strip_prefix('[').and_then(|c| c.split_once("] "))
                && let Ok(n) = n.parse()
            {
                pid = Some(n);
                command = c;
            }
            let key = (user.to_string(), command.trim_matches(' ').to_string());
            if let Some(pid) = pid {
                self.running.insert(pid, key.clone());
            }
            let run = Run { at, failed: None };
            let old = self.last.entry(key).or_insert(run);
            if at >= old.at {
                *old = run;
            }
        } else if let Some((_, rest)) = message.split_once("grandchild #")
            && let Some((pid, code)) = rest.split_once(" failed with exit status ")
            && let Ok(pid) = pid.parse()
            && let Some(key) = self.running.get(&pid)
            && let Some(run) = self.last.get_mut(key)
        {
            let digits = code.trim_end_matches(|c: char| !c.is_ascii_digit());
            run.failed = Some(digits.parse().unwrap_or(1));
        }
    }

    pub fn last(&self, user: &str, command: &str) -> Option<Run> {
        self.last
            .get(&(user.to_string(), as_logged(command)))
            .copied()
    }

    /// Whether this command would be found in the log as it is written in the crontab. cron
    /// cuts very long ones and spells out other alphabets.
    pub fn can_find(command: &str) -> bool {
        command.len() < 900
            && command
                .chars()
                .all(|c| c == '\t' || (' '..='~').contains(&c))
    }
}

/// Reads one line of `journalctl -o json`.
pub fn journal_line(log: &mut Log, line: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let text = |k: &str| v.get(k).and_then(|v| v.as_str());
    let at = text("__REALTIME_TIMESTAMP")
        .and_then(|t| t.parse().ok())
        .and_then(|t| Timestamp::from_microsecond(t).ok());
    if let (Some(at), Some(message)) = (at, text("MESSAGE")) {
        log.add(at, text("SYSLOG_PID").and_then(|p| p.parse().ok()), message);
    }
}

/// Reads one line of a syslog file, `2026-12-20T01:09:01+00:00 host CRON[12]: ...` or
/// `Dec 20 01:09:01 host CRON[12]: ...`. The second form has no year: it is the last time
/// that date came by.
pub fn syslog_line(log: &mut Log, line: &str, now: Timestamp, zone: &TimeZone) {
    let first = line.split(' ').next().unwrap_or("");
    let (at, rest) = if let Ok(at) = first.parse::<Timestamp>() {
        (at, &line[first.len()..])
    } else {
        let Some(stamp) = line.get(..15) else { return };
        let year = now.to_zoned_datetime(zone.clone()).year();
        let read = |year: i16| {
            let t = DateTime::strptime("%Y %b %e %H:%M:%S", format!("{year} {stamp}")).ok()?;
            zone.to_timestamp(t).ok()
        };
        let at = read(year)
            .filter(|t| now.duration_since(*t).as_hours() > -24)
            .or_else(|| read(year - 1));
        let Some(at) = at else { return };
        (at, &line[15..])
    };
    // " host CRON[12]: message"
    let Some((head, message)) = rest.split_once(": ") else {
        return;
    };
    let tag = head.rsplit(' ').next().unwrap_or("");
    let (name, pid) = tag.split_once('[').unwrap_or((tag, ""));
    if name.eq_ignore_ascii_case("cron") || name.eq_ignore_ascii_case("crond") {
        log.add(at, pid.trim_end_matches(']').parse().ok(), message);
    }
}

/// Two turns of a monthly job.
const SINCE: &str = "--since=-65 days";

/// Whether this account sees only its own messages. Then the jobs of others are left out,
/// which looks as if they did not run. journalctl says so, but not together with `-o json`.
fn sees_only_its_own() -> bool {
    Command::new("journalctl")
        .args(["-n", "1", "--no-pager"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| hidden(&String::from_utf8_lossy(&o.stderr)))
}

fn hidden(hint: &str) -> bool {
    hint.contains("not seeing messages from other users")
        || hint.contains("insufficient permissions")
}

fn journal() -> Result<Log, String> {
    if sees_only_its_own() {
        return Err("this account may not read cron's log (run overdue with sudo)".into());
    }
    let mut child = Command::new("journalctl")
        .args(["-t", "CRON", "-t", "cron", "-t", "CROND", "-t", "crond"])
        .args([
            "-o",
            "json",
            "--output-fields=MESSAGE,SYSLOG_PID",
            "--no-pager",
            SINCE,
        ])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not run journalctl: {e}"))?;
    let mut log = Log::default();
    if let Some(out) = child.stdout.take() {
        // line by line: a job that runs every minute fills many megabytes in two months
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            journal_line(&mut log, &line);
        }
    }
    let _ = child.wait();
    if log.from.is_none() {
        return Err("cron's log is empty".into());
    }
    Ok(log)
}

fn files(now: Timestamp) -> Option<Log> {
    let zone = TimeZone::system();
    for name in ["/var/log/cron", "/var/log/cron.log", "/var/log/syslog"] {
        let mut log = Log::default();
        for path in [format!("{name}.1"), name.to_string()] {
            let Ok(file) = std::fs::File::open(path) else {
                continue;
            };
            for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
                syslog_line(&mut log, &String::from_utf8_lossy(&line), now, &zone);
            }
        }
        // A file that nobody writes to any more must not look like jobs that stopped.
        if log
            .to
            .is_some_and(|to| now.duration_since(to).as_hours() < 48)
        {
            return Some(log);
        }
    }
    None
}

/// cron's own record, from the journal or else from the log files.
pub fn read(now: Timestamp) -> Result<Log, String> {
    journal().or_else(|why| files(now).ok_or(why))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn starts_and_failures_as_a_real_cron_writes_them() {
        let mut log = Log::default();
        let at = t("2026-12-20T01:09:01Z");
        // the default log level: the process that runs the job writes the line
        log.add(at, Some(930), "(root) CMD (/bin/sh -c \"exit 3\")");
        log.add(at, Some(921), "(root) CMD (echo a^Ib )");
        log.add(at, Some(927), "(root) CMD (  echo spaces   )");
        // level 15: its parent does, and names it
        log.add(at, Some(904), "(me) CMD ([925] /bin/x)");
        log.add(
            at,
            Some(904),
            "(CRON) error (grandchild #925 failed with exit status 3)",
        );
        log.add(at, Some(904), "(me) END ([925] /bin/x)");
        assert_eq!(
            log.last("root", "/bin/sh -c \"exit 3\"").unwrap().failed,
            None
        );
        assert!(log.last("root", "echo a\tb % input").is_some());
        assert!(log.last("root", "echo spaces").is_some());
        assert_eq!(log.last("me", "/bin/x").unwrap().failed, Some(3));
        assert_eq!(log.last("root", "/bin/x"), None);
        // the next run worked
        log.add(
            t("2026-12-20T01:10:01Z"),
            Some(904),
            "(me) CMD ([940] /bin/x)",
        );
        assert_eq!(log.last("me", "/bin/x").unwrap().failed, None);
    }

    #[test]
    fn a_journal_that_hides_the_messages_of_others() {
        let hint = "Hint: You are currently not seeing messages from other users and the system.\n      Users in groups 'adm', 'systemd-journal' can see all messages.";
        assert!(hidden(hint));
        assert!(!hidden(""));
    }

    #[test]
    fn percent_signs_and_what_cannot_be_found() {
        assert_eq!(as_logged("date +\\%F > x"), "date +%F > x");
        assert!(Log::can_find("a\tb"));
        assert!(!Log::can_find("echo \u{e9}") && !Log::can_find(&"x".repeat(1000)));
    }

    #[test]
    fn the_journal_and_both_kinds_of_syslog() {
        let mut log = Log::default();
        journal_line(
            &mut log,
            r#"{"__REALTIME_TIMESTAMP":"1797723541205103","SYSLOG_PID":"7","MESSAGE":"(root) CMD (a)"}"#,
        );
        journal_line(&mut log, "not json");
        assert_eq!(log.last("root", "a").unwrap().at.as_second(), 1_797_723_541);

        let now = t("2026-01-02T00:00:00Z");
        let mut log = Log::default();
        for line in [
            "2026-01-01T01:09:01.5+00:00 host CRON[12]: (root) CMD (new)",
            "Dec 31 01:01:01 host CROND[13]: (root) CMD (old)",
            "Jan  1 02:00:00 host sshd[14]: (root) CMD (fake)",
            "short",
        ] {
            syslog_line(&mut log, line, now, &TimeZone::UTC);
        }
        assert_eq!(
            log.last("root", "new").unwrap().at,
            t("2026-01-01T01:09:01.5Z")
        );
        assert_eq!(
            log.last("root", "old").unwrap().at,
            t("2025-12-31T01:01:01Z")
        );
        assert_eq!(log.last("root", "fake"), None);
        assert_eq!(log.from, Some(t("2025-12-31T01:01:01Z")));
    }
}
