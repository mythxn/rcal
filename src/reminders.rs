//! `rcal reminders`: Apple Reminders, through the same EventKit store.

use std::sync::mpsc;
use std::time::Duration as StdDuration;

use anyhow::{Result, anyhow, bail};
use block2::RcBlock;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, Timelike};
use clap::Subcommand;
use objc2::rc::Retained;
use objc2_event_kit::{EKAlarm, EKAlarmProximity, EKCalendarItem, EKEntityType, EKReminder};
use objc2_foundation::{
    NSArray, NSCalendar, NSCalendarIdentifierGregorian, NSDateComponentUndefined, NSDateComponents,
    NSString,
};
use serde::Serialize;

use crate::store::{Store, from_ns_date, ns_date, ns_error, opt_ns, repeat_info, rule_array};
use crate::when::{When, parse_event_time, parse_when};
use crate::{Extras, ensure_repeat_end, parse_extras, print_json};

#[derive(Subcommand)]
pub enum Cmd {
    /// List your reminder lists
    Lists {
        /// Only this account's lists (name, id, or kind like icloud)
        #[arg(long, short)]
        account: Option<String>,
    },

    /// List open reminders, soonest due first
    #[command(visible_alias = "ls")]
    List {
        /// Only these lists (name, Account/Name or id; repeat for more)
        #[arg(long = "list", short = 'c')]
        lists: Vec<String>,
        /// Show completed reminders instead
        #[arg(long)]
        done: bool,
    },

    /// Show one reminder in full
    Show { id: String },

    /// Create a reminder
    Add {
        title: String,
        /// Due date, or date and time. A time also alerts you then.
        #[arg(long)]
        due: Option<String>,
        /// List name or id (default: your default list)
        #[arg(long = "list", short = 'c')]
        list: Option<String>,
        #[arg(long, short, allow_hyphen_values = true)]
        notes: Option<String>,
        #[command(flatten)]
        extras: Extras,
        /// Don't alert at the due time
        #[arg(long, conflicts_with = "alert")]
        no_alerts: bool,
    },

