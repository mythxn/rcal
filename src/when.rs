//! Parsing of the date, time and duration strings the CLI accepts.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Days, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};

#[derive(Debug, Clone, Copy)]
pub struct When {
    pub at: DateTime<Local>,
    pub date_only: bool,
}

pub fn parse_when(input: &str) -> Result<When> {
    let today = Local::now().date_naive();
    parse_when_on(input, today, today)
}

/// A bare time uses `time_date`; relative dates still refer to today.
pub fn parse_event_time(input: &str, time_date: NaiveDate) -> Result<When> {
    parse_when_on(input, Local::now().date_naive(), time_date)
}

fn parse_when_on(input: &str, today: NaiveDate, time_date: NaiveDate) -> Result<When> {
    let s = input.trim();
    let date_only = |d| {
        Ok(When {
            at: start_of_day(d)?,
            date_only: true,
        })
    };

    match s.to_ascii_lowercase().as_str() {
        "today" => return date_only(today),
        "tomorrow" => return date_only(advance_day(today, 1)?),
        "yesterday" => return date_only(today.pred_opt().context("date out of range")?),
        _ => {}
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return date_only(d);
    }
    for fmt in [
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(When {
                at: local(dt)?,
                date_only: false,
            });
        }
    }
    for fmt in ["%H:%M", "%H:%M:%S"] {
        if let Ok(t) = NaiveTime::parse_from_str(s, fmt) {
            return Ok(When {
                at: local(time_date.and_time(t))?,
                date_only: false,
            });
        }
    }
    bail!("can't read date '{input}': use YYYY-MM-DD, 'YYYY-MM-DD HH:MM', HH:MM, today or tomorrow")
}

/// Accepts nonnegative minutes or a combination of days, hours and minutes.
pub fn parse_duration(input: &str) -> Result<Duration> {
    let s = input.trim().to_ascii_lowercase();
    let invalid = || anyhow!("bad duration '{input}': use e.g. 45m, 2h or 1h30m");
    if s.is_empty() {
        return Err(invalid());
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s
            .parse()
            .ok()
            .and_then(Duration::try_minutes)
            .ok_or_else(invalid);
    }
    let mut total = Duration::zero();
    let mut digits = 0;
    for (i, c) in s.char_indices() {
        if c.is_ascii_digit() {
            continue;
        }
        let n = s[digits..i].parse().map_err(|_| invalid())?;
        let part = match c {
            'd' => Duration::try_days(n),
            'h' => Duration::try_hours(n),
            'm' => Duration::try_minutes(n),
            _ => return Err(invalid()),
        };
        total = part
            .and_then(|part| total.checked_add(&part))
            .ok_or_else(invalid)?;
        digits = i + c.len_utf8();
    }
    if digits != s.len() {
        return Err(invalid());
    }
    Ok(total)
}

fn local(dt: NaiveDateTime) -> Result<DateTime<Local>> {
    Local
        .from_local_datetime(&dt)
        .single()
        .ok_or_else(|| anyhow!("{dt} is ambiguous or doesn't exist in the local time zone"))
}

pub fn start_of_day(d: NaiveDate) -> Result<DateTime<Local>> {
    local(d.and_time(NaiveTime::MIN))
}

pub fn advance_day(d: NaiveDate, days: u64) -> Result<NaiveDate> {
    d.checked_add_days(Days::new(days))
        .context("date out of range")
}

pub fn end_of_day(d: NaiveDate) -> Result<DateTime<Local>> {
    start_of_day(advance_day(d, 1)?)?
        .checked_sub_signed(Duration::seconds(1))
        .context("date out of range")
}

pub fn add_duration(start: DateTime<Local>, duration: Duration) -> Result<DateTime<Local>> {
    start
        .checked_add_signed(duration)
        .context("event end is out of range")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_checked_and_nonnegative() {
        for (input, minutes) in [
            ("45", 45),
            ("1h30m", 90),
            ("1d2h", 1560),
            ("0", 0),
            ("0m", 0),
        ] {
            assert_eq!(parse_duration(input).unwrap().num_minutes(), minutes);
        }
        for input in [
            "",
            "-5",
            "1h30",
            "5s",
            "999999999999d",
            "100000000000d100000000000d",
        ] {
            assert!(parse_duration(input).is_err(), "{input}");
        }
    }

    #[test]
    fn update_bare_time_keeps_target_date() {
        let today = NaiveDate::from_ymd_opt(2030, 5, 8).unwrap();
        let original = NaiveDate::from_ymd_opt(2030, 6, 5).unwrap();
        assert_eq!(
            parse_when_on("10:00", today, original)
                .unwrap()
                .at
                .date_naive(),
            original
        );
        assert_eq!(
            parse_when_on("today", today, original)
                .unwrap()
                .at
                .date_naive(),
            today
        );
    }

    #[test]
    fn days_advance_by_date() {
        let d = NaiveDate::from_ymd_opt(2024, 2, 28).unwrap();
        assert_eq!(advance_day(d, 2).unwrap().to_string(), "2024-03-01");
        assert!(advance_day(d, u64::MAX).is_err());
    }
}
