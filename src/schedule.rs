//! The five time fields of a crontab line: are they valid, and when was the job last due?

use jiff::civil::{Date, DateTime};
use jiff::{Timestamp, ToSpan, tz::TimeZone};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// cron wants both the day and the weekday to match when either field starts with `*`,
    /// and is content with one of them otherwise.
    both_days: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    At(Schedule),
    Reboot,
    /// cron refuses this, for this reason.
    Bad(String),
    /// Some versions of cron accept it and others do not, so nothing is said about it.
    Unsure,
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

enum Problem {
    Bad(String),
    Unsure,
}

struct Field {
    what: &'static str,
    low: u32,
    high: u32,
    names: &'static [&'static str],
}

impl Field {
    fn number(&self, text: &str) -> Result<u32, Problem> {
        let bad = || Problem::Bad(format!("\"{text}\" is not a {}", self.what));
        if let Some(i) = self.names.iter().position(|n| n.eq_ignore_ascii_case(text)) {
            return Ok(self.low + i as u32);
        }
        let n: u32 = text.parse().map_err(|_| bad())?;
        if (self.low..=self.high).contains(&n) {
            Ok(n)
        } else {
            Err(bad())
        }
    }

    fn bits(&self, text: &str) -> Result<u64, Problem> {
        let mut bits = 0;
        for part in text.split(',') {
            // random times, last day of the month and the like exist in some versions only
            if part.contains(['~', '?', '#', 'L', 'W'])
                && !self
                    .names
                    .iter()
                    .any(|n| part.to_ascii_lowercase().contains(n))
            {
                return Err(Problem::Unsure);
            }
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => {
                    let step: u32 = step.parse().ok().filter(|s| *s > 0).ok_or_else(|| {
                        Problem::Bad(format!("\"{part}\" is not a {}", self.what))
                    })?;
                    (range, step)
                }
                None => (part, 1),
            };
            if range.starts_with('-') {
                return Err(Problem::Bad(format!("\"{part}\" is not a {}", self.what)));
            }
            let (from, to) = if range == "*" {
                (self.low, self.high)
            } else if let Some((from, to)) = range.split_once('-') {
                (self.number(from)?, self.number(to)?)
            } else {
                if part.contains('/') {
                    return Err(Problem::Unsure);
                }
                let n = self.number(range)?;
                (n, n)
            };
            if from > to {
                return Err(Problem::Unsure);
            }
            for n in (from..=to).step_by(step as usize) {
                bits |= 1 << n;
            }
        }
        Ok(bits)
    }
}

/// Reads `*/5 * * * *` (already split into words) or `@daily`.
pub fn parse(fields: &[&str]) -> Parsed {
    let preset = match fields {
        [one] => match one.to_ascii_lowercase().as_str() {
            "@reboot" => return Parsed::Reboot,
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            _ => return Parsed::Unsure,
        },
        _ => "",
    };
    let words: Vec<&str> = if preset.is_empty() {
        fields.to_vec()
    } else {
        preset.split(' ').collect()
    };
    let [minute, hour, day, month, weekday] = words[..] else {
        return Parsed::Bad("it has fewer than five time fields".into());
    };
    let field = |what, low, high, names: &'static [&'static str]| Field {
        what,
        low,
        high,
        names,
    };
    let read = || -> Result<Schedule, Problem> {
        let mut weekdays = field("weekday", 0, 7, &WEEKDAYS).bits(weekday)?;
        // Sunday is both 0 and 7
        if weekdays & (1 << 7) != 0 {
            weekdays |= 1;
        }
        Ok(Schedule {
            minutes: field("minute", 0, 59, &[]).bits(minute)?,
            hours: field("hour", 0, 23, &[]).bits(hour)?,
            days: field("day of the month", 1, 31, &[]).bits(day)?,
            months: field("month", 1, 12, &MONTHS).bits(month)?,
            weekdays,
            both_days: day.starts_with('*') || weekday.starts_with('*'),
        })
    };
    match read() {
        Ok(s) => Parsed::At(s),
        Err(Problem::Bad(why)) => Parsed::Bad(why),
        Err(Problem::Unsure) => Parsed::Unsure,
    }
}