    /// Change a reminder. Pass "" to clear --due or --notes.
    #[command(visible_alias = "edit")]
    Update {
        id: String,
        #[arg(long, short, allow_hyphen_values = true)]
        title: Option<String>,
        /// New due date (alerts move with it)
        #[arg(long)]
        due: Option<String>,
        #[arg(long = "list", short = 'c')]
        list: Option<String>,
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

    /// Mark a reminder completed
    Done {
        id: String,
        /// Mark it not completed again
        #[arg(long)]
        undo: bool,
    },

    /// Delete a reminder (a repeating one is deleted altogether)
    #[command(visible_alias = "rm")]
    Delete { id: String },
}

#[derive(Debug, Serialize)]
pub struct ReminderInfo {
    id: String,
    title: String,
    due: Option<DateTime<Local>>,
    /// Due on a date with no time.
    all_day: bool,
    completed: bool,
    completed_at: Option<DateTime<Local>>,
    list: String,
    account: String,
    notes: Option<String>,
    recurring: bool,
    repeat: Option<String>,
    complex_repeat: bool,
    /// When it will notify you.
    alerts: Vec<DateTime<Local>>,
}

pub fn run(cmd: Cmd, json: bool) -> Result<()> {
    let open = || Store::open_for(EKEntityType::Reminder);
    match cmd {
        Cmd::Lists { account } => {
            let lists = open()?.calendars(account.as_deref())?;
            if json {
                return print_json(&lists);
            }
            for l in &lists {
                let ro = if l.writable { "" } else { "  (read-only)" };
                println!("{:<30} {:<16} {}{ro}", l.title, l.account, l.id);
            }
        }

        Cmd::List { lists, done } => {
            let found = fetch(&open()?, &lists, done)?;
            if json {
                return print_json(&found);
            }
            if found.is_empty() {
                println!("No reminders.");
            }
            for r in &found {
                println!(
                    "[{}] {:<22} {}  · {}{}",
                    if r.completed { "x" } else { " " },
                    due_text(r),
                    r.title,
                    r.list,
                    if r.recurring { " ↻" } else { "" }
                );
                println!("    {}", r.id);
            }
        }

        Cmd::Show { id } => {
            let info = info(&*find(&open()?, &id)?)?;
            if json {
                return print_json(&info);
            }
            println!("{}", info.title);
            println!("  Due:       {}", due_text(&info));
            if let Some(r) = &info.repeat {
                println!("  Repeats:   {r}");
            }
            for a in &info.alerts {
                println!("  Alert:     {}", a.format("%a %-d %b %Y %H:%M"));
            }
            if let Some(at) = info.completed_at {
                println!("  Completed: {}", at.format("%a %-d %b %Y %H:%M"));
            }
            println!("  List:      {}", info.list);
            if let Some(n) = &info.notes {
                println!("  Notes:     {}", n.replace('\n', "\n             "));
            }
            println!("  Id:        {}", info.id);
        }

        Cmd::Add {
            title,
            due,
            list,
            notes,
            extras,
            no_alerts,
        } => {
            let (repeat, alerts) = parse_extras(&extras, false)?;
            let due = due.as_deref().map(parse_when).transpose()?;
            if due.is_none() && (repeat.is_some() || alerts.is_some()) {
                bail!("--repeat and --alert need --due");
            }
            if let Some(d) = due {
                ensure_repeat_end(repeat, d.at)?;
            }
            // A timed reminder made in Reminders.app notifies at its due time.
            let alerts = alerts
                .or_else(|| (!no_alerts && due.is_some_and(|d| !d.date_only)).then(|| vec![0]));

            let store = open()?;
            let cal = match list {
                Some(l) => store.find_calendar(&l)?,
                None => store.default_calendar()?,
            };
            crate::store::ensure_writable(&cal)?;
            let r = unsafe { EKReminder::reminderWithEventStore(&store.inner) };
            unsafe {
                r.setTitle(Some(&NSString::from_str(&title)));
                r.setCalendar(Some(&cal));
                r.setNotes(notes.as_deref().and_then(opt_ns).as_deref());
                r.setDueDateComponents(due.map(components).as_deref());
                if let Some(Some(rep)) = repeat {
                    r.setRecurrenceRules(Some(&rule_array(rep)));
                }
            }
            if let (Some(mins), Some(d)) = (alerts, due) {
                set_alerts(&r, &mins, d)?;
            }
            save(&store, &r)?;
            report("Created", &info(&r)?, json)?;
        }

        Cmd::Update {
            id,
            title,
            due,
            list,
            notes,
            extras,
            no_alerts,
            replace_complex_repeat,
        } => {
            let (repeat, mut alerts) = parse_extras(&extras, true)?;
            if no_alerts {
                alerts = Some(vec![]);
            }
            if title.is_none()
                && due.is_none()
                && list.is_none()
                && notes.is_none()
                && repeat.is_none()
                && alerts.is_none()
            {
                bail!("update requires at least one change");
            }
            let store = open()?;
            let r = find(&store, &id)?;
            ensure_writable(&r)?;
            let before = info(&r)?;
            if repeat.is_some() && before.complex_repeat && !replace_complex_repeat {
                bail!(
                    "this reminder has a complex recurrence; pass --replace-complex-repeat to overwrite it"
                );
            }
            let old = before.due.map(|at| When {
                at,
                date_only: before.all_day,
            });
            let new = match due.as_deref() {
                None => old,
                Some("") => None,
                Some(d) => {
                    let day = old.map_or_else(|| Local::now().date_naive(), |o| o.at.date_naive());
                    Some(parse_event_time(d, day)?)
                }
            };
            let repeats_after = repeat.map_or(before.recurring, |r| r.is_some());
            if new.is_none() && (repeats_after || alerts.as_ref().is_some_and(|a| !a.is_empty())) {
                bail!(
                    "a repeating or alerting reminder needs a due date (see --repeat none, --no-alerts)"
                );
            }
            if let Some(d) = new {
                ensure_repeat_end(repeat.filter(|_| repeats_after), d.at)?;
            }
            // Resolve the list before changing anything.
            let cal = list.map(|l| store.find_calendar(&l)).transpose()?;
            if let Some(cal) = &cal {
                crate::store::ensure_writable(cal)?;
            }

            unsafe {
                if let Some(t) = &title {
                    r.setTitle(Some(&NSString::from_str(t)));
                }
                if let Some(cal) = &cal {
                    r.setCalendar(Some(cal));
                }
                if let Some(n) = &notes {
                    r.setNotes(opt_ns(n).as_deref());
                }
                if let Some(rep) = repeat {
                    r.setRecurrenceRules(rep.map(rule_array).as_deref());
                }
            }
            if due.is_some() {
                let parts = new.map(components);
                unsafe {
                    if r.startDateComponents().is_some() {
                        r.setStartDateComponents(parts.as_deref());
                    }
                    r.setDueDateComponents(parts.as_deref());
                }
                if alerts.is_none() {
                    move_alerts(&r, old, new)?;
                }
            }
            if let Some(mins) = alerts {
                match new {
                    Some(d) => set_alerts(&r, &mins, d)?,
                    None => unsafe { r.setAlarms(None) },
                }
            }
            save(&store, &r)?;
            report("Updated", &info(&r)?, json)?;
        }

        Cmd::Done { id, undo } => {
            let store = open()?;
            let r = find(&store, &id)?;
            ensure_writable(&r)?;
            unsafe { r.setCompleted(!undo) };
            save(&store, &r)?;
            let after = info(&r)?;
            // Completing a repeating reminder moves it on to its next date.
            let verb = match (undo, after.recurring && !after.completed) {
                (true, _) => "Reopened",
                (false, true) => "Completed, next one",
                (false, false) => "Completed",
            };
            report(verb, &after, json)?;
        }

        Cmd::Delete { id } => {
            let store = open()?;
            let r = find(&store, &id)?;
            ensure_writable(&r)?;
            let info = info(&r)?;
            unsafe { store.inner.removeReminder_commit_error(&r, true) }.map_err(ns_error)?;
            report("Deleted", &info, json)?;
        }
    }
    Ok(())
}

fn fetch(store: &Store, lists: &[String], done: bool) -> Result<Vec<ReminderInfo>> {
    let chosen = lists
        .iter()
        .map(|l| store.find_calendar(l))
        .collect::<Result<Vec<_>>>()?;
    let chosen = (!chosen.is_empty()).then(|| NSArray::from_retained_slice(&chosen));
    let predicate = unsafe {
        if done {
            store
                .inner
                .predicateForCompletedRemindersWithCompletionDateStarting_ending_calendars(
                    None,
                    None,
                    chosen.as_deref(),
                )
        } else {
            store
                .inner
                .predicateForIncompleteRemindersWithDueDateStarting_ending_calendars(
                    None,
                    None,
                    chosen.as_deref(),
                )
        }
    };
    // EventKit answers on another thread, so turn the results into plain data there.
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |found: *mut NSArray<EKReminder>| {
        let out = unsafe { found.as_ref() }
            .ok_or_else(|| anyhow!("Reminders returned no result"))
            .and_then(|a| {
                a.to_vec()
                    .iter()
                    .map(|r| info(r))
                    .collect::<Result<Vec<_>>>()
            });
        let _ = tx.send(out);
    });
    unsafe {
        store
            .inner
            .fetchRemindersMatchingPredicate_completion(&predicate, &handler)
    };
    let mut out = rx
        .recv_timeout(StdDuration::from_secs(30))
        .map_err(|_| anyhow!("timed out reading reminders"))??;
    // Undated reminders go last.
    out.sort_by_key(|r| (r.due.is_none(), r.due, r.title.to_lowercase()));
    Ok(out)
}

