mod identity;
mod store;
mod when;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Local};
use clap::{Parser, Subcommand};
use serde::Serialize;

use store::{EventChanges, EventInfo, Freq, Repeat, Store, apply, event_info};
use when::{When, parse_duration, parse_when, start_of_day};

/// rcal — read and change your Apple Calendar from the terminal.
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

    /// List today's events
    Today {
        #[arg(long, short)]
        calendar: Vec<String>,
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
    if let Some(code) = identity::run_self_responsible() {
        std::process::exit(code);
    }
    if let Err(e) = run(cli) {
        eprintln!("rcal: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Cmd::Accounts { add: true } = cli.cmd {
        return open_internet_accounts();
    }
    let store = Store::open()?;
    let json = cli.json;

    match cli.cmd {
        Cmd::Accounts { .. } => {
            let accounts = store.accounts();
            if json {
                return print_json(&accounts);
            }
            for a in &accounts {
                let n = if a.calendars == 1 { "calendar" } else { "calendars" };
                println!("{:<32} {:<11} {:>2} {n}", a.title, a.kind, a.calendars);
            }
            if !accounts.iter().any(|a| a.kind == "Google") {
                println!();
                println!("No Google account yet. Run `rcal accounts --add`, sign in to Google,");
                println!("and make sure Calendars is turned on for it.");
            }
        }

        Cmd::Calendars { account } => {
            let cals = store.calendars(account.as_deref())?;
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

        Cmd::List { from, to, days, calendar, account } => {
            let from = start_of_day(parse_when(&from)?.at.date_naive())?;
            let to = match to {
                Some(t) => start_of_day(parse_when(&t)?.at.date_naive())?,
                None => from + Duration::days(days.max(1)),
            };
            list(&store, from, to, &calendar, &account, json)?;
        }

        Cmd::Today { calendar, account } => {
            let from = start_of_day(Local::now().date_naive())?;
            list(&store, from, from + Duration::days(1), &calendar, &account, json)?;
        }

        Cmd::Show { id, on } => {
            let ev = store.find_event(&id, day_of(on.as_deref())?)?;
            let info = event_info(&ev);
            if json {
                return print_json(&info);
            }
            print_detail(&info);
        }

        Cmd::Add { title, start, end, duration, all_day, calendar, location, notes, extras } => {
            let (repeat, alerts) = parse_extras(&extras, false)?;
            let start = parse_when(&start)?;
            let end = end.as_deref().map(parse_when).transpose()?;
            let all_day = all_day || (start.date_only && duration.is_none() && end.is_none_or(|e| e.date_only));

            let (s, e) = if all_day {
                all_day_range(start, end)?
            } else {
                let e = match (end, duration) {
                    (Some(e), _) => e.at,
                    (None, Some(d)) => start.at + parse_duration(&d)?,
                    (None, None) => start.at + Duration::hours(1),
                };
                (start.at, e)
            };
            if e <= s && !all_day {
                bail!("the event must end after it starts");
            }

            let cal = match calendar {
                Some(c) => store.find_calendar(&c)?,
                None => store.default_calendar()?,
            };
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
            report("Created", &event_info(&ev), json)?;
        }

        Cmd::Update {
            id, on, all_future, title, start, end, duration, all_day, timed, calendar, location, notes,
            extras, no_alerts,
        } => {
            let (repeat, mut alerts) = parse_extras(&extras, true)?;
            if no_alerts {
                alerts = Some(vec![]);
            }
            let ev = store.find_event(&id, day_of(on.as_deref())?)?;
            let before = event_info(&ev);
            let start = start.as_deref().map(parse_when).transpose()?;
            let end = end.as_deref().map(parse_when).transpose()?;
            let make_all_day = if all_day { Some(true) } else if timed { Some(false) } else { None };
            let is_all_day = make_all_day.unwrap_or(before.all_day);

            let (mut s, mut e) = (None, None);
            if is_all_day {
                if start.is_some() || end.is_some() || make_all_day == Some(true) {
                    let st = start.unwrap_or(When { at: before.start, date_only: true });
                    let en = end.or_else(|| {
                        start.is_none().then_some(When { at: last_day(&before), date_only: true })
                    });
                    let (a, b) = all_day_range(st, en)?;
                    (s, e) = (Some(a), Some(b));
                }
            } else {
                let new_start = start.map(|w| w.at).unwrap_or(before.start);
                let length = if before.all_day { Duration::hours(1) } else { before.end - before.start };
                let new_end = match (end, duration.as_deref()) {
                    (Some(e), _) => e.at,
                    (None, Some(d)) => new_start + parse_duration(d)?,
                    (None, None) => new_start + length,
                };
                if new_end <= new_start {
                    bail!("the event must end after it starts");
                }
                if start.is_some() || end.is_some() || duration.is_some() || make_all_day.is_some() {
                    (s, e) = (Some(new_start), Some(new_end));
                }
            }

            let cal = calendar.map(|c| store.find_calendar(&c)).transpose()?;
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
            report("Updated", &event_info(&ev), json)?;
        }

        Cmd::Delete { id, on, all_future } => {
            let ev = store.find_event(&id, day_of(on.as_deref())?)?;
            let info = event_info(&ev);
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

fn list(
    store: &Store,
    from: DateTime<Local>,
    to: DateTime<Local>,
    cals: &[String],
    accounts: &[String],
    json: bool,
) -> Result<()> {
    let filter = if cals.is_empty() && accounts.is_empty() {
        None
    } else {
        let mut chosen = cals.iter().map(|c| store.find_calendar(c)).collect::<Result<Vec<_>>>()?;
        for a in accounts {
            chosen.extend(store.account_calendars(a)?);
        }
        if chosen.is_empty() {
            bail!("those accounts have no calendars");
        }
        Some(chosen)
    };
    let events: Vec<EventInfo> = store.events(from, to, filter.as_deref()).iter().map(|e| event_info(e)).collect();
    if json {
        return print_json(&events);
    }
    if events.is_empty() {
        println!("No events.");
        return Ok(());
    }
    let mut day = None;
    for ev in &events {
        let d = ev.start.max(from).date_naive();
        if day != Some(d) {
            if day.is_some() {
                println!();
            }
            println!("{}", d.format("%a %-d %b %Y"));
            day = Some(d);
        }
        println!("  {:<13} {}  · {}{}", time_range(ev), ev.title, ev.calendar, if ev.recurring { " ↻" } else { "" });
        println!("  {:<13} {}", "", ev.id);
    }
    Ok(())
}

/// An all-day event covers whole days: from the start day to the last day.
fn all_day_range(start: When, last: Option<When>) -> Result<(DateTime<Local>, DateTime<Local>)> {
    let first = start.at.date_naive();
    let last = last.map(|w| w.at.date_naive()).unwrap_or(first);
    if last < first {
        bail!("the last day is before the first day");
    }
    let s = start_of_day(first)?;
    let e = start_of_day(last)? + Duration::days(1) - Duration::seconds(1);
    Ok((s, e))
}

/// The last day an event covers (an end at exactly midnight belongs to the day before).
fn last_day(ev: &EventInfo) -> DateTime<Local> {
    ev.end - Duration::seconds(1)
}

fn day_of(on: Option<&str>) -> Result<Option<DateTime<Local>>> {
    on.map(|s| start_of_day(parse_when(s)?.at.date_naive())).transpose()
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
        let (a, b) = (ev.start.date_naive(), last_day(ev).date_naive());
        if a == b {
            format!("{}, all day", a.format("%a %-d %b %Y"))
        } else {
            format!("{} – {}, all day", a.format("%a %-d %b %Y"), b.format("%a %-d %b %Y"))
        }
    } else if ev.start.date_naive() == ev.end.date_naive() {
        format!("{} {}–{}", ev.start.format("%a %-d %b %Y"), ev.start.format("%H:%M"), ev.end.format("%H:%M"))
    } else {
        format!("{} – {}", ev.start.format("%a %-d %b %Y %H:%M"), ev.end.format("%a %-d %b %Y %H:%M"))
    }
}

fn print_detail(ev: &EventInfo) {
    println!("{}", ev.title);
    println!("  When:      {}{}", when_text(ev), if ev.recurring { "  (repeats)" } else { "" });
    if let Some(r) = &ev.repeat {
        println!("  Repeats:   {r}");
    }
    if !ev.alerts_minutes_before.is_empty() {
        let a: Vec<String> = ev.alerts_minutes_before.iter().map(|m| alert_text(*m, ev.all_day)).collect();
        println!("  Alerts:    {}", a.join(", "));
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
fn open_internet_accounts() -> Result<()> {
    let ok = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.Internet-Accounts-Settings.extension")
        .status()?
        .success();
    if !ok {
        bail!("couldn't open System Settings; open it and go to Internet Accounts");
    }
    println!("Opened System Settings > Internet Accounts.");
    println!("Add your Google account, turn on Calendars for it, then run `rcal accounts`.");
    Ok(())
}

type Extra = (Option<Option<Repeat>>, Option<Vec<i64>>);

fn parse_extras(x: &Extras, allow_none: bool) -> Result<Extra> {
    let repeat = match x.repeat.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None => None,
        Some("none") if allow_none => Some(None),
        Some(f) => {
            let freq = match f {
                "daily" | "day" => Freq::Daily,
                "weekly" | "week" => Freq::Weekly,
                "monthly" | "month" => Freq::Monthly,
                "yearly" | "year" | "annually" => Freq::Yearly,
                _ => bail!("--repeat takes daily, weekly, monthly or yearly{}", if allow_none { " (or none)" } else { "" }),
            };
            let every = x.every.unwrap_or(1);
            if every < 1 {
                bail!("--every must be 1 or more");
            }
            let until = match &x.until {
                Some(u) => Some(start_of_day(parse_when(u)?.at.date_naive())? + Duration::days(1) - Duration::seconds(1)),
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
