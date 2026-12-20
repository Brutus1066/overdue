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

14 jobs: 3 with problems, 9 fine, 0 started on time, 2 off, 0 that cannot be judged.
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
overdue --fresh /backup=2d   # is there a new backup, and is it a real one?
sudo overdue            # Linux: also cron's log and other users' crontabs
overdue --json          # everything, for scripts
overdue --jsonl         # one line per problem, in the form all Kindware tools share
```

Exit code: `0` nothing wrong, `1` something is, `2` something could not be checked.

## What it reports

| | Meaning |
|---|---|
| `BROKEN` | It cannot run: its program or script is gone, its timer is not running, cron ignores its file, or no cron service is running |
| `FAILING` | The last run did not succeed |
| `LATE` | It should have run by now, or has been running for far too long |
| `STARTED` | cron started it on time, but does not say how it ended (shown with `--all`) |
| `CAN'T TELL` | There is nothing to judge it by (shown with `--all`) |
| `OFF` | Disabled, or systemd skips it on this machine (shown with `--all`) |

- **Windows:** Task Scheduler. A job on a daily, weekly or repeating timetable is late after missing two turns. Jobs that start at logon or on an event have no timetable, so they are never called late. A timetabled job still running long after its next turn is called late too. robocopy's exit codes 1 to 7 count as success, as robocopy means them.
- **systemd:** timers (the system's and, when you have a login session, your user's) and services in the failed state. A job that has been running for more than a day is reported, because systemd does not start it again while it hangs.
- **cron:** `/etc/crontab`, `/etc/cron.d`, the scripts in `/etc/cron.daily` and its siblings, and your crontab; with `sudo`, everybody's.

### cron jobs that never start

cron does not complain when it ignores something. On Debian, Ubuntu and their relatives `overdue` reports:

- a file in `/etc/cron.d` with a dot in its name, not owned by root, or writable by its group
- a file that cron ignores **as a whole, good lines included**, because of one line it cannot read, an account that does not exist, or a missing line break at the end
- a script such as `/etc/cron.daily/backup.sh`: `run-parts` passes over names with a dot

These rules were taken from what the real cron does with such files, not from its manual.

cron does write every start to the system log. With `sudo` (or as a member of `adm` or `systemd-journal`), `overdue` compares that with the timetable: a job that missed two turns in a row is `LATE`. It only says so when the log goes back far enough and the crontab has not been changed since. If cron is set to log failures (`EXTRA_OPTS="-L 5"` in `/etc/default/cron` on Debian), a failed run is `FAILING` with its exit code.

### Jobs that succeed and do nothing

A backup script can end with success and have written nothing. Name the folder it fills and how often:

```sh
overdue --fresh /backup/db=1d --fresh "D:\Backups=1w"
```

```
FAILING     /backup/db
            its newest file (db-2026-12-20.sql.gz) has only 20 bytes, and the ones before about 35.2 MB
```

The newest file must be younger than the age (`m`, `h`, `d`, `w`), must not be empty, and must not be less than a tenth of the usual size of the files of that kind before it.

## What it cannot see

- **How a cron job ended**, unless cron is set to log failures. Such a job is called `STARTED`, never fine. Without access to cron's log it is `CAN'T TELL`.
- **Other people's jobs.** Without administrator or root rights, some jobs are hidden from you.
- **A job that "succeeds" and does nothing.** If a script swallows its errors and exits with 0, the scheduler sees success, and so does `overdue`, unless you use `--fresh`.
- **A PC that was off.** A job that missed its turns because the computer was off or asleep is still reported as late: the job really did not run. `overdue` says when the task is not set to catch up afterwards, which is usually the fix.
- Jobs that anacron starts are not compared with their timetable.
- `overdue` does not run in the background or send alerts. Run it when you want to know, or from a script using the exit code.

## Licence

MIT or Apache-2.0, as you like.
