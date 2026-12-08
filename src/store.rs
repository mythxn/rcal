//! A thin, safe wrapper around the parts of EventKit the CLI needs.

use std::sync::mpsc;
use std::time::Duration as StdDuration;

use anyhow::{Result, anyhow, bail};
use block2::RcBlock;
use chrono::{DateTime, Local, TimeZone};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::AllocAnyThread;
use objc2_event_kit::{
    EKAlarm, EKAuthorizationStatus, EKCalendar, EKEntityType, EKEvent, EKEventStore,
    EKRecurrenceEnd, EKRecurrenceFrequency, EKRecurrenceRule, EKSource, EKSourceType, EKSpan,
};
use objc2_foundation::{NSArray, NSDate, NSError, NSString};
use serde::Serialize;

pub struct Store {
    inner: Retained<EKEventStore>,
}

#[derive(Debug, Serialize)]
pub struct CalendarInfo {
    pub id: String,
    pub title: String,
    /// The account the calendar belongs to, e.g. "iCloud" or a Gmail address.
    pub account: String,
    pub writable: bool,
}

/// An account macOS syncs calendars from (System Settings > Internet Accounts).
#[derive(Debug, Serialize)]
pub struct AccountInfo {
    pub id: String,
    pub title: String,
    /// iCloud, Google, Exchange, CalDAV, On My Mac, Subscribed or Birthdays.
    pub kind: String,
    pub calendars: usize,
}

#[derive(Debug, Serialize)]
pub struct EventInfo {
    pub id: String,
    pub title: String,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub all_day: bool,
    pub calendar: String,
    pub account: String,
    pub location: Option<String>,
    pub notes: Option<String>,
    pub recurring: bool,
    /// e.g. "every month", "every 6 months until 2027-12-31"
    pub repeat: Option<String>,
    /// Minutes before the start (all-day events: before 09:00 that day).
    pub alerts_minutes_before: Vec<i64>,
}

/// All-day events have no start time, so their alerts count from 09:00.
const ALL_DAY_ALERT_BASE_SECS: f64 = 9.0 * 3600.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, Copy)]
pub struct Repeat {
    pub freq: Freq,
    pub every: i64,
    pub until: Option<DateTime<Local>>,
}

/// What to change on an event. `Some("")` clears a text field.
#[derive(Default)]
pub struct EventChanges<'a> {
    pub title: Option<&'a str>,
    pub start: Option<DateTime<Local>>,
    pub end: Option<DateTime<Local>>,
    pub all_day: Option<bool>,
    pub calendar: Option<&'a EKCalendar>,
    pub location: Option<&'a str>,
    pub notes: Option<&'a str>,
    /// `Some(None)` stops an event repeating.
    pub repeat: Option<Option<Repeat>>,
    /// Replaces all alerts; `Some(vec![])` removes them. Minutes before start.
    pub alerts: Option<Vec<i64>>,
}