/// Open reminders due on `day` or before it.
pub fn due_by(day: NaiveDate) -> Result<Vec<ReminderInfo>> {
    let mut found = fetch(&Store::open_for(EKEntityType::Reminder)?, &[], false)?;
    found.retain(|r| r.due.is_some_and(|d| d.date_naive() <= day));
    Ok(found)
}

/// The reminders section under `rcal today`.
pub fn print_due(due: &[ReminderInfo], today: NaiveDate) {
    if due.is_empty() {
        return;
    }
    println!("\nReminders");
    for r in due {
        println!(
            "  {:<13} {}  · {}{}",
            due_label(r.due, r.all_day, today),
            r.title,
            r.list,
            if r.recurring { " ↻" } else { "" }
        );
        println!("  {:<13} {}", "", r.id);
    }
}

fn due_label(due: Option<DateTime<Local>>, all_day: bool, today: NaiveDate) -> String {
    match due {
        Some(d) if d.date_naive() < today => format!("overdue {}", d.format("%-d %b")),
        Some(d) if !all_day => d.format("%H:%M").to_string(),
        _ => "today".into(),
    }
}

fn find(store: &Store, id: &str) -> Result<Retained<EKReminder>> {
    unsafe {
        store
            .inner
            .calendarItemWithIdentifier(&NSString::from_str(id))
    }
    .and_then(|item: Retained<EKCalendarItem>| item.downcast::<EKReminder>().ok())
    .ok_or_else(|| anyhow!("no reminder with id '{id}'"))
}

