//! A thin, safe wrapper around the parts of EventKit the CLI needs.

use std::sync::mpsc;
use std::time::Duration as StdDuration;

use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use chrono::{DateTime, Local, TimeZone};
use objc2::AllocAnyThread;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_event_kit::{
    EKAlarm, EKAuthorizationStatus, EKCalendar, EKCalendarItem, EKEntityType, EKEvent,
    EKEventStore, EKRecurrenceEnd, EKRecurrenceFrequency, EKRecurrenceRule, EKSource, EKSourceType,
    EKSpan,
};
use objc2_foundation::{NSArray, NSDate, NSError, NSString};
use serde::Serialize;

use crate::when::{advance_day, start_of_day};

pub struct Store {
    pub(crate) inner: Retained<EKEventStore>,
    /// Events or reminders: decides which calendars (or lists) are looked at.
    kind: EKEntityType,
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
    pub complex_repeat: bool,
    /// Minutes before the start (all-day events: before 09:00 that day).
    pub alerts_minutes_before: Vec<i64>,
    pub absolute_alerts: Vec<DateTime<Local>>,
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
        Self::open_for(EKEntityType::Event)
    }

    pub(crate) fn open_for(kind: EKEntityType) -> Result<Self> {
        let (what, pane) = if kind == EKEntityType::Reminder {
            ("reminders", "Reminders")
        } else {
            ("calendar", "Calendars")
        };
        let status = unsafe { EKEventStore::authorizationStatusForEntityType(kind) };
        let inner = unsafe { EKEventStore::new() };

        if status == EKAuthorizationStatus::FullAccess {
            // Pick up accounts added in System Settings since the last run.
            unsafe { inner.refreshSourcesIfNecessary() };
            return Ok(Self { inner, kind });
        }
        if status == EKAuthorizationStatus::Denied || status == EKAuthorizationStatus::Restricted {
            bail!(
                "{what} access is turned off for this app.\n\
                 Turn it on in System Settings > Privacy & Security > {pane}, \
                 for rcal (or its launcher if macOS lists it there), then try again."
            );
        }
        // NotDetermined or WriteOnly: ask for full access.
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |granted: Bool, err: *mut NSError| {
            let reason = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string());
            let _ = tx.send((granted.as_bool(), reason));
        });
        unsafe {
            if kind == EKEntityType::Reminder {
                inner.requestFullAccessToRemindersWithCompletion(RcBlock::as_ptr(&handler));
            } else {
                inner.requestFullAccessToEventsWithCompletion(RcBlock::as_ptr(&handler));
            }
        }
        let (granted, reason) = rx
            .recv_timeout(StdDuration::from_secs(120))
            .map_err(|_| anyhow!("timed out waiting for the {what} access prompt"))?;
        if !granted {
            let reason = reason.map(|r| format!(" ({r})")).unwrap_or_default();
            bail!(
                "{what} access was not granted{reason}. Turn it on in \
                 System Settings > Privacy & Security > {pane} for rcal (or its launcher)."
            );
        }
        // EventKit requires a reset if the store was used before the grant.
        unsafe {
            inner.reset();
            inner.refreshSourcesIfNecessary();
        }
        Ok(Self { inner, kind })
    }

    fn own_calendars(&self) -> Vec<Retained<EKCalendar>> {
        unsafe { self.inner.calendarsForEntityType(self.kind) }.to_vec()
    }

    pub fn calendars(&self, account: Option<&str>) -> Result<Vec<CalendarInfo>> {
        let cals = match account {
            Some(a) => self.account_calendars(a)?,
            None => self.own_calendars(),
        };
        // Same account order as `rcal accounts`: iCloud, Google, others.
        let order: Vec<String> = self.accounts().into_iter().map(|a| a.title).collect();
        let pos = |acc: &str| order.iter().position(|t| t == acc).unwrap_or(usize::MAX);
        let mut out: Vec<_> = cals.iter().map(|c| calendar_info(c)).collect();
        out.sort_by(|a, b| {
            (pos(&a.account), a.title.to_lowercase())
                .cmp(&(pos(&b.account), b.title.to_lowercase()))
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
                    calendars: s.calendarsForEntityType(self.kind).len(),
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
        // macOS can list one account twice, once for calendars and once for
        // reminder lists, so skip the entries that hold none of our kind.
        let sources: Vec<Retained<EKSource>> = unsafe { self.inner.sources() }
            .to_vec()
            .into_iter()
            .filter(|s| !unsafe { s.calendarsForEntityType(self.kind) }.is_empty())
            .collect();
        let by = |pick: &dyn Fn(&EKSource) -> bool| -> Vec<Retained<EKSource>> {
            sources.iter().filter(|s| pick(s)).cloned().collect()
        };
        let mut found = by(&|s| unsafe { s.sourceIdentifier() }.to_string() == account);
        if found.is_empty() {
            found = by(&|s| {
                unsafe { s.title() }
                    .to_string()
                    .eq_ignore_ascii_case(account)
            });
        }
        if found.is_empty() {
            found = by(&|s| account_kind(s).eq_ignore_ascii_case(account));
        }
        match found.as_slice() {
            [one] => Ok(unsafe { one.calendarsForEntityType(self.kind) }.to_vec()),
            [] => bail!("no account called '{account}' (see `rcal accounts`)"),
            _ => bail!(
                "more than one account matches '{account}'; use its name or id from `rcal accounts`"
            ),
        }
    }

    /// Finds a calendar by its id, its name (ignoring case), or
    /// `Account/Name` when two accounts have calendars with the same name.
    pub fn find_calendar(&self, name_or_id: &str) -> Result<Retained<EKCalendar>> {
        let all = self.own_calendars();
        if let Some(c) = all
            .iter()
            .find(|c| unsafe { c.calendarIdentifier() }.to_string() == name_or_id)
        {
            return Ok(c.clone());
        }
        let (pool, name) = match name_or_id.split_once('/') {
            Some((account, name)) => match self.account_calendars(account) {
                Ok(cals) => (cals, name),
                Err(e)
                    if !all.iter().any(|c| {
                        unsafe { c.title() }
                            .to_string()
                            .eq_ignore_ascii_case(name_or_id)
                    }) =>
                {
                    return Err(e);
                }
                Err(_) => (all, name_or_id),
            },
            None => (all, name_or_id),
        };
        let matches: Vec<_> = pool
            .iter()
            .filter(|c| unsafe { c.title() }.to_string().eq_ignore_ascii_case(name))
            .collect();
        match matches.as_slice() {
            [one] => Ok((*one).clone()),
            [] if self.kind == EKEntityType::Reminder => {
                bail!("no list called '{name_or_id}' (see `rcal reminders lists`)")
            }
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
        if self.kind == EKEntityType::Reminder {
            return unsafe { self.inner.defaultCalendarForNewReminders() }
                .ok_or_else(|| anyhow!("there's no default list; pass --list"));
        }
        unsafe { self.inner.defaultCalendarForNewEvents() }
            .ok_or_else(|| anyhow!("there's no default calendar; pass --calendar"))
    }

    pub fn events(
        &self,
        from: DateTime<Local>,
        to: DateTime<Local>,
        calendars: Option<&[Retained<EKCalendar>]>,
    ) -> Vec<Retained<EKEvent>> {
        let cal_array = calendars.map(NSArray::from_retained_slice);
        let predicate = unsafe {
            self.inner
                .predicateForEventsWithStartDate_endDate_calendars(
                    &ns_date(from),
                    &ns_date(to),
                    cal_array.as_deref(),
                )
        };
        let mut events = unsafe { self.inner.eventsMatchingPredicate(&predicate) }.to_vec();
        events.sort_by(|a, b| {
            let (sa, sb) = unsafe { (a.startDate(), b.startDate()) };
            sa.timeIntervalSince1970()
                .total_cmp(&sb.timeIntervalSince1970())
        });
        events
    }

    /// Finds an event by id. A repeating event shares one id across all its
    /// occurrences, so `on` picks the occurrence that falls on that day.
    pub fn find_event(&self, id: &str, on: Option<DateTime<Local>>) -> Result<Retained<EKEvent>> {
        match on {
            None => unsafe { self.inner.eventWithIdentifier(&NSString::from_str(id)) }
                .ok_or_else(|| anyhow!("no event with id '{id}'")),
            Some(day) => {
                let date = day.date_naive();
                let next = start_of_day(advance_day(date, 1)?)?;
                let occurrences = self.events(day, next, None);
                let mut same_id = occurrences.into_iter().filter(|e| unsafe {
                    e.eventIdentifier().is_some_and(|i| i.to_string() == id)
                });
                let mut found = None;
                for event in &mut same_id {
                    let start = unsafe { event.startDate() };
                    if from_ns_date(&start)?.date_naive() != date {
                        continue;
                    }
                    if found.replace(event).is_some() {
                        bail!(
                            "more than one occurrence of '{id}' starts on {date}; use Calendar.app to select the exact occurrence"
                        );
                    }
                }
                found.ok_or_else(|| anyhow!("no occurrence of '{id}' starts on {date}"))
            }
        }
    }

    pub fn new_event(&self) -> Retained<EKEvent> {
        unsafe { EKEvent::eventWithEventStore(&self.inner) }
    }

    pub fn save(&self, event: &EKEvent, future: bool) -> Result<()> {
        unsafe {
            self.inner
                .saveEvent_span_commit_error(event, span(future), true)
        }
        .map_err(ns_error)
    }

    pub fn remove(&self, event: &EKEvent, future: bool) -> Result<()> {
        ensure_event_writable(event)?;
        unsafe {
            self.inner
                .removeEvent_span_commit_error(event, span(future), true)
        }
        .map_err(ns_error)
    }
}

pub fn ensure_writable(calendar: &EKCalendar) -> Result<()> {
    if !unsafe { calendar.allowsContentModifications() } {
        bail!("calendar '{}' is read-only", unsafe { calendar.title() });
    }
    Ok(())
}

pub fn ensure_event_writable(event: &EKEvent) -> Result<()> {
    let calendar = unsafe { event.calendar() }.context("event has no calendar")?;
    ensure_writable(&calendar)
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
            let rules = r.map(rule_array);
            event.setRecurrenceRules(rules.as_deref());
        }
        if let Some(alerts) = &ch.alerts {
            let base = if event.isAllDay() {
                ALL_DAY_ALERT_BASE_SECS
            } else {
                0.0
            };
            let list: Vec<Retained<EKAlarm>> = alerts
                .iter()
                .map(|m| EKAlarm::alarmWithRelativeOffset(base - (*m as f64) * 60.0))
                .collect();
            event.setAlarms(Some(&NSArray::from_retained_slice(&list)));
        }
    }
}

