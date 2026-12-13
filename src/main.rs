mod identity;
mod reminders;
mod store;
mod when;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Local, NaiveDate};
use clap::{Parser, Subcommand};
use serde::Serialize;

use store::{EventChanges, EventInfo, Freq, Repeat, Store, apply, event_info};
use when::{
    When, add_duration, advance_day, end_of_day, parse_duration, parse_event_time, parse_when,
    start_of_day,
};

/// rcal — read and change your Apple Calendar and Reminders from the terminal.
///
/// Dates: YYYY-MM-DD, "YYYY-MM-DD HH:MM", HH:MM (today), today, tomorrow.
/// Durations: 45m, 2h, 1h30m.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Print JSON instead of text
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

/// Repeat and alert options shared by `add` and `update`.
#[derive(clap::Args)]
struct Extras {
    /// Repeat: daily, weekly, monthly, yearly (update: "none" stops it)
    #[arg(long, short)]
    repeat: Option<String>,
    /// With --repeat: every N days/weeks/months/years (default 1)
    #[arg(long, requires = "repeat")]
    every: Option<i64>,
    /// With --repeat: last day it can happen
    #[arg(long, requires = "repeat")]
    until: Option<String>,
    /// Alert this long before the start: 0, 10m, 1h, 1d (repeat for more).
    /// All-day events count from 09:00 that day.
    #[arg(long, short = 'A')]
    alert: Vec<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read and change your Apple Reminders
    #[command(visible_alias = "r")]
    Reminders {
        #[command(subcommand)]
        cmd: reminders::Cmd,
    },

    /// List the accounts macOS syncs calendars from (iCloud, Google, ...)
    Accounts {
        /// Open System Settings > Internet Accounts to add one (e.g. Google)
        #[arg(long)]
        add: bool,
    },

    /// List your calendars
    Calendars {
        /// Only this account's calendars (name, id, or kind like google/icloud)
        #[arg(long, short)]
        account: Option<String>,
    },

    /// List events (default: today and the next 6 days)
    #[command(visible_alias = "ls")]
    List {
        /// First day to show
        #[arg(long, default_value = "today")]
        from: String,
        /// Day to stop at (not included); overrides --days
        #[arg(long)]
        to: Option<String>,
        /// How many days to show
        #[arg(long, short, default_value_t = 7)]
        days: i64,
        /// Only these calendars (name, Account/Name or id; repeat for more)
        #[arg(long, short)]
        calendar: Vec<String>,
        /// Only these accounts' calendars (e.g. google, icloud; repeat for more)
        #[arg(long, short)]
        account: Vec<String>,
    },

    /// List today's events, plus reminders due today or overdue
    Today {
        /// Only these calendars' events (leaves reminders out)
        #[arg(long, short)]
        calendar: Vec<String>,
        /// Only these accounts' events (leaves reminders out)
        #[arg(long, short)]
        account: Vec<String>,
    },

    /// Show one event in full
    Show {
        id: String,
        /// For a repeating event: the day of the occurrence
        #[arg(long)]
        on: Option<String>,
    },

    /// Create an event
    Add {
        title: String,
        /// When it starts. A date alone makes an all-day event.
        #[arg(long, short)]
        start: String,
        /// When it ends (for all-day events: the last day)
        #[arg(long, short, conflicts_with = "duration")]
        end: Option<String>,
        /// How long it lasts (default 1h)
        #[arg(long, short)]
        duration: Option<String>,
        /// Make it an all-day event
        #[arg(long)]
        all_day: bool,
        /// Calendar name or id (default: your default calendar)
        #[arg(long, short)]
        calendar: Option<String>,
        #[arg(long, short, allow_hyphen_values = true)]
        location: Option<String>,
        #[arg(long, short, allow_hyphen_values = true)]
        notes: Option<String>,
        #[command(flatten)]
        extras: Extras,
    },

