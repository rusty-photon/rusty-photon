# ADR-031: Dates, times and time zones are jiff's

## Status

Accepted (2026-12-14, by the owner). The migration off chrono is
[issue #2171](https://github.com/rusty-photon/rusty-photon/issues/2171).
It lands in slices, with the independent services first and the
crates that share `rp-ephemeris`'s types together.

## Context

The workspace's dates and times came from `chrono`, and its site time
zones from `chrono-tz`. chrono 0.4.46 (2026-12-10) is chrono's last
release. Its crate documentation says chrono is deprecated and no
longer maintained, that chrono-tz will no longer receive time zone
database updates, and that users should move to `jiff` or `time`
(RUSTSEC-2026-0543).

What the workspace needs from a date-time library:

- **Instants.** Nearly every use is "now, in UTC": stamps on records,
  events and logs, and the UTC an ERFA call is given.
- **A site's time zone rules.** `rp-ephemeris` names the observing night
  an instant belongs to by the site's local noon, under the DST rules
  of the IANA zone `tzf-rs` finds for the site.
- **The host's local time.** `ap-mount` gives the mount controller the
  host's offset, local date and local time. The `guider` names its
  guide logs by local time and turns a night at local noon.
- **Text that stays the same.** RFC 3339 stamps in UTC to the second or
  the millisecond, strftime file names, and JSON that `session-runner`
  persists between builds.

## Decision

**Dates, times and time zones are `jiff`'s.** An instant is a
`jiff::Timestamp`. A local time is a `jiff::ZonedDateTime`, the host's
from `ZonedDateTime::now()` or `TimeZone::system()`. A site's zone is a
`jiff::tz::TimeZone` looked up by its IANA name. A civil date or time
of day is a `jiff::civil` value, and a signed span of time between
instants is a `jiff::SignedDuration`. A duration of configuration or
state stays a `std::time::Duration` (workspace.md § Duration Units).

The text forms come from jiff's own formatting:

- `format!("{ts:.0}")` is RFC 3339 in UTC to the second
  (`2026-12-14T04:01:51Z`), and `{ts:.3}` to the millisecond.
- `strftime` takes the same directives as before for file names and
  pages.
- A `Timestamp` serializes as RFC 3339 and reads the RFC 3339 that
  chrono wrote.

jiff takes its time zone rules from the platform. On Unix it reads the
system's zoneinfo, so the rules update with the OS's `tzdata`. On
Windows, which keeps no copy of the IANA database, it embeds
`jiff-tzdb` (the default `tzdb-bundle-platform` feature), and it maps
the host's Windows zone name to an IANA zone.

## Consequences

- **The site rules update.** On the Pi they follow the OS. On Windows
  they follow the `jiff-tzdb` a build carries, which a dependency bump
  refreshes. chrono-tz's rules never change again.
- **On Windows the host's offset can lag a rule change.** After a
  government changes its DST rules, Windows Update and a `jiff-tzdb`
  release can reach the NUC at different times, so jiff's offset and
  Windows' can disagree for a while. A one-time check cannot rule that
  out, so it is the code that keeps the lag harmless:
  - `ap-mount` takes the offset, the local date and the local time from
    one instant (`host_clock`), so the controller's UTC, and with it its
    sidereal time and pointing, is right whatever offset it gets. A
    stale offset can only put the keypad's local time an hour off, as
    every DST change already does until the next initialization
    ([ap-mount.md § Initialization](../services/ap-mount.md#initialization)).
    A unit test holds the date and time less the offset to the
    instant's UTC.
  - The night turns at local noon, so an hour's error moves the turn to
    11:00 or 13:00, hours away from any night's frames.
  - The guide logs' local stamps and names are cosmetic.
- **The range is years −9999 to 9999.** chrono reached further. The
  ERFA refusals of far years stay reachable: ERFA's calendar floor is
  year −4799.
- **`time` stays in the lock.** `rcgen`, `x509-parser`,
  `tracing-appender` and the `ascom-alpaca` fork depend on it, and
  `doctor` reads certificate expiry through it, because those crates
  speak `time::OffsetDateTime`. `jiff` was already in the lock through
  `rmcp`.

## Alternatives

- **`time`.** It has no IANA time zone rules: only fixed offsets and the
  host's local offset, which it asks the OS for. The site's night would
  need a third crate for the rules, which is the position chrono-tz
  leaves us in. Neither of its serde forms of an `OffsetDateTime` is
  RFC 3339: it is a tuple of numbers, or with the
  `serde-human-readable` feature `2026-12-14 04:01:51.0 +00:00:00`. So
  every persisted field would need an attribute, and one that was
  missed would write what the previous build cannot read. Asking the OS for the host's offset is its
  one advantage, and the consequence above makes that offset's lag
  harmless.
- **Staying on chrono.** It is unmaintained, and chrono-tz's rules are
  frozen.
