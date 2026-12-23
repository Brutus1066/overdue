# overdue

[![RepoShine 96/100](https://img.shields.io/badge/RepoShine-96%2F100-0b6e7a)](https://kindware.dev/reposhine/?repo=Brutus1066/overdue)

Which of your scheduled jobs have quietly stopped working?

![overdue finding a broken and a failing job](https://raw.githubusercontent.com/Brutus1066/overdue/main/docs/overdue.png)

A backup task that has failed since March looks exactly like one that works: neither says anything. `overdue` reads your scheduler and tells you which is which. It needs no setup, no server and no changes to your jobs, and it uses no network. Put `overdue run` in front of a job, and it also knows how each run ended and what it printed.

```
BROKEN      /etc/cron.d/backup:2  cron
            cron ends a command at the first %, so the shell gets only: tar czf home-$(date + (write \% instead)
FAILING     Backup documents  Task Scheduler
            the last run ended with exit code 16
LATE        Copy to the NAS  Task Scheduler
            it should run every day but last ran 12 days ago
            it is not set to catch up on runs missed while the PC was off

14 jobs: 3 with problems, 9 fine, 2 off.
```

See it with made-up jobs: `overdue --demo`.

## Install

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Brutus1066/overdue/main/install.ps1 | iex
```

On Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/Brutus1066/overdue/main/install.sh | sh
```

To use it with `sudo` on Linux, put it where root looks:

```sh
curl -fsSL https://raw.githubusercontent.com/Brutus1066/overdue/main/install.sh | sudo OVERDUE_DIR=/usr/local/bin sh
```

Both check the download's SHA-256 and put `overdue` on your PATH. Or use `cargo install overdue --locked` with Rust 1.89 or newer.

## Usage

```sh
overdue                 # only the jobs with a problem
overdue --all           # every job
overdue backup          # what jobs with "backup" in the name run, and when
overdue -i "Sync notes" # leave a job out
overdue --system        # Windows: include Windows' own tasks
overdue --fresh /backup=2d   # is there a new backup, and is it a real one?
overdue run --name backup -- /opt/backup.sh   # in a crontab: run it and write down how it went
sudo overdue            # Linux: also cron's log and other users' jobs
overdue --quiet         # nothing at all when nothing is wrong
overdue --json          # everything, for scripts
overdue --jsonl         # one line per problem, in the form all Kindware tools share
```

Exit code: `0` nothing wrong, `1` something is, `2` something could not be checked.

### Hearing about it by itself

`overdue` does not run in the background. cron mails whatever a job prints, so on a server where that mail reaches you, this line in root's crontab (`sudo crontab -e`) is enough:

```
0 9 * * * /usr/local/bin/overdue --quiet
```

Anywhere else, use the exit code in a script of your own.

## Knowing how a job ended

cron starts a job and forgets it. Put `overdue run` in front of the command:

```
30 3 * * * /usr/local/bin/overdue run --name backup --timeout 2h -- /opt/backup.sh
```

From then on `overdue` says how it went:

```
FAILING     /etc/cron.d/backup:4 (offsite)  cron
            the last run ended with exit code 255 after 2 seconds
            the last thing it printed: ssh: connect to host nas port 22: No route to host
            it failed 2 times in a row; the last good run was 2 days ago
```

- **It is quiet when the job works** and prints everything when it does not. So cron only sends mail about a failure.
- **A turn is left out while the one before is still running**, so a slow backup never runs twice at once.
- **`--timeout 2h`** ends a job that hangs, together with all it started: first politely, after 10 seconds for good. On Windows at once.
- **`--retry 3 --wait 5m`** tries again when it fails.
- **`--ok 0,24`** lists the exit codes that mean it worked, such as 24 for rsync or `0-7` for robocopy.
- **`--every 1d`** is for schedulers `overdue` cannot read, such as the one of a hosting panel. cron, systemd and the Task Scheduler do not need it.
- **`--show`** passes on the output as it comes. **`--no-output`** writes none of it down; use it when a job prints secrets.

The job always comes first: when the disk is full or a record cannot be written, it runs anyway and the trouble is only mentioned.

`overdue backup` shows the last lines it printed and how long it usually takes. The last 30 runs are kept, with the last 20 lines of the newest one, in a file only the job's own account can read: `/var/lib/overdue` for root, `~/.local/state/overdue` for others, `%LOCALAPPDATA%\overdue` on Windows. Nothing is sent anywhere. `overdue forget backup` removes it.

Everything after `--` is started directly, without a shell. For pipes, `>` or `&&` write `-- sh -c '...'`. In a crontab, `%` still has to be written as `\%`.

The exit code is the job's own, or `0` when `--ok` lists it. `124` it took longer than `--timeout`, `126` it cannot be started, `127` there is no such program, `75` the run before is still going.

## What it reports

| | Meaning |
|---|---|
| `BROKEN` | It cannot work: its program, script or folder is gone or cannot be started, its timer will not fire, cron ignores its file, or no cron service is running |
| `FAILING` | The last run did not succeed |
| `LATE` | It should have run by now, or has been running for far too long |
| `STARTED` | cron started it on time, but does not say how it ended (shown with `--all`) |
| `CAN'T TELL` | There is nothing to judge it by (shown with `--all`) |
| `OFF` | Disabled, or systemd skips it on this machine (shown with `--all`) |

A job is late after missing two turns, so one night with the PC off is no alarm.

### Windows Task Scheduler

- Daily, weekly, monthly and repeating timetables, with their days. Jobs that start at logon or on an event have no timetable, so they are never called late.
- A program, a script (also inside `powershell -Command "& '...'"`) or a start folder that is gone. When the whole drive is away, such as a USB disk, it says so.
- Error numbers in words where Windows defines them. robocopy's exit codes 1 to 7 count as success, as robocopy means them.

Dates come from the Task Scheduler itself. PowerShell's `Get-ScheduledTaskInfo` shows runs from some months ago as the year 2094, so scripts built on it miss exactly the jobs that stopped long ago.

### systemd

- Timers, and services in the failed state. The system's and your own; with `sudo`, those of every user who is signed in.
- A timer that is enabled but was never started, whose service is masked or cannot be read, or that has failed itself.
- A timer with only `OnUnitActiveSec=`: it counts from its own last run, so it never has a first one.
- A job that has been running for more than a day, because systemd does not start it again while it hangs.

### cron

`/etc/crontab`, `/etc/cron.d`, the scripts in `/etc/cron.daily` and its siblings, and your crontab; with `sudo`, everybody's.

cron says nothing when a job cannot work. `overdue` finds:

| In the crontab | What cron does |
|---|---|
| `tar czf home-$(date +%F).tgz` | Ends the command at the `%`. The shell gets half a line and runs nothing |
| `docker ps`, with docker in `/usr/local/bin` | Looks only in `/usr/bin` and `/bin`, unless the crontab sets another `PATH` |
| `PATH=/opt/bin:$PATH` | Takes `$PATH` as it is written, so not even `ls` is found any more |
| a script without `chmod +x`, with Windows line breaks, or whose `#!` program is gone | Fails to start it |
| a file in `/etc/cron.d` with a dot in its name, not owned by root, or writable by its group | Ignores the file |
| one line it cannot read, an unknown account, or no line break at the end | Ignores **the whole file, good lines included** |
| `/etc/cron.daily/backup.sh` | `run-parts` passes over names with a dot |

This is what the real cron of Debian 13 did with such files, not what a manual says. Where another cron may differ, `overdue` says nothing. Only what is certain is reported: a line that begins with a test or a loop, or a name that only the shell can fill in, is left alone.

cron does write every start to the system log. With `sudo` (or as a member of `adm` or `systemd-journal`), `overdue` compares that with the timetable. It only calls a job late when the log goes back far enough and the crontab has not been changed since. If cron is set to log failures (`EXTRA_OPTS="-L 5"` in `/etc/default/cron` on Debian), a failed run is `FAILING` with its exit code.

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

- **How a cron job ended**, unless it goes through `overdue run` or cron is set to log failures. Such a job is called `STARTED`, never fine. Without access to cron's log it is `CAN'T TELL`.
- **Other people's jobs.** Without administrator or root rights, some jobs are hidden from you.
- **A job that "succeeds" and does nothing.** If a script swallows its errors and exits with 0, the scheduler sees success, and so does `overdue`, unless you use `--fresh`.
- **A PC that was off.** A job that missed its turns because the computer was off or asleep is still reported as late: the job really did not run. `overdue` says when the task is not set to catch up afterwards, which is usually the fix.
- **What another account wrote down.** With `sudo`, `overdue` also reads the records of other users' jobs. On Windows it only sees those of your own account, not of tasks that run as SYSTEM; the Task Scheduler still knows their exit codes.
- Jobs that anacron starts are not compared with their timetable.
- macOS is not supported.

## Thanks

`overdue run` was inspired by [jobber](https://github.com/dshearer/jobber), a replacement for cron that remembered how each job ended. No code was taken from it.

## Licence

MIT or Apache-2.0, as you like.