pub(crate) fn rule_array(r: Repeat) -> Retained<NSArray<EKRecurrenceRule>> {
    let freq = match r.freq {
        Freq::Daily => EKRecurrenceFrequency::Daily,
        Freq::Weekly => EKRecurrenceFrequency::Weekly,
        Freq::Monthly => EKRecurrenceFrequency::Monthly,
        Freq::Yearly => EKRecurrenceFrequency::Yearly,
    };
    let end = r
        .until
        .map(|u| unsafe { EKRecurrenceEnd::recurrenceEndWithEndDate(&ns_date(u)) });
    let rule = unsafe {
        EKRecurrenceRule::initRecurrenceWithFrequency_interval_end(
            EKRecurrenceRule::alloc(),
            freq,
            r.every as isize,
            end.as_deref(),
        )
    };
    NSArray::from_retained_slice(&[rule])
}

pub(crate) fn repeat_info(e: &EKCalendarItem) -> Result<(Option<String>, bool)> {
    let rules = unsafe { e.recurrenceRules() }
        .map(|a| a.to_vec())
        .unwrap_or_default();
    let rule = match rules.as_slice() {
        [] => return Ok((None, false)),
        [rule] => rule,
        _ => return Ok((Some("complex recurrence".into()), true)),
    };
    let end = unsafe { rule.recurrenceEnd() };
    let complex = unsafe {
        rule.daysOfTheWeek().is_some_and(|a| !a.is_empty())
            || rule.daysOfTheMonth().is_some_and(|a| !a.is_empty())
            || rule.daysOfTheYear().is_some_and(|a| !a.is_empty())
            || rule.weeksOfTheYear().is_some_and(|a| !a.is_empty())
            || rule.monthsOfTheYear().is_some_and(|a| !a.is_empty())
            || rule.setPositions().is_some_and(|a| !a.is_empty())
            || end.as_ref().is_some_and(|e| e.occurrenceCount() > 0)
    };
    if complex {
        return Ok((Some("complex recurrence".into()), true));
    }
    let (freq, n) = unsafe { (rule.frequency(), rule.interval()) };
    let unit = match freq {
        EKRecurrenceFrequency::Daily => "day",
        EKRecurrenceFrequency::Weekly => "week",
        EKRecurrenceFrequency::Monthly => "month",
        EKRecurrenceFrequency::Yearly => "year",
        _ => return Ok((Some("complex recurrence".into()), true)),
    };
    let mut text = if n <= 1 {
        format!("every {unit}")
    } else {
        format!("every {n} {unit}s")
    };
    if let Some(end) = end.and_then(|e| unsafe { e.endDate() }) {
        text.push_str(&format!(" until {}", from_ns_date(&end)?.date_naive()));
    }
    Ok((Some(text), false))
}