impl Schedule {
    fn on(&self, date: Date) -> bool {
        let has = |bits: u64, n: i8| bits & (1 << n) != 0;
        let day = has(self.days, date.day());
        let weekday = has(self.weekdays, date.weekday().to_sunday_zero_offset());
        has(self.months, date.month())
            && if self.both_days {
                day && weekday
            } else {
                day || weekday
            }
    }

    /// The last two times it was due before `now`, newest first. None when it is due less
    /// than twice in two years.
    pub fn last_two(&self, now: Timestamp, zone: &TimeZone) -> Option<[Timestamp; 2]> {
        let local = now.to_zoned_datetime(zone.clone()).datetime();
        let mut found = Vec::new();
        let mut date = local.date();
        for _ in 0..732 {
            if self.on(date) {
                for hour in (0..24i8).rev().filter(|h| self.hours & (1 << h) != 0) {
                    for minute in (0..60i8).rev().filter(|m| self.minutes & (1 << m) != 0) {
                        let at: DateTime = date.at(hour, minute, 0, 0);
                        if at >= local {
                            continue;
                        }
                        found.push(zone.to_timestamp(at).ok()?);
                        if let [a, b] = found[..] {
                            return Some([a, b]);
                        }
                    }
                }
            }
            date = date.checked_sub(1.day()).ok()?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Parsed {
        parse(&text.split(' ').collect::<Vec<_>>())
    }

    fn due(text: &str, now: &str) -> Vec<String> {
        let Parsed::At(s) = read(text) else {
            panic!("{text}: {:?}", read(text));
        };
        s.last_two(now.parse().unwrap(), &TimeZone::UTC)
            .into_iter()
            .flatten()
            .map(|t| t.strftime("%Y-%m-%d %H:%M").to_string())
            .collect()
    }

    #[test]
    fn when_a_job_was_last_due() {
        // 2026-12-20 is a Sunday
        let now = "2026-12-20T01:24:30Z";
        for (text, want) in [
            ("* * * * *", ["2026-12-20 01:24", "2026-12-20 01:23"]),
            ("*/15 * * * *", ["2026-12-20 01:15", "2026-12-20 01:00"]),
            ("09,39 * * * *", ["2026-12-20 01:09", "2026-12-20 00:39"]),
            ("30 3 * * *", ["2026-12-19 03:30", "2026-12-18 03:30"]),
            ("0 0 * * 0", ["2026-12-20 00:00", "2026-12-13 00:00"]),
            ("0 0 * * 7", ["2026-12-20 00:00", "2026-12-13 00:00"]),
            ("0 4 * * mon-fri", ["2026-12-18 04:00", "2026-12-17 04:00"]),
            ("52 6 1 * *", ["2026-12-01 06:52", "2026-11-01 06:52"]),
            ("0 0 29 feb *", ["", ""]),
            // either the 1st or a Friday
            ("0 0 1 * 5", ["2026-12-18 00:00", "2026-12-11 00:00"]),
            // a step over all days still means "any day", so it must also be a Friday
            ("0 0 */2 * 5", ["2026-12-11 00:00", "2026-11-27 00:00"]),
            ("@monthly", ["2026-12-01 00:00", "2026-11-01 00:00"]),
        ] {
            let want: Vec<&str> = want.into_iter().filter(|w| !w.is_empty()).collect();
            assert_eq!(due(text, now), want, "{text}");
        }
    }

    #[test]
    fn what_cron_refuses_and_what_only_some_accept() {
        for bad in [
            "61 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "x * * * *",
            "*/0 * * * *",
            "* * *",
        ] {
            assert!(matches!(read(bad), Parsed::Bad(_)), "{bad}");
        }
        for unsure in [
            "0~30 * * * *",
            "5/10 * * * *",
            "* * L * *",
            "@every_minute",
            "0 22-2 * * *",
        ] {
            assert_eq!(read(unsure), Parsed::Unsure, "{unsure}");
        }
        assert_eq!(read("@reboot"), Parsed::Reboot);
    }
}