fn ensure_writable(r: &EKReminder) -> Result<()> {
    match unsafe { r.calendar() } {
        Some(list) => crate::store::ensure_writable(&list),
        None => bail!("reminder has no list"),
    }
}

fn save(store: &Store, r: &EKReminder) -> Result<()> {
    unsafe { store.inner.saveReminder_commit_error(r, true) }.map_err(ns_error)
}

/// A date alone leaves the time unset, which is how Reminders marks "any time that day".
fn components(due: When) -> Retained<NSDateComponents> {
    let c = NSDateComponents::new();
    c.setYear(due.at.year() as isize);
    c.setMonth(due.at.month() as isize);
    c.setDay(due.at.day() as isize);
    if !due.date_only {
        c.setHour(due.at.hour() as isize);
        c.setMinute(due.at.minute() as isize);
    }
    c
}

fn due_of(r: &EKReminder) -> Result<Option<When>> {
    let Some(c) = (unsafe { r.dueDateComponents() }) else {
        return Ok(None);
    };
    // Components are Gregorian unless they say otherwise, whatever the Mac's calendar is.
    let gregorian = NSCalendar::calendarWithIdentifier(unsafe { NSCalendarIdentifierGregorian })
        .ok_or_else(|| anyhow!("no Gregorian calendar"))?;
    let date = gregorian
        .dateFromComponents(&c)
        .ok_or_else(|| anyhow!("reminder has an unreadable due date"))?;
    Ok(Some(When {
        at: from_ns_date(&date)?,
        date_only: c.hour() == NSDateComponentUndefined,
    }))
}

/// Alerts count back from the due time, or from 09:00 when there's only a date.
fn alert_base(due: When) -> DateTime<Local> {
    if !due.date_only {
        return due.at;
    }
    let nine = NaiveTime::from_hms_opt(9, 0, 0).unwrap();
    due.at
        .date_naive()
        .and_time(nine)
        .and_local_timezone(Local)
        .earliest()
        .unwrap_or(due.at + Duration::hours(9))
}

fn set_alerts(r: &EKReminder, mins: &[i64], due: When) -> Result<()> {
    let alarms = mins
        .iter()
        .map(|m| {
            let at = Duration::try_minutes(*m)
                .and_then(|d| alert_base(due).checked_sub_signed(d))
                .ok_or_else(|| anyhow!("--alert is out of range"))?;
            Ok(unsafe { EKAlarm::alarmWithAbsoluteDate(&ns_date(at)) })
        })
        .collect::<Result<Vec<_>>>()?;
    unsafe { r.setAlarms(Some(&NSArray::from_retained_slice(&alarms))) };
    Ok(())
}

