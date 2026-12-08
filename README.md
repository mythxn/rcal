# rcal

![rcal listing a few days of events and adding a new one in a terminal](docs/rcal.svg)

rcal is Apple Calendar on the command line, built first for AI agents. It gives
Claude Code, Codex and any other agent that can run a command a fast,
predictable way to read and change your calendar: every command can print
JSON, dates are exact, and each event has an id to act on. It works just as
well when you type the commands yourself.

It lists, creates, edits and deletes the same events you see in Calendar.app,
across every account your Mac syncs: iCloud, Google, Exchange, CalDAV, and
calendars on your Mac. It handles all-day and repeating events and alerts.

rcal is a single Rust binary that talks to macOS through EventKit, the
framework Calendar.app itself uses. It doesn't use AppleScript, and Calendar.app
doesn't need to be open.

## Built for AI agents

Most calendar tools are made for people and only tolerate scripts. rcal is the
other way round:

- **It works wherever the agent runs.** macOS usually asks for calendar access
  on behalf of the app that started a command, and many agent hosts aren't
  allowed to ask, so the request fails without a prompt. rcal asks in its own
  name, so once you allow it, it works from any agent, terminal or editor.
- **JSON on every command.** Add `--json` and you get a stable shape with ids,
  ISO 8601 times, the calendar and account, repeat rules and alerts. Errors go
  to stderr with a non-zero exit status: 2 for a bad flag, 1 for anything else.
- **Exact dates only.** rcal takes `YYYY-MM-DD` and `"YYYY-MM-DD HH:MM"`, plus
  `today` and `tomorrow`. It refuses vague phrases like "next Friday" instead
  of guessing, so an agent can't misread a date and quietly book the wrong day.
- **Safe with repeating events.** `delete` won't remove a repeating event until
  you say whether you mean one occurrence or the rest of the series, and every
  write prints the event as it was saved, so the agent can check it.
- **Fast.** It's a native binary: listing a week of events takes about 20 ms.

```bash
$ rcal add "Dinner with Sam" -s "2026-12-16 20:00" -d 2h -c Home -A 1h --json
{
  "id": "6A1F3C2E-0B7D-4E21-9C55-1D2E3F4A5B6C:7C8D9E0F-1A2B-4C3D-8E4F-5A6B7C8D9E0F",
  "title": "Dinner with Sam",
  "start": "2026-12-16T20:00:00+00:00",
  "end": "2026-12-16T22:00:00+00:00",
  "all_day": false,
  "calendar": "Home",
  "account": "iCloud",
  "location": null,
  "notes": null,
  "recurring": false,
  "repeat": null,
  "alerts_minutes_before": [60]
}
```

### Teach your agent

Paste this into your `CLAUDE.md`, `AGENTS.md` or your agent's instructions:

```markdown
## Calendar
Use `rcal` for my Apple Calendar (run `rcal --help` and `rcal <command> --help`).
- Always add `--json`, and take event ids from its output.
- Dates: `YYYY-MM-DD` or `"YYYY-MM-DD HH:MM"` in local time. Durations: `45m`, `2h`.
- Check every change with `rcal show <id> --json`.
- Repeating events share one id: `--on DATE` targets one occurrence, and
  `update` without `--on` changes the whole series.
- Ask me before deleting or moving events I didn't mention.
- If rcal says calendar access wasn't granted, tell me: only I can allow it.
```

## Install

You need macOS 14 or later and Rust 1.85 or later. If you don't have Rust,
`brew install rust` is the quickest way to get it.

```bash
cargo install --git https://github.com/mythxn/rcal
```

This puts `rcal` in `~/.cargo/bin`. To install somewhere else that's already
on your PATH, add `--root`, for example `--root ~/.local` for `~/.local/bin`.

### Permissions

The first time you run rcal, macOS asks whether **rcal** may access your
calendars. Click Allow. That one grant covers rcal wherever it runs, from
Terminal, an editor or an AI agent, and you can change it in
System Settings > Privacy & Security > Calendars. [`src/identity.rs`](src/identity.rs)
explains how rcal asks in its own name.

rcal is signed only for your Mac (ad hoc), so macOS may ask again after you
upgrade or rebuild it.

## Upgrade

Run the install command again with `--force`, plus the same `--root` if you
used one:

```bash
cargo install --git https://github.com/mythxn/rcal --force
```

`rcal --version` shows which version you have.

## Use it from the terminal

```bash
rcal today                                  # today's events
rcal list                                   # today and the next 6 days
rcal list --from 2026-12-20 --days 14       # any range
rcal list -c Work -a google                 # only some calendars or accounts
rcal show <id>                              # everything about one event
rcal add "Dentist" -s "2026-12-15 18:00" -d 45m -c Home -l "Clinic" -A 30m
rcal add "Holiday" -s 2026-12-24 -e 2026-12-26          # all day, three days
rcal add "Standup" -s "2026-12-14 09:30" -d 30m -r weekly -A 0
rcal update <id> -s "2026-12-15 19:00"      # move it, keeping its length
rcal update <id> -t "New title" -n ""       # rename it and clear the notes
rcal delete <id>
```

`ls`, `edit` and `rm` work as shorter names for `list`, `update` and `delete`.
Add `--json` to any command to get JSON instead of text. Each event's id is
printed under it by `list`, and by `add` and `update`.

**Dates** are `YYYY-MM-DD`, `"YYYY-MM-DD HH:MM"`, `HH:MM` (today), `today`
or `tomorrow`, in your Mac's time zone. A date with no time makes an all-day
event. **Durations** look like `45m`, `2h` or `1h30m`. A new event lasts an
hour unless you give `--end` or `--duration`.

### Repeating events

```bash
rcal add "Pay rent" -s "2027-01-01 10:00" -r monthly -A 0
rcal add "Dentist" -s "2026-12-12 18:00" -r monthly --every 6 --until 2028-12-31
rcal update <id> -r none                    # stop it repeating
rcal update <id> --on 2027-02-01 -s "2027-02-02 10:00"  # move one occurrence
rcal delete <id> --on 2027-03-01                        # skip one occurrence
rcal delete <id> --on 2027-03-01 --all-future           # end the series there
```

Every occurrence of a repeating event shares one id. `update` without `--on`
changes the whole series. With `--on DATE` it changes only that occurrence, or
that one and every later one if you add `--all-future`. `delete` won't remove
a repeating event unless you say which: `--on`, `--all-future`, or both.

### Alerts

`-A` (or `--alert`) adds an alert, measured back from the event's start: `0`
for when it starts, or `10m`, `1h`, `1d` before. Repeat the flag to add more.
For an all-day event, alerts count back from 09:00 that day, so `-A 0` alerts
at 09:00. On `update`, `-A` replaces the existing alerts and `--no-alerts`
removes them.

### Accounts and calendars

rcal sees every account added in System Settings > Internet Accounts, which is
where Google, Exchange and other calendar accounts are added on a Mac.

```bash
rcal accounts                      # connected accounts, and how many calendars each has
rcal accounts --add                # open Internet Accounts to add one
rcal calendars                     # every calendar, by account, with its id
rcal calendars -a google           # one account's calendars
```

Wherever rcal takes a calendar (`-c`), it accepts its name, its id, or
`Account/Name` when two accounts have a calendar with the same name, such as
`iCloud/Home` and `Google/Home`. An account (`-a`) can be its name, its id, or
its kind: `icloud`, `google`, `exchange` or `caldav`.

## Uninstall

```bash
cargo uninstall rcal
```

Add the same `--root` you installed with, if any. Then remove rcal from
System Settings > Privacy & Security > Calendars.

## Limits

- macOS only, since it relies on EventKit.
- An event that spans several days is listed only under its first day.
- rcal doesn't invite people to events or show who's attending.
- To ask for calendar access in its own name, rcal uses
  `responsibility_spawnattrs_setdisclaim`, a function in libSystem that's
  stable and widely used, though not in Apple's public headers.

## Project layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | Commands, flags and output |
| `src/store.rs` | A safe wrapper around EventKit ([`objc2-event-kit`](https://crates.io/crates/objc2-event-kit)) |
| `src/when.rs` | Date and duration parsing |
| `src/identity.rs` | Asks macOS for calendar access as rcal |
| `build.rs`, `Info.plist` | Put the text macOS shows in its permission prompt into the binary |

## License

MIT. See [LICENSE](LICENSE). rcal is not affiliated with Apple.
