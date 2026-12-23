//! Made-up jobs of every kind, judged by the same code as real ones. Nothing on this
//! computer is looked at.

use crate::cron::{self, Source};
use crate::cronlog::Log;
use crate::fresh::{self, Found};
use crate::record::{self, End, Record, Run};
use crate::windows::{self, Action, Task, Trigger};
use crate::{Scan, systemd};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};

/// Relative paths, so that none of them is looked for.
const CRONTAB: &str = "\
30 3 * * * root backup-db --all
0 5 * * * root tar czf home-$(date +%F).tgz home
*/10 * * * * root renew-certs
15 2 * * * root overdue run --name offsite -- rsync -a /backup nas:
";

pub fn scan(now: Timestamp) -> Scan {
    let before = |hours: i64| now - SignedDuration::from_hours(hours);
    let mut scan = Scan::default();

    let task = |name: &str, last: i64, result: u32| Task {
        path: r"\".into(),
        name: name.into(),
        enabled: true,
        read: true,
        last: Some(before(last)),
        next: Some(before(-24 + last % 24)),
        result,
        triggers: vec![Trigger {
            kind: "ScheduleByDay".into(),
            enabled: true,
            start: "2026-01-01T03:00:00".into(),
            ..Trigger::default()
        }],
        actions: vec![Action {
            execute: "robocopy.exe".into(),
            arguments: r"Photos Backup /MIR".into(),
            ..Action::default()
        }],
        ..Task::default()
    };
    for t in [
        task("Backup photos", 9, 1),
        task("Backup documents", 9, 16),
        task("Copy to the NAS", 24 * 12, 0),
    ] {
        scan.jobs.push(windows::judge(&t, now));
    }

    let mut log = Log::default();
    log.add(before(24 * 40), None, "(CRON) INFO (Running @reboot jobs)");
    log.add(before(24 * 19), Some(1), "(root) CMD (backup-db --all)");
    log.add(before(5), Some(2), "(root) CMD (tar czf home-$(date +)");
    log.add(
        now - SignedDuration::from_mins(4),
        Some(3),
        "(root) CMD (renew-certs)",
    );
    log.add(
        before(10),
        Some(4),
        "(root) CMD (overdue run --name offsite -- rsync -a /backup nas:)",
    );
    let source = Source {
        name: "/etc/cron.d/backup",
        changed: Some(before(24 * 90)),
        // not `strict`: the programs are not looked for either
        ..Source::default()
    };
    scan.jobs.extend(cron::jobs(
        CRONTAB,
        &source,
        |_| true,
        Ok(&log),
        now,
        &TimeZone::UTC,
    ));

    let mut record = Record::new("offsite", before(24 * 60));
    for (hours, code, seconds) in [(82, 0, 1_260), (58, 0, 1_320), (34, 255, 2), (10, 255, 2)] {
        let run = Run {
            start: before(hours),
            seconds,
            end: End::Exit(code),
            ok: code == 0,
        };
        let output = vec!["ssh: connect to host nas port 22: No route to host".into()];
        record.finish(run, output);
    }
    if let Some(job) = scan.jobs.iter_mut().find(|j| j.command.contains("offsite")) {
        job.name.push_str(" (offsite)");
        record::judge(job, &record, Some(false), now);
        job.record = Some(record);
    }

    for (timer, service) in [
        (
            "Id=cleanup.timer\nUnit=cleanup.service\nActiveState=active\nSubState=elapsed\nLastTriggerUSec=",
            "Id=cleanup.service\nLoadState=loaded\nResult=success",
        ),
        (
            "Id=reports.timer\nUnit=reports.service\nActiveState=active\nSubState=waiting",
            "Id=reports.service\nLoadState=loaded\nActiveState=failed\nResult=exit-code\nExecMainStatus=217",
        ),
    ] {
        let timer = systemd::units(timer);
        let service = systemd::units(service);
        if let Some(timer) = timer.first() {
            scan.jobs
                .push(systemd::judge_timer(timer, service.first(), None, now));
        }
    }

    let dumps = [
        (80, 35_100_000),
        (56, 35_400_000),
        (32, 35_900_000),
        (8, 20),
    ];
    let rule = fresh::Rule {
        path: "/backup/db".into(),
        within: SignedDuration::from_hours(48),
    };
    let found = dumps.map(|(hours, size)| Found {
        path: format!("db-{hours}.sql.gz").into(),
        changed: before(hours),
        size,
    });
    scan.jobs.push(fresh::judge(&rule, found.to_vec(), now));
    scan.sort();
    scan
}

#[cfg(test)]
mod tests {
    use crate::Status;

    #[test]
    fn every_kind_of_problem_is_in_it() {
        let scan = super::scan("2026-12-23T12:03:00Z".parse().unwrap());
        let status = |name: &str| {
            let job = scan.jobs.iter().find(|j| j.name.contains(name));
            job.unwrap_or_else(|| panic!("{name}")).status
        };
        assert_eq!(status("photos"), Status::Ok);
        assert_eq!(status("documents"), Status::Failing);
        assert_eq!(status("NAS"), Status::Late);
        assert_eq!(status("backup:1"), Status::Late);
        assert_eq!(status("backup:2"), Status::Broken);
        assert_eq!(status("backup:3"), Status::Ran);
        assert_eq!(status("offsite"), Status::Failing);
        assert_eq!(status("cleanup"), Status::Broken);
        assert_eq!(status("reports"), Status::Failing);
        assert_eq!(status("/backup/db"), Status::Failing);
        assert_eq!(scan.jobs.len(), 10);
    }
}