/// Keeps fixed-time alerts the same distance from a moved due date. Location
/// and relative alerts are left alone.
fn move_alerts(r: &EKReminder, old: Option<When>, new: Option<When>) -> Result<()> {
    let Some(old) = old else {
        // Newly dated: behave like `add`.
        if let Some(new) = new.filter(|n| !n.date_only && unsafe { r.alarms() }.is_none()) {
            set_alerts(r, &[0], new)?;
        }
        return Ok(());
    };
    for alarm in unsafe { r.alarms() }
        .map(|a| a.to_vec())
        .unwrap_or_default()
    {
        let Some(date) = (unsafe { alarm.absoluteDate() }) else {
            continue;
        };
        let at = from_ns_date(&date)?;
        unsafe { r.removeAlarm(&alarm) };
        if let Some(new) = new {
            let at = alert_base(new) + (at - alert_base(old));
            unsafe { r.addAlarm(&EKAlarm::alarmWithAbsoluteDate(&ns_date(at))) };
        }
    }
    Ok(())
}

fn info(r: &EKReminder) -> Result<ReminderInfo> {
    let due = due_of(r)?;
    let (repeat, complex_repeat) = repeat_info(r)?;
    let mut alerts = Vec::new();
    for alarm in unsafe { r.alarms() }
        .map(|a| a.to_vec())
        .unwrap_or_default()
    {
        if let Some(date) = unsafe { alarm.absoluteDate() } {
            alerts.push(from_ns_date(&date)?);
        } else if let Some(due) =
            due.filter(|_| unsafe { alarm.proximity() } == EKAlarmProximity::None)
        {
            let offset = unsafe { alarm.relativeOffset() } as i64;
            alerts.push(alert_base(due) + Duration::seconds(offset));
        }
    }
    alerts.sort_unstable();
    let list = unsafe { r.calendar() };
    unsafe {
        Ok(ReminderInfo {
            id: r.calendarItemIdentifier().to_string(),
            title: r.title().to_string(),
            due: due.map(|d| d.at),
            all_day: due.is_some_and(|d| d.date_only),
            completed: r.isCompleted(),
            completed_at: r.completionDate().map(|d| from_ns_date(&d)).transpose()?,
            list: list
                .as_ref()
                .map(|c| c.title().to_string())
                .unwrap_or_default(),
            account: list
                .and_then(|c| c.source())
                .map(|s| s.title().to_string())
                .unwrap_or_default(),
            notes: r.notes().map(|s| s.to_string()).filter(|s| !s.is_empty()),
            recurring: r.hasRecurrenceRules(),
            repeat,
            complex_repeat,
            alerts,
        })
    }
}

fn due_text(r: &ReminderInfo) -> String {
    match r.due {
        None => "no date".into(),
        Some(d) if r.all_day => d.format("%a %-d %b %Y").to_string(),
        Some(d) => d.format("%a %-d %b %Y %H:%M").to_string(),
    }
}

fn report(verb: &str, r: &ReminderInfo, json: bool) -> Result<()> {
    if json {
        return print_json(r);
    }
    println!("{verb}: {} — {} · {}", r.title, due_text(r), r.list);
    if verb != "Deleted" {
        println!("  id: {}", r.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn today_labels() {
        let today: NaiveDate = "2030-06-10".parse().unwrap();
        for (due, all_day, label) in [
            ("2030-06-09 23:00", false, "overdue 9 Jun"),
            ("2030-06-10 08:05", false, "08:05"),
            ("2030-06-10", true, "today"),
        ] {
            let at = parse_when(due).unwrap().at;
            assert_eq!(due_label(Some(at), all_day, today), label);
        }
    }

    #[test]
    fn alerts_count_from_due_time_or_nine() {
        let timed = parse_when("2030-06-10 18:30").unwrap();
        assert_eq!(alert_base(timed), timed.at);
        let day = parse_when("2030-06-10").unwrap();
        assert_eq!(
            alert_base(day).format("%F %R").to_string(),
            "2030-06-10 09:00"
        );
        assert_eq!(components(day).hour(), NSDateComponentUndefined);
        assert_eq!(components(timed).hour(), 18);
    }
}