    /// Change an event. Pass "" to clear --location or --notes.
    #[command(visible_alias = "edit")]
    Update {
        id: String,
        /// For a repeating event: the day of the occurrence to change
        #[arg(long)]
        on: Option<String>,
        /// Change this and all later occurrences of a repeating event
        #[arg(long)]
        all_future: bool,
        #[arg(long, short, allow_hyphen_values = true)]
        title: Option<String>,
        /// New start (keeps the event's length unless --end/--duration is given)
        #[arg(long, short)]
        start: Option<String>,
        #[arg(long, short, conflicts_with = "duration")]
        end: Option<String>,
        #[arg(long, short)]
        duration: Option<String>,
        #[arg(long, conflicts_with = "timed")]
        all_day: bool,
        /// Turn an all-day event into a timed one
        #[arg(long)]
        timed: bool,
        #[arg(long, short)]
        calendar: Option<String>,
        #[arg(long, short, allow_hyphen_values = true)]
        location: Option<String>,
        #[arg(long, short, allow_hyphen_values = true)]
        notes: Option<String>,
        #[command(flatten)]
        extras: Extras,
        /// Remove all alerts
        #[arg(long, conflicts_with = "alert")]
        no_alerts: bool,
        /// Allow --repeat to replace a recurrence that rcal cannot represent
        #[arg(long, requires = "repeat")]
        replace_complex_repeat: bool,
    },

    /// Delete an event
    #[command(visible_alias = "rm")]
    Delete {
        id: String,
        /// For a repeating event: the day of the occurrence to delete
        #[arg(long)]
        on: Option<String>,
        /// Delete this and all later occurrences of a repeating event
        #[arg(long)]
        all_future: bool,
    },
}

fn main() {
    // Parse first so --help and argument errors don't spawn a second process.
    let cli = Cli::parse();
    let json = cli.json;
    // Match other CLI tools when a consumer such as `head` closes the pipe.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if !matches!(cli.cmd, Cmd::Accounts { add: true }) {
        if !objc2::available!(macos = 14.0) {
            exit_with_error(json, &anyhow::anyhow!("rcal needs macOS 14 or later"));
        }
        if let Some(code) = identity::run_self_responsible() {
            std::process::exit(code);
        }
    }
    if let Err(e) = run(cli) {
        exit_with_error(json, &e);
    }
}

fn exit_with_error(json: bool, e: &anyhow::Error) -> ! {
    if json {
        eprintln!("{}", serde_json::json!({"error": format!("{e:#}")}));
    } else {
        eprintln!("rcal: {e:#}");
    }
    std::process::exit(1);
}