impl Store {
    /// Opens the event store, asking macOS for calendar access the first time.
    pub fn open() -> Result<Self> {
        let status =
            unsafe { EKEventStore::authorizationStatusForEntityType(EKEntityType::Event) };
        let inner = unsafe { EKEventStore::new() };

        if status == EKAuthorizationStatus::FullAccess {
            // Pick up accounts added in System Settings since the last run.
            unsafe { inner.refreshSourcesIfNecessary() };
            return Ok(Self { inner });
        }
        if status == EKAuthorizationStatus::Denied || status == EKAuthorizationStatus::Restricted {
            bail!(
                "calendar access is turned off for this app.\n\
                 Turn it on in System Settings > Privacy & Security > Calendars, \
                 for the terminal app you run rcal from, then try again."
            );
        }
        // NotDetermined or WriteOnly: ask for full access.
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |granted: Bool, err: *mut NSError| {
            let reason = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string());
            let _ = tx.send((granted.as_bool(), reason));
        });
        unsafe { inner.requestFullAccessToEventsWithCompletion(RcBlock::as_ptr(&handler)) };
        let (granted, reason) = rx
            .recv_timeout(StdDuration::from_secs(120))
            .map_err(|_| anyhow!("timed out waiting for the calendar access prompt"))?;
        if !granted {
            let reason = reason.map(|r| format!(" ({r})")).unwrap_or_default();
            bail!(
                "calendar access was not granted{reason}. Turn it on in \
                 System Settings > Privacy & Security > Calendars for the app you run rcal from."
            );
        }
        Ok(Self { inner })
    }

    fn event_calendars(&self) -> Vec<Retained<EKCalendar>> {
        unsafe { self.inner.calendarsForEntityType(EKEntityType::Event) }.to_vec()
    }

    pub fn calendars(&self, account: Option<&str>) -> Result<Vec<CalendarInfo>> {
        let cals = match account {
            Some(a) => self.account_calendars(a)?,
            None => self.event_calendars(),
        };
        // Same account order as `rcal accounts`: iCloud, Google, others.
        let order: Vec<String> = self.accounts().into_iter().map(|a| a.title).collect();
        let pos = |acc: &str| order.iter().position(|t| t == acc).unwrap_or(usize::MAX);
        let mut out: Vec<_> = cals.iter().map(|c| calendar_info(c)).collect();
        out.sort_by(|a, b| {
            (pos(&a.account), a.title.to_lowercase()).cmp(&(pos(&b.account), b.title.to_lowercase()))
        });
        Ok(out)
    }

    /// Accounts that hold event calendars, iCloud and Google first.
    pub fn accounts(&self) -> Vec<AccountInfo> {
        let mut out: Vec<AccountInfo> = unsafe { self.inner.sources() }
            .iter()
            .map(|s| unsafe {
                AccountInfo {
                    id: s.sourceIdentifier().to_string(),
                    title: s.title().to_string(),
                    kind: account_kind(&s).to_string(),
                    calendars: s.calendarsForEntityType(EKEntityType::Event).len(),
                }
            })
            .filter(|a| a.calendars > 0)
            .collect();
        let rank = |k: &str| match k {
            "iCloud" => 0,
            "Google" => 1,
            "Exchange" | "CalDAV" => 2,
            _ => 3,
        };
        out.sort_by(|a, b| (rank(&a.kind), &a.title).cmp(&(rank(&b.kind), &b.title)));
        out
    }

    /// The calendars of one account, found by its name, id or kind
    /// (so `google` works when there's a single Google account).
    pub fn account_calendars(&self, account: &str) -> Result<Vec<Retained<EKCalendar>>> {
        let sources: Vec<Retained<EKSource>> = unsafe { self.inner.sources() }.to_vec();
        let by = |pick: &dyn Fn(&EKSource) -> bool| -> Vec<Retained<EKSource>> {
            sources.iter().filter(|s| pick(s)).cloned().collect()
        };
        let mut found = by(&|s| unsafe { s.sourceIdentifier() }.to_string() == account);
        if found.is_empty() {
            found = by(&|s| unsafe { s.title() }.to_string().eq_ignore_ascii_case(account));
        }
        if found.is_empty() {
            found = by(&|s| account_kind(s).eq_ignore_ascii_case(account));
        }
        match found.as_slice() {
            [one] => Ok(unsafe { one.calendarsForEntityType(EKEntityType::Event) }.to_vec()),
            [] => bail!("no account called '{account}' (see `rcal accounts`)"),
            _ => bail!("more than one account matches '{account}'; use its name or id from `rcal accounts`"),
        }
    }

    /// Finds a calendar by its id, its name (ignoring case), or
    /// `Account/Name` when two accounts have calendars with the same name.
    pub fn find_calendar(&self, name_or_id: &str) -> Result<Retained<EKCalendar>> {
        let all = self.event_calendars();
        if let Some(c) = all.iter().find(|c| unsafe { c.calendarIdentifier() }.to_string() == name_or_id) {
            return Ok(c.clone());
        }
        let (pool, name) = match name_or_id.split_once('/') {
            Some((account, name)) if self.account_calendars(account).is_ok() => {
                (self.account_calendars(account)?, name)
            }
            _ => (all, name_or_id),
        };
        let matches: Vec<_> = pool
            .iter()
            .filter(|c| unsafe { c.title() }.to_string().eq_ignore_ascii_case(name))
            .collect();
        match matches.as_slice() {
            [one] => Ok((*one).clone()),
            [] => bail!("no calendar called '{name_or_id}' (see `rcal calendars`)"),
            many => {
                let opts: Vec<String> = many
                    .iter()
                    .map(|c| {
                        let i = calendar_info(c);
                        format!("  {}/{}", i.account, i.title)
                    })
                    .collect();
                bail!(
                    "more than one calendar is called '{name_or_id}'; say which account:\n{}",
                    opts.join("\n")
                )
            }
        }
    }

    pub fn default_calendar(&self) -> Result<Retained<EKCalendar>> {
        unsafe { self.inner.defaultCalendarForNewEvents() }
            .ok_or_else(|| anyhow!("there's no default calendar; pass --calendar"))
    }

    pub fn events(
        &self,
        from: DateTime<Local>,
        to: DateTime<Local>,
        calendars: Option<&[Retained<EKCalendar>]>,
    ) -> Vec<Retained<EKEvent>> {
        let cal_array = calendars.map(|cs| NSArray::from_retained_slice(cs));
        let predicate = unsafe {
            self.inner.predicateForEventsWithStartDate_endDate_calendars(
                &ns_date(from),
                &ns_date(to),
                cal_array.as_deref(),
            )
        };
        let mut events = unsafe { self.inner.eventsMatchingPredicate(&predicate) }.to_vec();
        events.sort_by(|a, b| {
            let (sa, sb) = unsafe { (a.startDate(), b.startDate()) };
            sa.timeIntervalSince1970().total_cmp(&sb.timeIntervalSince1970())
        });
        events
    }

    /// Finds an event by id. A repeating event shares one id across all its
    /// occurrences, so `on` picks the occurrence that falls on that day.
    pub fn find_event(&self, id: &str, on: Option<DateTime<Local>>) -> Result<Retained<EKEvent>> {
        match on {
            None => unsafe { self.inner.eventWithIdentifier(&NSString::from_str(id)) }
                .ok_or_else(|| anyhow!("no event with id '{id}'")),
            Some(day) => self
                .events(day, day + chrono::Duration::days(1), None)
                .into_iter()
                .find(|e| unsafe { e.eventIdentifier() }.is_some_and(|i| i.to_string() == id))
                .ok_or_else(|| anyhow!("no occurrence of '{id}' on {}", day.date_naive())),
        }
    }

    pub fn new_event(&self) -> Retained<EKEvent> {
        unsafe { EKEvent::eventWithEventStore(&self.inner) }
    }

    pub fn save(&self, event: &EKEvent, future: bool) -> Result<()> {
        unsafe { self.inner.saveEvent_span_commit_error(event, span(future), true) }
            .map_err(ns_error)
    }

    pub fn remove(&self, event: &EKEvent, future: bool) -> Result<()> {
        unsafe { self.inner.removeEvent_span_commit_error(event, span(future), true) }
            .map_err(ns_error)
    }
}

