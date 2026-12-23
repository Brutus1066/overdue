//! What is shown in the terminal.

use crate::{Job, Scan, Status, ago, cronlog};
use anstyle::{AnsiColor, Style};
use jiff::{Timestamp, tz::TimeZone};
use kindware_core::text::plain;
use std::fmt::Write;

const FAINT: Style = Style::new().dimmed();
const BOLD: Style = Style::new().bold();
const INDENT: &str = "            ";

fn style(status: Status) -> Style {
    let colour = match status {
        Status::Broken | Status::Failing => AnsiColor::Red,
        Status::Late => AnsiColor::Yellow,
        Status::Ok | Status::Ran => AnsiColor::Green,
        Status::Unknown | Status::Off => AnsiColor::BrightBlack,
    };
    Style::new().fg_color(Some(colour.into())).bold()
}

/// Which jobs are shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Show {
    /// Not just the ones with a problem.
    pub all: bool,
    /// With their command and times.
    pub details: bool,
    pub quiet: bool,
    /// Windows' own tasks were left out.
    pub left_out: bool,
}

/// Names and commands come from whoever made the job. They are cleaned here, so that they
/// cannot rewrite what is on the screen.
fn job(out: &mut String, job: &Job, details: bool, now: Timestamp) {
    let s = style(job.status);
    let _ = writeln!(
        out,
        "{s}{:<10}{s:#}  {BOLD}{}{BOLD:#}  {FAINT}{}{FAINT:#}",
        job.status.label(),
        plain(&job.name),
        job.source
    );
    for reason in &job.reasons {
        let _ = writeln!(out, "{INDENT}{}", plain(reason));
    }
    if !details {
        return;
    }
    let mut line = |label: &str, text: &str| {
        let _ = writeln!(out, "{INDENT}{FAINT}{label}{FAINT:#} {}", plain(text));
    };
    if !job.command.is_empty() {
        line("runs:    ", &job.command.replace('\n', " "));
    }
    let local = |t: Timestamp| {
        let t = t.to_zoned_datetime(TimeZone::system());
        t.strftime("%Y-%m-%d %H:%M").to_string()
    };
    if let Some(last) = job.last_run {
        line(
            "last run:",
            &format!("{} ({})", local(last), ago(last, now)),
        );
    }
    if let Some(next) = job.next_run.filter(|n| *n > now) {
        line("next run:", &local(next));
    }
    let Some(record) = &job.record else { return };
    if let Some(summary) = crate::record::summary(record) {
        line("history: ", &summary);
    }
    if record.output.iter().any(|l| !l.trim().is_empty()) {
        line("printed: ", "the end of its last run");
        for l in &record.output {
            let _ = writeln!(out, "{INDENT}{FAINT}|{FAINT:#} {}", plain(l));
        }
    }
}

pub fn text(scan: &Scan, show: Show, now: Timestamp) -> String {
    let mut out = String::new();
    let problems = scan.jobs.iter().filter(|j| j.status.is_problem()).count();
    if show.quiet && problems == 0 && scan.errors.is_empty() {
        return out;
    }
    for j in &scan.jobs {
        if show.details || show.all || j.status.is_problem() {
            job(&mut out, j, show.details, now);
        }
    }
    for error in &scan.errors {
        let s = style(Status::Late);
        let _ = writeln!(out, "{s}NOT CHECKED{s:#} {}", plain(error));
    }
    if show.details || show.quiet {
        return out;
    }

    let total = scan.jobs.len();
    if total == 0 && !scan.errors.is_empty() {
        // "no problems" would be a claim about nothing
        return out;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    let (s, count) = match problems {
        0 => (style(Status::Ok), "none".to_string()),
        n => (style(Status::Broken), n.to_string()),
    };
    let _ = write!(
        out,
        "{total} job{}: {s}{count} with problems{s:#}",
        if total == 1 { "" } else { "s" }
    );
    for (status, words) in [
        (Status::Ok, "fine"),
        (Status::Ran, "started on time"),
        (Status::Off, "off"),
        (Status::Unknown, "that cannot be judged"),
    ] {
        let n = scan.jobs.iter().filter(|j| j.status == status).count();
        if n > 0 {
            let _ = write!(out, ", {n} {words}");
        }
    }
    out.push_str(".\n");
    let mut hint = |text: &str| {
        let _ = writeln!(out, "{FAINT}{text}{FAINT:#}");
    };
    if problems > 0 {
        hint("What a job runs, and when: overdue NAME");
    }
    let blind = |j: &Job| j.reasons.iter().any(|r| r == cronlog::NO_ACCESS);
    if !show.all && scan.jobs.iter().any(blind) {
        hint("Whether cron jobs still start is in cron's log: sudo overdue");
    }
    if show.all && scan.jobs.iter().any(|j| j.status == Status::Ran) {
        hint("To know how a cron job ends, start it with overdue run: overdue run --help");
    }
    if show.left_out {
        hint("Windows' own tasks are left out: overdue --system");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(statuses: &[Status]) -> Scan {
        let mut scan = Scan::default();
        for status in statuses {
            let mut job = Job::new("a\u{1b}[2J", "cron");
            job.reasons.push("why".into());
            job.status = *status;
            scan.jobs.push(job);
        }
        scan
    }

    fn shown(scan: &Scan, show: Show) -> String {
        anstream::adapter::strip_str(&text(scan, show, Timestamp::now())).to_string()
    }

    #[test]
    fn only_problems_are_shown_and_all_are_counted() {
        let scan = scan(&[Status::Late, Status::Ok, Status::Off]);
        let text = shown(&scan, Show::default());
        assert!(text.starts_with("LATE        a [2J  cron\n            why\n\n3 jobs: 1 with problems, 1 fine, 1 off.\n"), "{text}");
        let all = Show {
            all: true,
            ..Show::default()
        };
        assert!(shown(&scan, all).contains("OK "));
    }

    #[test]
    fn quiet_says_nothing_only_when_nothing_is_wrong() {
        let quiet = Show {
            quiet: true,
            ..Show::default()
        };
        let mut fine = scan(&[Status::Ok, Status::Unknown]);
        assert_eq!(shown(&fine, quiet), "");
        fine.errors.push("cron: no".into());
        assert_eq!(shown(&fine, quiet), "NOT CHECKED cron: no\n");
        assert!(shown(&scan(&[Status::Broken]), quiet).starts_with("BROKEN"));
    }
}