fn run(cli: Cli) -> Result<()> {
    if let Cmd::Accounts { add: true } = cli.cmd {
        return open_internet_accounts(cli.json);
    }
    let json = cli.json;

    match cli.cmd {
        Cmd::Reminders { cmd } => reminders::run(cmd, json)?,

        Cmd::Accounts { .. } => {
            let accounts = Store::open()?.accounts();
            if json {
                return print_json(&accounts);
            }
            for a in &accounts {
                let n = if a.calendars == 1 {
                    "calendar"
                } else {
                    "calendars"
                };
                println!("{:<32} {:<11} {:>2} {n}", a.title, a.kind, a.calendars);
            }
            if accounts.is_empty() {
                println!(
                    "No calendar accounts. Run `rcal accounts --add` to open Internet Accounts."
                );
            }
        }

        Cmd::Calendars { account } => {
            let cals = Store::open()?.calendars(account.as_deref())?;
            if json {
                return print_json(&cals);
            }
            let mut last = None;
            for c in &cals {
                if last != Some(&c.account) {
                    if last.is_some() {
                        println!();
                    }
                    println!("{}", c.account);
                    last = Some(&c.account);
                }
                let ro = if c.writable { "" } else { "  (read-only)" };
                println!("  {:<30} {}{ro}", c.title, c.id);
            }
        }

        Cmd::List {
            from,
            to,
            days,
            calendar,
            account,
        } => {
            let from = parse_when(&from)?.at.date_naive();
            let to = match to {
                Some(t) => parse_when(&t)?.at.date_naive(),
                None => advance_day(
                    from,
                    u64::try_from(days).context("--days must be positive")?,
                )?,
            };
            let (from, to) = list_range(from, to)?;
            let events = events_in(&Store::open()?, from, to, &calendar, &account)?;
            if json {
                return print_json(&events);
            }
            print_events(&events, from);
        }

        Cmd::Today { calendar, account } => {
            let today = Local::now().date_naive();
            let (from, to) = list_range(today, advance_day(today, 1)?)?;
            let events = events_in(&Store::open()?, from, to, &calendar, &account)?;
            // A calendar or account filter asks for events only. A reminders
            // problem (such as no access) must not hide the day's events.
            let due = (calendar.is_empty() && account.is_empty())
                .then(|| reminders::due_by(today))
                .and_then(|found| {
                    found
                        .inspect_err(|e| eprintln!("rcal: reminders not shown: {e:#}"))
                        .ok()
                });
            if json {
                return print_json(&serde_json::json!({"events": events, "reminders": due}));
            }
            print_events(&events, from);
            reminders::print_due(due.as_deref().unwrap_or_default(), today);
        }

        Cmd::Show { id, on } => {
            // The event reads its details from the store, so keep it open.
            let store = Store::open()?;
            let ev = store.find_event(&id, day_of(on.as_deref())?)?;
            let info = event_info(&ev)?;
            if json {
                return print_json(&info);
            }
            print_detail(&info);
        }

        Cmd::Add {
            title,
            start,
            end,
            duration,
            all_day,
            calendar,
            location,
            notes,
            extras,
        } => {
            let (repeat, alerts) = parse_extras(&extras, false)?;
            let start = parse_when(&start)?;
            let end = end
                .as_deref()
                .map(|w| parse_event_time(w, start.at.date_naive()))
                .transpose()?;
            let all_day = all_day
                || (start.date_only && duration.is_none() && end.is_none_or(|e| e.date_only));

            let (s, e) = if all_day {
                validate_all_day(Some(start), end, duration.as_deref())?;
                let first = start.at.date_naive();
                all_day_range(first, end.map_or(first, |w| w.at.date_naive()))?
            } else {
                (
                    start.at,
                    timed_end(start.at, end, duration.as_deref(), Duration::hours(1))?,
                )
            };
            if e <= s && !all_day {
                bail!("the event must end after it starts");
            }

            ensure_repeat_end(repeat, s)?;
            let store = Store::open()?;
            let cal = match calendar {
                Some(c) => store.find_calendar(&c)?,
                None => store.default_calendar()?,
            };
            store::ensure_writable(&cal)?;
            let ev = store.new_event();
            apply(
                &ev,
                &EventChanges {
                    title: Some(&title),
                    start: Some(s),
                    end: Some(e),
                    all_day: Some(all_day),
                    calendar: Some(&cal),
                    location: location.as_deref(),
                    notes: notes.as_deref(),
                    repeat,
                    alerts,
                },
            );
            store.save(&ev, false)?;
            report("Created", &event_info(&ev)?, json)?;
        }

        Cmd::Update {
            id,
            on,
            all_future,
            title,
            start,
            end,
            duration,
            all_day,
            timed,
            calendar,
            location,
            notes,
            extras,
            no_alerts,
            replace_complex_repeat,
        } => {
            let (repeat, mut alerts) = parse_extras(&extras, true)?;
            if no_alerts {
                alerts = Some(vec![]);
            }
            let make_all_day = if all_day {
                Some(true)
            } else if timed {
                Some(false)
            } else {
                None
            };
            if title.is_none()
                && start.is_none()
                && end.is_none()
                && duration.is_none()
                && make_all_day.is_none()
                && calendar.is_none()
                && location.is_none()
                && notes.is_none()
                && repeat.is_none()
                && alerts.is_none()
            {
                bail!("update requires at least one change");
            }
            let day = day_of(on.as_deref())?;
            let store = Store::open()?;
            let ev = store.find_event(&id, day)?;
            let before = event_info(&ev)?;
            if repeat.is_some() && before.complex_repeat && !replace_complex_repeat {
                bail!(
                    "this event has a complex recurrence; pass --replace-complex-repeat to overwrite it"
                );
            }
            let (s, e) = plan_update_times(
                &before,
                start.as_deref(),
                end.as_deref(),
                duration.as_deref(),
                make_all_day,
            )?
            .map_or((None, None), |(s, e)| (Some(s), Some(e)));
            ensure_repeat_end(repeat, s.unwrap_or(before.start))?;
            if make_all_day.is_some_and(|a| a != before.all_day)
                && !before.alerts_minutes_before.is_empty()
                && alerts.is_none()
            {
                bail!(
                    "changing between timed and all-day would change the meaning of existing relative alerts; pass --alert or --no-alerts explicitly"
                );
            }
            store::ensure_event_writable(&ev)?;
            let cal = calendar.map(|c| store.find_calendar(&c)).transpose()?;
            if let Some(cal) = &cal {
                store::ensure_writable(cal)?;
            }
            apply(
                &ev,
                &EventChanges {
                    title: title.as_deref(),
                    start: s,
                    end: e,
                    all_day: make_all_day,
                    calendar: cal.as_deref(),
                    location: location.as_deref(),
                    notes: notes.as_deref(),
                    repeat,
                    alerts,
                },
            );
            // Without --on, a repeating event is changed as a whole series
            // (saving from its first occurrence onward). With --on, only that
            // occurrence changes unless --all-future is given.
            store.save(&ev, all_future || (before.recurring && on.is_none()))?;
            report("Updated", &event_info(&ev)?, json)?;
        }

        Cmd::Delete { id, on, all_future } => {
            let day = day_of(on.as_deref())?;
            let store = Store::open()?;
            let ev = store.find_event(&id, day)?;
            let info = event_info(&ev)?;
            if info.recurring && on.is_none() && !all_future {
                bail!(
                    "'{}' repeats. Pass --on YYYY-MM-DD to delete one occurrence, \
                     or add --all-future to delete it and every later one.",
                    info.title
                );
            }
            store.remove(&ev, all_future)?;
            report("Deleted", &info, json)?;
        }
    }
    Ok(())
}

