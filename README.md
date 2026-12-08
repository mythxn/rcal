# rcal

A small, fast Apple Calendar CLI for macOS, written in Rust on top of EventKit
(no AppleScript). It reads and changes the same calendars Calendar.app shows:
iCloud, Google, Exchange, CalDAV, or local ones.

- List, show, create, update and delete events
- Repeating events and alerts
- Filter by calendar or account
- `--json` on every command, so scripts and AI agents can use it

## Install

Needs macOS 14 or later and Rust 1.85 or later.

```bash
cargo install --git https://github.com/mythxn/rcal
```

Or from a clone: `cargo install --path .`. Both put `rcal` in `~/.cargo/bin`.

## Usage

```text
rcal calendars                                   # your calendars and their ids
rcal today
rcal list                                        # today + next 6 days
rcal list --from 2026-12-20 --days 14 -c Home
rcal show <id>
rcal add "Dentist" --start "2026-12-15 18:00" --duration 45m -c Home -l "Clinic"
rcal add "Holiday" --start 2026-12-24 --end 2026-12-26      # all-day, 3 days
rcal update <id> --start "2026-12-15 19:00"                  # keeps the length
rcal update <id> --title "New name" --notes ""               # "" clears a field
rcal delete <id>
rcal delete <id> --on 2026-12-15                 # one occurrence of a repeating event
rcal delete <id> --on 2026-12-15 --all-future    # that one and every later one
```

Add `--json` to any command for machine-readable output.

Repeats and alerts (on `add` and `update`):

```text
rcal add "Pay card" --start "2026-12-23 16:00" --repeat monthly -A 0
rcal add "Dentist" --start "2026-12-12 18:00" --repeat monthly --every 6 -A 30m
rcal update <id> --repeat none --no-alerts      # a whole series unless --on is given
```
All-day alerts count from 09:00 that day.

## Accounts (iCloud, Google, Exchange…)

rcal sees every calendar account added to macOS in
System Settings > Internet Accounts, so iCloud and Gmail calendars both work
with no extra setup in rcal.

```text
rcal accounts                      # connected accounts and how many calendars each has
rcal accounts --add                # opens Internet Accounts to add e.g. Google
rcal calendars -a google           # one account's calendars (name, id, or kind)
rcal list -a google -a icloud      # events from those accounts only
rcal add "Lunch" --start 13:00 -c Google/Work   # Account/Calendar when names clash
```

Dates: `YYYY-MM-DD`, `"YYYY-MM-DD HH:MM"`, `HH:MM` (today), `today`, `tomorrow`.
Durations: `45m`, `2h`, `1h30m`.

## Calendar access

The first run shows a macOS prompt asking to let **rcal** use your calendars.
rcal asks in its own name rather than its parent app's (see `src/identity.rs`),
so it works from any terminal, editor or agent, even one that macOS won't
let ask for calendar access. You can change the grant in
System Settings > Privacy & Security > Calendars.

The binary is ad-hoc signed, so macOS may ask again after a rebuild.

## How it's built

- `src/main.rs`: commands and output
- `src/store.rs`: safe wrapper over EventKit (`objc2-event-kit`)
- `src/when.rs`: date and duration parsing
- `src/identity.rs`: makes macOS ask for calendar access as rcal
- `build.rs` + `Info.plist`: embeds the usage text macOS needs to show the prompt

## License

MIT