fn alert_info(e: &EKEvent) -> Result<(Vec<i64>, Vec<DateTime<Local>>)> {
    let base = if unsafe { e.isAllDay() } {
        ALL_DAY_ALERT_BASE_SECS
    } else {
        0.0
    };
    let (mut mins, mut dates) = (Vec::new(), Vec::new());
    if let Some(alarms) = unsafe { e.alarms() } {
        for alarm in &alarms {
            if let Some(date) = unsafe { alarm.absoluteDate() } {
                dates.push(from_ns_date(&date)?);
            } else {
                mins.push(((base - unsafe { alarm.relativeOffset() }) / 60.0).round() as i64);
            }
        }
    }
    mins.sort_unstable_by(|a, b| b.cmp(a)); // earliest relative alert first
    dates.sort_unstable();
    Ok((mins, dates))
}

pub fn event_info(e: &EKEvent) -> Result<EventInfo> {
    let (repeat, complex_repeat) = repeat_info(e)?;
    let (alerts_minutes_before, absolute_alerts) = alert_info(e)?;
    unsafe {
        Ok(EventInfo {
            id: e
                .eventIdentifier()
                .map(|s| s.to_string())
                .unwrap_or_default(),
            title: e.title().to_string(),
            start: from_ns_date(&e.startDate())?,
            end: from_ns_date(&e.endDate())?,
            all_day: e.isAllDay(),
            calendar: e
                .calendar()
                .map(|c| c.title().to_string())
                .unwrap_or_default(),
            account: e
                .calendar()
                .and_then(|c| c.source())
                .map(|s| s.title().to_string())
                .unwrap_or_default(),
            location: e
                .location()
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty()),
            notes: e.notes().map(|s| s.to_string()).filter(|s| !s.is_empty()),
            recurring: e.hasRecurrenceRules(),
            repeat,
            complex_repeat,
            alerts_minutes_before,
            absolute_alerts,
        })
    }
}

