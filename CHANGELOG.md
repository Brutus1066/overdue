# Changelog

## 1.1.0 - 2026-12-23

**New: `overdue run --name NAME -- COMMAND`**

- Put it in front of a command in a crontab, and `overdue` knows how each run ended, how long it took and the last lines it printed. Such a job is `OK` or `FAILING` instead of `STARTED`, also without root.
- Leaves a turn out while the one before is still running, ends a job that hangs (`--timeout`), tries again (`--retry`, `--wait`), and prints nothing when the job worked.
- The job runs even when nothing can be written down.
- `--every` watches a job of a scheduler `overdue` cannot read. `overdue forget NAME` removes a record.
- A crontab line that goes through `overdue run` is checked for what it really runs.

**Changed**

- `run` and `forget` are commands now. To look for jobs with such a name, write `overdue -- run`.
- `--fresh` also takes an age in seconds from `60s`.

Everything else, with the exit codes and the fields of `--json` and `--jsonl`, is the same as in 1.0.0.

## 1.0.0 - 2026-12-23

**Fixed**

- **Windows: jobs that stopped months ago were never called late.** PowerShell's `Get-ScheduledTaskInfo` gives such runs a date in the year 2094. overdue now asks the Task Scheduler itself, which is also about three times as fast.
- Windows: monthly tasks were never judged, and a task for certain days of the week only after two whole weeks. Both are now compared with the days they were due.
- Windows: a task whose settings were made or changed after it was due is no longer called late, and an apostrophe in a path no longer leads to "the script is gone".
- systemd: your own timers were left out, without a word, on systems without a D-Bus session.
- systemd: a timer whose service is masked, or that had failed itself, was called fine or off.
- cron: a path with an escaped space, and a command inside `NAME=$(...)`, are no longer called missing.
- `--fresh`: a file with a date in the future no longer hides that nothing new arrives.
- `overdue --json | head` no longer ends with an error message.

**New**

- cron: finds commands cut at a `%`, programs outside cron's `PATH`, a `PATH` with `$PATH` in it, quotes that are never closed, and crontabs with Windows line breaks. It also looks behind `cd`, `nice`, `timeout`, `env`, `sudo` and the like.
- Linux: finds scripts that are not executable, have Windows line breaks, or ask for an interpreter that is not there, also in `/etc/cron.daily` and its siblings and in systemd services.
- systemd: finds timers that can never fire, checks every command of a service, says when a service is skipped each time because of its conditions, and with `sudo` covers every user who is signed in.
- Windows: start folders that are gone, drives that are away, scripts inside `powershell -Command`, one-time tasks that never ran, and more error numbers in words.
- `--quiet` prints nothing when nothing is wrong. `--demo` shows made-up jobs of every kind.
- The scheduler is shown next to each name, and hints say what to do next.

Exit codes and the fields of `--json` and `--jsonl` are the same as in 0.2.0.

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
