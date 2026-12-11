# overdue

[![RepoShine 96/100](https://img.shields.io/badge/RepoShine-96%2F100-0b6e7a)](https://kindware.dev/reposhine/?repo=Brutus1066/overdue)

Which of your scheduled jobs have quietly stopped working?

![overdue finding a broken and a failing job](https://raw.githubusercontent.com/Brutus1066/overdue/main/docs/overdue.png)

A backup task that has failed since March looks exactly like one that works: neither says anything. `overdue` reads your scheduler and tells you which is which. It needs no setup, no server and no changes to your jobs, and it uses no network.

```
FAILING     Backup photos
            the last run could not find a folder it needs (code 3)
LATE        Nightly database dump
            it should run every 1 day but last ran 12 days ago
            it is not set to catch up on runs missed while the PC was off
BROKEN      Sync notes
            the script is gone: C:\Users\me\scripts\sync.ps1

14 jobs: 3 with problems, 9 fine, 2 off, 0 that cannot be judged.
```

## Install

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Brutus1066/overdue/main/install.ps1 | iex
```

On Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/Brutus1066/overdue/main/install.sh | sh
```

Both check the download's SHA-256 and put `overdue` on your PATH. Or use `cargo install overdue --locked` with Rust 1.89 or newer.

## Usage

```sh
overdue                 # only the jobs with a problem
overdue --all           # every job
overdue backup          # details of jobs with "backup" in the name
overdue -i "Sync notes" # leave a job out
overdue --system        # Windows: include Windows' own tasks
overdue --json
```

Exit code: `0` nothing wrong, `1` something is, `2` something could not be checked.

## What it reports

| | Meaning |
|---|---|
| `BROKEN` | The program or script is gone, an enabled timer is not running, or no cron service is running |
| `FAILING` | The last run did not succeed |
| `LATE` | It should have run by now |
| `CAN'T TELL` | There is nothing to judge it by (shown with `--all`) |
| `OFF` | Disabled, or systemd skips it on this machine (shown with `--all`) |

- **Windows:** Task Scheduler. A job on a daily, weekly or repeating timetable is late after missing two turns. Jobs that start at logon or on an event have no timetable, so they are never called late. A timetabled job still running long after its next turn is called late too. robocopy's exit codes 1 to 7 count as success, as robocopy means them.
- **Linux:** systemd timers (system and, when you have a login session, your user's), services in the failed state, your crontab, `/etc/crontab` and `/etc/cron.d`.

## What it cannot see

- **cron keeps no record of results.** `overdue` can only tell that a cron job's program is missing or that cron is not running. It does not call such a job fine.
- **Other people's jobs.** Without administrator or root rights, some jobs are hidden from you, and other users' crontabs are not read.
- **A job that "succeeds" and does nothing.** If a script swallows its errors and exits with 0, the scheduler sees success, and so does `overdue`.
- **A PC that was off.** A job that missed its turns because the computer was off or asleep is still reported as late: the job really did not run. `overdue` says when the task is not set to catch up afterwards, which is usually the fix.
- Scripts in `/etc/cron.daily` and its siblings are not checked one by one.
- `overdue` does not run in the background or send alerts. Run it when you want to know, or from a script using the exit code.

## Licence

MIT or Apache-2.0, as you like.
