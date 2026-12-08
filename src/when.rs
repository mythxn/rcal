//! Parsing of the date, time and duration strings the CLI accepts.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};

/// A point in time given on the command line, remembering whether the user
/// gave only a date (which makes an event all-day by default).
#[derive(Debug, Clone, Copy)]
pub struct When {
    pub at: DateTime<Local>,
    pub date_only: bool,
}

/// Accepts `today`, `tomorrow`, `yesterday`, `YYYY-MM-DD`,
/// `YYYY-MM-DD HH:MM[:SS]` (or with a `T`), and a bare `HH:MM` for today.
pub fn parse_when(input: &str) -> Result<When> {
    let s = input.trim();
    let today = Local::now().date_naive();

    let date_only = |d: NaiveDate| -> Result<When> {
        Ok(When { at: local(d.and_time(NaiveTime::MIN))?, date_only: true })
    };

    match s.to_ascii_lowercase().as_str() {
        "today" => return date_only(today),
        "tomorrow" => return date_only(today + Duration::days(1)),
        "yesterday" => return date_only(today - Duration::days(1)),
        _ => {}
    }

    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return date_only(d);
    }
    for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(When { at: local(dt)?, date_only: false });
        }
    }
    for fmt in ["%H:%M", "%H:%M:%S"] {
        if let Ok(t) = NaiveTime::parse_from_str(s, fmt) {
            return Ok(When { at: local(today.and_time(t))?, date_only: false });
        }
    }
    bail!(
        "can't read date '{input}': use YYYY-MM-DD, 'YYYY-MM-DD HH:MM', HH:MM, today or tomorrow"
    )
}

/// Accepts `90`, `90m`, `2h`, `1h30m`, `1d`.
pub fn parse_duration(input: &str) -> Result<Duration> {
    let s = input.trim().to_ascii_lowercase();
    if let Ok(mins) = s.parse::<i64>() {
        return Ok(Duration::minutes(mins));
    }
    let mut total = Duration::zero();
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: i64 = num.parse().with_context(|| format!("bad duration '{input}'"))?;
        num.clear();
        total += match c {
            'd' => Duration::days(n),
            'h' => Duration::hours(n),
            'm' => Duration::minutes(n),
            _ => bail!("bad duration '{input}': use e.g. 45m, 2h or 1h30m"),
        };
    }
    if !num.is_empty() || total.is_zero() {
        bail!("bad duration '{input}': use e.g. 45m, 2h or 1h30m");
    }
    Ok(total)
}

fn local(dt: NaiveDateTime) -> Result<DateTime<Local>> {
    Local
        .from_local_datetime(&dt)
        .earliest()
        .ok_or_else(|| anyhow!("{dt} doesn't exist in the local time zone"))
}

pub fn start_of_day(d: NaiveDate) -> Result<DateTime<Local>> {
    local(d.and_time(NaiveTime::MIN))
}