fn events_in(
    store: &Store,
    from: DateTime<Local>,
    to: DateTime<Local>,
    cals: &[String],
    accounts: &[String],
) -> Result<Vec<EventInfo>> {
    let filter = if cals.is_empty() && accounts.is_empty() {
        None
    } else {
        let mut chosen = cals
            .iter()
            .map(|c| store.find_calendar(c))
            .collect::<Result<Vec<_>>>()?;
        for a in accounts {
            chosen.extend(store.account_calendars(a)?);
        }
        if chosen.is_empty() {
            bail!("those accounts have no calendars");
        }
        Some(chosen)
    };
    store
        .events(from, to, filter.as_deref())
        .iter()
        .map(|e| event_info(e))
        .collect()
}

fn print_events(events: &[EventInfo], from: DateTime<Local>) {
    if events.is_empty() {
        println!("No events.");
    }
    let mut day = None;
    for ev in events {
        let d = ev.start.max(from).date_naive();
        if day != Some(d) {
            if day.is_some() {
                println!();
            }
            println!("{}", d.format("%a %-d %b %Y"));
            day = Some(d);
        }
        println!(
            "  {:<13} {}  · {}{}",
            time_range(ev),
            ev.title,
            ev.calendar,
            if ev.recurring { " ↻" } else { "" }
        );
        println!("  {:<13} {}", "", ev.id);
    }
}

type TimeRange = (DateTime<Local>, DateTime<Local>);