pub fn apply(event: &EKEvent, ch: &EventChanges) {
    unsafe {
        if let Some(t) = ch.title {
            event.setTitle(Some(&NSString::from_str(t)));
        }
        if let Some(a) = ch.all_day {
            event.setAllDay(a);
        }
        if let Some(s) = ch.start {
            event.setStartDate(Some(&ns_date(s)));
        }
        if let Some(e) = ch.end {
            event.setEndDate(Some(&ns_date(e)));
        }
        if let Some(c) = ch.calendar {
            event.setCalendar(Some(c));
        }
        if let Some(l) = ch.location {
            event.setLocation(opt_ns(l).as_deref());
        }
        if let Some(n) = ch.notes {
            event.setNotes(opt_ns(n).as_deref());
        }
        if let Some(r) = ch.repeat {
            let rules = r.map(|r| {
                let freq = match r.freq {
                    Freq::Daily => EKRecurrenceFrequency::Daily,
                    Freq::Weekly => EKRecurrenceFrequency::Weekly,
                    Freq::Monthly => EKRecurrenceFrequency::Monthly,
                    Freq::Yearly => EKRecurrenceFrequency::Yearly,
                };
                let end = r.until.map(|u| EKRecurrenceEnd::recurrenceEndWithEndDate(&ns_date(u)));
                let rule = EKRecurrenceRule::initRecurrenceWithFrequency_interval_end(
                    EKRecurrenceRule::alloc(),
                    freq,
                    r.every as isize,
                    end.as_deref(),
                );
                NSArray::from_retained_slice(&[rule])
            });
            event.setRecurrenceRules(rules.as_deref());
        }
        if let Some(alerts) = &ch.alerts {
            let base = if event.isAllDay() { ALL_DAY_ALERT_BASE_SECS } else { 0.0 };
            let list: Vec<Retained<EKAlarm>> = alerts
                .iter()
                .map(|m| EKAlarm::alarmWithRelativeOffset(base - (*m as f64) * 60.0))
                .collect();
            event.setAlarms(Some(&NSArray::from_retained_slice(&list)));
        }
    }
}