fn calendar_info(c: &EKCalendar) -> CalendarInfo {
    unsafe {
        CalendarInfo {
            id: c.calendarIdentifier().to_string(),
            title: c.title().to_string(),
            account: c
                .source()
                .map(|s| s.title().to_string())
                .unwrap_or_default(),
            writable: c.allowsContentModifications(),
        }
    }
}

/// A friendly name for the kind of account. iCloud and Google both sync over
/// CalDAV. EventKit doesn't expose the server, so the title is only a hint.
fn account_kind(s: &EKSource) -> &'static str {
    let (kind, title) = unsafe { (s.sourceType(), s.title().to_string().to_ascii_lowercase()) };
    if kind == EKSourceType::MobileMe || title == "icloud" {
        "iCloud"
    } else if title.contains("gmail")
        || title.contains("google")
        || title.ends_with("@googlemail.com")
    {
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
    if future {
        EKSpan::FutureEvents
    } else {
        EKSpan::ThisEvent
    }
}

pub(crate) fn opt_ns(s: &str) -> Option<Retained<NSString>> {
    (!s.is_empty()).then(|| NSString::from_str(s))
}

pub(crate) fn ns_error(e: Retained<NSError>) -> anyhow::Error {
    anyhow!("Calendar refused the change: {}", e.localizedDescription())
}

pub(crate) fn ns_date(dt: DateTime<Local>) -> Retained<NSDate> {
    NSDate::dateWithTimeIntervalSince1970(dt.timestamp_millis() as f64 / 1000.0)
}

pub(crate) fn from_ns_date(d: &NSDate) -> Result<DateTime<Local>> {
    let ms = (d.timeIntervalSince1970() * 1000.0).round();
    if !ms.is_finite() {
        bail!("EventKit returned a non-finite date");
    }
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .context("EventKit date is out of range")
}