fn list_range(from: NaiveDate, to: NaiveDate) -> Result<TimeRange> {
    let days = (to - from).num_days();
    if days <= 0 {
        bail!("the list end must be after its start (and --days must be positive)");
    }
    // EventKit truncates queries longer than four years. Use a conservative
    // day limit so no accepted range is silently shortened.
    if days > 4 * 365 {
        bail!("EventKit limits a list query to four years; use ranges of at most 1460 days");
    }
    Ok((start_of_day(from)?, start_of_day(to)?))
}

fn plan_update_times(
    before: &EventInfo,
    start: Option<&str>,
    end: Option<&str>,
    duration: Option<&str>,
    make_all_day: Option<bool>,
) -> Result<Option<TimeRange>> {
    if start.is_none() && end.is_none() && duration.is_none() && make_all_day.is_none() {
        return Ok(None);
    }
    let original = before.start.date_naive();
    let start = start.map(|w| parse_event_time(w, original)).transpose()?;
    let new_start = start.map_or(before.start, |w| w.at);
    let first = new_start.date_naive();
    if make_all_day.unwrap_or(before.all_day) {
        let end = end.map(|w| parse_event_time(w, first)).transpose()?;
        validate_all_day(start, end, duration)?;
        let last = if let Some(end) = end {
            end.at.date_naive()
        } else {
            let extra_days = (last_day(before) - original).num_days().max(0) as u64;
            advance_day(first, extra_days)?
        };
        return all_day_range(first, last).map(Some);
    }

    // An end-only time keeps the original end date for an overnight event.
    let end_date = if start.is_some() {
        first
    } else {
        before.end.date_naive()
    };
    let end = end.map(|w| parse_event_time(w, end_date)).transpose()?;
    let length = if before.all_day {
        Duration::hours(1)
    } else {
        before.end - before.start
    };
    let new_end = timed_end(new_start, end, duration, length)?;
    if new_end <= new_start {
        bail!("the event must end after it starts");
    }
    Ok(Some((new_start, new_end)))
}

fn timed_end(
    start: DateTime<Local>,
    end: Option<When>,
    duration: Option<&str>,
    default: Duration,
) -> Result<DateTime<Local>> {
    if let Some(end) = end {
        if end.date_only {
            bail!("a timed event needs an end time; pass a date and time or --duration");
        }
        return Ok(end.at);
    }
    add_duration(
        start,
        duration.map(parse_duration).transpose()?.unwrap_or(default),
    )
}

fn validate_all_day(start: Option<When>, end: Option<When>, duration: Option<&str>) -> Result<()> {
    if duration.is_some()
        || start.is_some_and(|w| !w.date_only)
        || end.is_some_and(|w| !w.date_only)
    {
        bail!("all-day events take dates only; use --end for the last day, not --duration");
    }
    Ok(())
}

/// An all-day event covers whole days: from the start day to the last day.
fn all_day_range(first: NaiveDate, last: NaiveDate) -> Result<TimeRange> {
    if last < first {
        bail!("the last day is before the first day");
    }
    Ok((start_of_day(first)?, end_of_day(last)?))
}

/// The last day an event covers (an end at exactly midnight belongs to the day before).
fn last_day(ev: &EventInfo) -> NaiveDate {
    let date = ev.end.date_naive();
    if ev.end > ev.start && ev.end.time() == chrono::NaiveTime::MIN {
        date.pred_opt().unwrap_or(date)
    } else {
        date
    }
}

fn day_of(on: Option<&str>) -> Result<Option<DateTime<Local>>> {
    on.map(|s| start_of_day(parse_when(s)?.at.date_naive()))
        .transpose()
}

fn time_range(ev: &EventInfo) -> String {
    if ev.all_day {
        "all day".into()
    } else if ev.start.date_naive() == ev.end.date_naive() {
        format!("{}–{}", ev.start.format("%H:%M"), ev.end.format("%H:%M"))
    } else {
        format!("{}–{} →", ev.start.format("%H:%M"), ev.end.format("%H:%M"))
    }
}