fn repeat_text(e: &EKEvent) -> Option<String> {
    let rules = unsafe { e.recurrenceRules() }?;
    let rule = rules.to_vec().into_iter().next()?;
    let (freq, n) = unsafe { (rule.frequency(), rule.interval()) };
    let unit = match freq {
        f if f == EKRecurrenceFrequency::Daily => "day",
        f if f == EKRecurrenceFrequency::Weekly => "week",
        f if f == EKRecurrenceFrequency::Monthly => "month",
        _ => "year",
    };
    let mut text = if n <= 1 { format!("every {unit}") } else { format!("every {n} {unit}s") };
    if let Some(end) = unsafe { rule.recurrenceEnd() }.and_then(|e| unsafe { e.endDate() }) {
        let last = from_ns_date(&end) - chrono::Duration::seconds(1);
        text.push_str(&format!(" until {}", last.date_naive()));
    }
    Some(text)
}

fn alert_minutes(e: &EKEvent) -> Vec<i64> {
    let base = if unsafe { e.isAllDay() } { ALL_DAY_ALERT_BASE_SECS } else { 0.0 };
    let mut mins: Vec<i64> = unsafe { e.alarms() }
        .map(|a| a.to_vec())
        .unwrap_or_default()
        .iter()
        .map(|a| ((base - unsafe { a.relativeOffset() }) / 60.0).round() as i64)
        .collect();
    mins.sort_unstable_by(|a, b| b.cmp(a)); // earliest alert first
    mins
}

pub fn event_info(e: &EKEvent) -> EventInfo {
    unsafe {
        EventInfo {
            id: e.eventIdentifier().map(|s| s.to_string()).unwrap_or_default(),
            title: e.title().to_string(),
            start: from_ns_date(&e.startDate()),
            end: from_ns_date(&e.endDate()),
            all_day: e.isAllDay(),
            calendar: e.calendar().map(|c| c.title().to_string()).unwrap_or_default(),
            account: e
                .calendar()
                .and_then(|c| c.source())
                .map(|s| s.title().to_string())
                .unwrap_or_default(),
            location: e.location().map(|s| s.to_string()).filter(|s| !s.is_empty()),
            notes: e.notes().map(|s| s.to_string()).filter(|s| !s.is_empty()),
            recurring: e.hasRecurrenceRules(),
            repeat: repeat_text(e),
            alerts_minutes_before: alert_minutes(e),
        }
    }
}

fn calendar_info(c: &EKCalendar) -> CalendarInfo {
    unsafe {
        CalendarInfo {
            id: c.calendarIdentifier().to_string(),
            title: c.title().to_string(),
            account: c.source().map(|s| s.title().to_string()).unwrap_or_default(),
            writable: c.allowsContentModifications(),
        }
    }
}

/// A friendly name for the kind of account. iCloud and Google both sync over
/// CalDAV, so they're told apart by the account's name and its server.
fn account_kind(s: &EKSource) -> &'static str {
    let (kind, title) = unsafe { (s.sourceType(), s.title().to_string().to_ascii_lowercase()) };
    if kind == EKSourceType::MobileMe || title == "icloud" {
        "iCloud"
    } else if title.contains("gmail") || title.contains("google") || title.ends_with("@googlemail.com") {
        "Google"
    } else if kind == EKSourceType::CalDAV {
        "CalDAV"
    } else if kind == EKSourceType::Exchange {
        "Exchange"
    } else if kind == EKSourceType::Local {
        "On My Mac"
    } else if kind == EKSourceType::Subscribed {
        "Subscribed"
    } else if kind == EKSourceType::Birthdays {
        "Birthdays"
    } else {
        "Other"
    }
}

fn span(future: bool) -> EKSpan {
    if future { EKSpan::FutureEvents } else { EKSpan::ThisEvent }
}

fn opt_ns(s: &str) -> Option<Retained<NSString>> {
    (!s.is_empty()).then(|| NSString::from_str(s))
}

fn ns_error(e: Retained<NSError>) -> anyhow::Error {
    anyhow!("Calendar refused the change: {}", e.localizedDescription())
}

fn ns_date(dt: DateTime<Local>) -> Retained<NSDate> {
    NSDate::dateWithTimeIntervalSince1970(dt.timestamp_millis() as f64 / 1000.0)
}

fn from_ns_date(d: &NSDate) -> DateTime<Local> {
    let ms = (d.timeIntervalSince1970() * 1000.0).round() as i64;
    Local.timestamp_millis_opt(ms).single().unwrap_or_else(Local::now)
}
