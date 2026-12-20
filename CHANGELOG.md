# Changelog

## 0.2.0

- **Fixed: systemd was not checked at all on some machines.** One timer that is mentioned but not installed (common on Debian 13) made systemctl refuse the whole question, and overdue reported "NOT CHECKED".
- Fixed: the last and next run of systemd timers were never shown, because systemd writes those times in another form than the rest.
- **cron jobs are judged now.** overdue reads the starts in cron's log and reports jobs that missed two turns in a row, and failures when cron logs them. The new state `STARTED` means on time, with the result not recorded.
- **cron files that are silently ignored:** dots in names, wrong owner or permissions, one unreadable line, an unknown account, no line break at the end, and scripts that `run-parts` passes over.
- `--fresh PATH=AGE` checks what a job makes: is there a recent file, and is it empty or far smaller than the ones before?
- systemd jobs that have been running for more than a day are late.
- With root rights, the crontabs of all users.
- `--jsonl` prints findings in the form all Kindware tools share. `--json` can have the new state `ran` and the source `files`. Exit codes are unchanged.

## 0.1.1 - 2026-12-11

- README: RepoShine badge. No change to the program.

## 0.1.0 - 2026-12-10

First release.

- Windows Task Scheduler, systemd timers and failed services, and crontabs.
- Reports jobs that are broken, failing or late, with the reason in words.
- JSON output and exit codes for scripts.