fn when_text(ev: &EventInfo) -> String {
    if ev.all_day {
        let (a, b) = (ev.start.date_naive(), last_day(ev));
        if a == b {
            format!("{}, all day", a.format("%a %-d %b %Y"))
        } else {
            format!(
                "{} – {}, all day",
                a.format("%a %-d %b %Y"),
                b.format("%a %-d %b %Y")
            )
        }
    } else if ev.start.date_naive() == ev.end.date_naive() {
        format!(
            "{} {}–{}",
            ev.start.format("%a %-d %b %Y"),
            ev.start.format("%H:%M"),
            ev.end.format("%H:%M")
        )
    } else {
        format!(
            "{} – {}",
            ev.start.format("%a %-d %b %Y %H:%M"),
            ev.end.format("%a %-d %b %Y %H:%M")
        )
    }
}

fn print_detail(ev: &EventInfo) {
    println!("{}", ev.title);
    println!(
        "  When:      {}{}",
        when_text(ev),
        if ev.recurring { "  (repeats)" } else { "" }
    );
    if let Some(r) = &ev.repeat {
        println!("  Repeats:   {r}");
    }
    if !ev.alerts_minutes_before.is_empty() {
        let a: Vec<String> = ev
            .alerts_minutes_before
            .iter()
            .map(|m| alert_text(*m, ev.all_day))
            .collect();
        println!("  Alerts:    {}", a.join(", "));
    }
    if !ev.absolute_alerts.is_empty() {
        let dates: Vec<_> = ev
            .absolute_alerts
            .iter()
            .map(DateTime::to_rfc3339)
            .collect();
        println!("  Absolute alerts: {}", dates.join(", "));
    }
    println!("  Calendar:  {}", ev.calendar);
    if let Some(l) = &ev.location {
        println!("  Location:  {l}");
    }
    if let Some(n) = &ev.notes {
        println!("  Notes:     {}", n.replace('\n', "\n             "));
    }
    println!("  Id:        {}", ev.id);
}

fn report(verb: &str, ev: &EventInfo, json: bool) -> Result<()> {
    if json {
        return print_json(ev);
    }
    println!("{verb}: {} — {} · {}", ev.title, when_text(ev), ev.calendar);
    if verb != "Deleted" {
        println!("  id: {}", ev.id);
    }
    Ok(())
}

fn print_json<T: Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// Opens System Settings at Internet Accounts, where Google, iCloud,
/// Exchange and other calendar accounts are added.
fn open_internet_accounts(json: bool) -> Result<()> {
    let ok = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.Internet-Accounts-Settings.extension")
        .status()?
        .success();
    if !ok {
        bail!("couldn't open System Settings; open it and go to Internet Accounts");
    }
    if json {
        return print_json(&serde_json::json!({"opened": true}));
    }
    println!("Opened System Settings > Internet Accounts.");
    println!("Add an account, turn on Calendars for it, then run `rcal accounts`.");
    Ok(())
}

type Extra = (Option<Option<Repeat>>, Option<Vec<i64>>);

fn ensure_repeat_end(repeat: Option<Option<Repeat>>, start: DateTime<Local>) -> Result<()> {
    if repeat
        .flatten()
        .and_then(|r| r.until)
        .is_some_and(|end| end < start)
    {
        bail!("--until must not be before the event starts");
    }
    Ok(())
}

fn parse_extras(x: &Extras, allow_none: bool) -> Result<Extra> {
    let repeat = match x.repeat.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None => None,
        Some("none") if allow_none => {
            if x.every.is_some() || x.until.is_some() {
                bail!("--every and --until cannot be used with --repeat none");
            }
            Some(None)
        }
        Some(f) => {
            let freq = match f {
                "daily" | "day" => Freq::Daily,
                "weekly" | "week" => Freq::Weekly,
                "monthly" | "month" => Freq::Monthly,
                "yearly" | "year" | "annually" => Freq::Yearly,
                _ => bail!(
                    "--repeat takes daily, weekly, monthly or yearly{}",
                    if allow_none { " (or none)" } else { "" }
                ),
            };
            let every = x.every.unwrap_or(1);
            if every < 1 {
                bail!("--every must be 1 or more");
            }
            let until = match &x.until {
                Some(u) => Some(end_of_day(parse_when(u)?.at.date_naive())?),
                None => None,
            };
            Some(Some(Repeat { freq, every, until }))
        }
    };
    let alerts = if x.alert.is_empty() {
        None
    } else {
        Some(
            x.alert
                .iter()
                .map(|a| parse_duration(a).map(|d| d.num_minutes()))
                .collect::<Result<Vec<_>>>()?,
        )
    };
    Ok((repeat, alerts))
}

fn alert_text(mins: i64, all_day: bool) -> String {
    if all_day {
        if (0..=9 * 60).contains(&mins) {
            let t = chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap() - Duration::minutes(mins);
            return format!("{} that day", t.format("%H:%M"));
        }
        return format!("{mins} min before 09:00 that day");
    }
    match mins {
        0 => "at start".into(),
        m if m % 1440 == 0 => format!("{} day(s) before", m / 1440),
        m if m % 60 == 0 => format!("{}h before", m / 60),
        m => format!("{m} min before"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(start: &str, end: &str, all_day: bool) -> EventInfo {
        EventInfo {
            id: "test".into(),
            title: "Test".into(),
            start: parse_when(start).unwrap().at,
            end: parse_when(end).unwrap().at,
            all_day,
            calendar: String::new(),
            account: String::new(),
            location: None,
            notes: None,
            recurring: false,
            repeat: None,
            complex_repeat: false,
            alerts_minutes_before: vec![],
            absolute_alerts: vec![],
        }
    }

    #[test]
    fn metadata_edit_does_not_validate_existing_zero_length() {
        let ev = event("2030-06-10 10:00", "2030-06-10 10:00", false);
        assert_eq!(
            plan_update_times(&ev, None, None, None, None).unwrap(),
            None
        );
        assert!(plan_update_times(&ev, None, None, Some("0"), None).is_err());
    }

    #[test]
    fn moving_all_day_event_preserves_day_count() {
        let ev = event("2030-06-10", "2030-06-13", true); // exclusive midnight from Calendar
        let (s, e) = plan_update_times(&ev, Some("2030-07-10"), None, None, None)
            .unwrap()
            .unwrap();
        assert_eq!(s.date_naive().to_string(), "2030-07-10");
        assert_eq!(e.date_naive().to_string(), "2030-07-12");
        assert!(plan_update_times(&ev, Some("10:00"), None, None, None).is_err());
        assert!(plan_update_times(&ev, None, None, Some("2h"), None).is_err());
    }

    #[test]
    fn overnight_event_end_time_keeps_end_date() {
        let ev = event("2030-06-10 22:00", "2030-06-11 01:00", false);
        let (_, e) = plan_update_times(&ev, None, Some("02:00"), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(e.format("%F %R").to_string(), "2030-06-11 02:00");
    }

    #[test]
    fn dst_ranges_end_at_local_midnight() {
        // A subprocess lets us choose a timezone without mutating the test runner's environment.
        const CHILD: &str = "RCAL_TEST_DST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::dst_ranges_end_at_local_midnight"])
                .env("TZ", "America/New_York")
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        for (date, hours) in [("2026-03-08", 23), ("2026-11-01", 25)] {
            let from = date.parse().unwrap();
            let (s, e) = list_range(from, advance_day(from, 1).unwrap()).unwrap();
            assert_eq!((e - s).num_hours(), hours);
            assert_eq!(
                end_of_day(from).unwrap().format("%T").to_string(),
                "23:59:59"
            );
        }
        assert!(parse_when("2026-11-01 01:30").is_err());
        assert!(parse_when("2026-03-08 02:30").is_err());
    }
}
