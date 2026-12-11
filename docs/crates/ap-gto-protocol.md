# `ap-gto-protocol` Crate Design

The command language of Astro-Physics' GTO servo controllers, as a pure
library: the typed command set `ap-mount` sends, the class of each
command, the shape of each reply, the reply parsers, and the wire
newtypes with their conversions to the conventions ASCOM uses. It is
named after the protocol, as `skywatcher-motor-protocol` is, and has its
shape: commands built from typed values, replies decoded in the context
of the command that asked, errors that carry what arrived.

The facts it encodes, and where each comes from, are in
[the command language's engineering notes](../references/astro-physics-gto-command-set.md),
whose source keys ([CMD], [CP4M], [PIER], [V2M], G7a and the others,
§ Sources) this document uses as they are defined there. This document
designs the crate on top of them. Its user is the
[`ap-mount`](../services/ap-mount.md) service, which owns the transport,
the timing and every decision about what to send when
([the plan](../plans/astro-physics-mount.md#recommended-shape)).

This is a workspace library, not a service. It depends on `thiserror`
and nothing else.

## Scope

In scope:

- **The command set**: every command the first version sends, and the
  two network reads stage A0's probe sends, each a value built from
  typed parts, so that no constructor can make an invalid frame and no
  raw text reaches the wire. Each command encodes to its exact bytes and
  parses back from them.
- **The classification of each command**, which the service's gates
  read in place of command text: its class, its effect on a park,
  whether it is stop-class on a mount in a given park state, and the
  shape of its reply and what a silence means.
- **The reply decoders**, one per command, and the parsers under them:
  the sexagesimal precisions, `:GOS#` in its 13- and 14-character
  and longer forms, `:V#`, `:G_E#`, the date, the pier side, and the
  one-character and goto replies.
- **The wire newtypes** ([ADR-006](../decisions/006-typed-physical-quantities-for-mount-pointing.md))
  and their named conversions: longitude west-positive, the UTC offset
  negated, the two-digit year, the pier side as a pointing state, a
  pulse duration that cannot be zero.
- **The controller gate** (`:V#` on the P02 line of the GTOCP4, 5 and 6)
  and **the power-up signature** as exact predicates.
- **The fixtures**: the controller's replies as captured, and as
  documented where no capture exists, which the crate's tests decode and
  the service's simulator answers with.

Out of scope, each the service's or another crate's:

- **I/O and framing.** Reading up to `#`, waiting out a silence, dropping
  the line feed the controller adds over TCP, settling the line after a
  late reply, reconnecting: the transport's, whose reply specs this
  crate's [reply shapes](#reply-shapes) map onto one for one
  ([`rusty-photon-shared-transport` § Reply shapes](rusty-photon-shared-transport.md#reply-shapes)).
  This crate does not depend on the transport crate.
- **Time.** How long a silence counts as a refused goto, how long a
  pulse runs, when to poll.
- **Policy.** Which classes a connect may send, when a parked mount may
  be sent a command that ends its park, how the park, the initialization
  and the resume are sequenced, how the power-up signature is weighed
  against a park near the pole: the service's, on the classification
  this crate gives it ([ap-mount.md](../services/ap-mount.md); the
  plan's C1–C7).
- **ASCOM.** No `ascom-alpaca` type appears; the conversions return
  `f64` hours and degrees and plain integers in ASCOM's conventions, and
  the service builds ASCOM values from them.
- **What the controller does not yet have on record**: the watchdog's
  commands (stage A0 adds them, its reset and its arm as
  [keep-alives](#classification)), the custom rates' writes (A9), the PE
  curve (A13), open-ended moves (`MoveAxis`), firmware parks, and the
  meridian delay, which the driver never writes (the plan's decision 16).

## Dependencies

| Crate | Purpose |
|---|---|
| `thiserror` | `RangeError`, `DecodeError`, `FromWireError`, `Unsupported`, `FixtureError` |
| `proptest` *(dev)* | the property tests |
| `ap-gto-protocol` *(dev, itself with `fixtures`)* | turns the `fixtures` feature on for the crate's own tests, so `cargo test` and `cargo miri test` run `tests/fixtures.rs` and the fixture parser's unit tests with no flag; not `required-features`, which skips a test silently when the feature is off |

No `serde`: the service's configuration holds the site in ASCOM's
conventions and converts to the wire at initialization, so nothing here
is deserialized. No `chrono` or `time`: the service passes civil date
and time fields in, and the crate checks their ranges. No `tokio`, no
`ascom-alpaca`, no first-party crate.

## Module layout

```
crates/ap-gto-protocol/
├── src/
│   ├── lib.rs          # crate root + re-exports; #![deny(unsafe_code)]
│   ├── command.rs      # Command and its class enums, CommandClass, ParkEffect, encode, from_wire
│   ├── shape.rs        # ReplyShape, Silence
│   ├── reply.rs        # Reply, Command::decode_reply, SetReply, SlewReply, SyncReply
│   ├── sexagesimal.rs  # Precision, the hour and degree grammars, exact parse and format
│   ├── units.rs        # the wire newtypes and their conversions
│   ├── status.rs       # StatusString (:GOS#)
│   ├── features.rs     # FeatureMask (:G_E#)
│   ├── version.rs      # ControllerVersion, SupportedController, Unsupported
│   ├── signature.rs    # is_power_up_signature
│   ├── error.rs        # RangeError, DecodeError
│   └── fixtures.rs     # the fixture parser and the embedded fixtures, behind `fixtures`
└── tests/
    ├── property_tests.rs
    ├── fixtures.rs     # every fixture decodes as its file says
    └── fixtures/       # § Fixtures
```

Crate-root attributes match the sibling crates
(`#![cfg_attr(coverage_nightly, feature(coverage_attribute))]`,
`#![deny(unsafe_code)]`, the workspace lints).

## The command set

`Command` is an enum of class enums, so a command's class is its
place in the type and cannot be stated wrongly:

```rust
pub enum Command {
    Link(Link),          // changes only this port's reply format or input buffer
    Read(Read),          // answers and changes nothing
    Setting(Setting),    // a servo setting: the site, the clock, PEM playback
    Target(Target),      // the shared goto and sync target
    Sync(Sync),          // redefines where the mount thinks it points
    Stop(Stop),          // stops motion or tracking
    Tracking(Tracking),  // starts or changes tracking
    Motion(Motion),      // a goto or a timed move
    Park,                // :KA#   parks where the mount stands
    Unpark,              // :PO#   leaves the park, restoring the stored calibration
    KeepAlive(KeepAlive),// renews or starts the servo watchdog's countdown; A0 adds its members
}

pub enum Link     { ClearBuffer /* # */, LongFormat /* :U# */ }
pub enum Read     { Version, Status, Features,              // :V# :GOS# :G_E#
                    RightAscension, Declination,            // :GR# :GD#
                    Altitude, Azimuth,                      // :GA# :GZ#
                    SiderealTime, LocalTime, Date,          // :GS# :GL# :GC#
                    Latitude, Longitude, UtcOffset,         // :Gt# :Gg# :GG#
                    PierSide,                               // :pS#
                    CustomRaRate, CustomDecRate,            // :Rr# :Rd#
                    TcpPort, UdpPort }                      // :ITP# :IUP#   (A0's probe)
pub enum Setting  { LocalTime(ClockTime),                   // :SLHH:MM:SS#
                    Date(CalendarDate),                     // :SCMM/DD/YY#
                    UtcOffset(UtcOffset),                   // :SG±HH:MM:SS#
                    Latitude(SiteLatitude),                 // :St±DD*MM:SS#
                    Longitude(SiteLongitude),               // :SgDDD*MM:SS#
                    PemPlayback(PemPlayback) }              // :pP#  :p#
pub enum Target   { RightAscension(RightAscension),         // :SrHH:MM:SS.SS#
                    Declination(Declination),               // :Sd±DD*MM:SS.S#
                    HourAngle(HourAngle) }                  // :Sh±HH:MM:SS.SS#
pub enum Sync     { Recalibrate /* :CMR# */, Calibrate /* :CM# */ }
pub enum Stop     { Quit /* :Q# */, TrackingOff /* :RT9# */ }
pub enum Tracking { Sidereal, Lunar, Solar, King, KingOff } // :RT2# :RT0# :RT1# :RT8# :RT3#
pub enum Motion   { Slew /* :MS# */, Pulse(Pulse) }         // :Mn|s|e|wNNN#
pub struct Pulse  { pub direction: GuideDirection, pub duration: PulseDuration }
pub struct KeepAlive(Infallible); // uninhabited until A0; then an enum: Reset, and SetInPlace built only through Arm
// A0 adds: pub struct Arm; Arm::commands() -> [Command; 2]: KeepAlive(SetInPlace), then KeepAlive(Reset)
```

There is no variant that carries text, so nothing outside this list can
be encoded: a command the crate does not know cannot reach the wire
through it, and the service's guarded `CommandString` (the plan's C7)
has no pass-through to reach for.

### Encoding

`Command::encode_into(&self, out: &mut Vec<u8>)` appends the whole frame
and cannot fail, since every value it formats is in range by
construction; `encode()` allocates. The rules, from the reference
(§ Sexagesimal fields):

- `:` first and `#` last, no space after the command letters (INDIGO,
  N.I.N.A., APCC and Astro-Physics' FindMounts send none), except `#`
  alone for `ClearBuffer`.
- Targets at high precision: right ascension and hour angle to a
  hundredth of a second, declination to a tenth of an arcsecond, as the
  AP V2 driver sends right ascension and declination to a GTOCP4 from
  P01-04 and N.I.N.A. sends the hour angle. The sign is always written
  for a declination and an hour angle.
- The site in whole arcseconds (`:St±DD*MM:SS#`, `:SgDDD*MM:SS#`), the
  local time in whole seconds, the UTC offset as `±HH:MM:SS`, the date
  as zero-padded `MM/DD/YY`. Each `Setting` carries a type that holds
  exactly what its frame writes (`SiteLatitude`, `SiteLongitude`,
  `ClockTime`; § Wire newtypes and conversions), so a write neither
  drops a digit nor rounds into a value the wire cannot hold.
- A pulse as at least three digits (`:Mn005#`).

`Command::mnemonic()` names the command for logs and errors (`":GOS#"`,
`":Sr"`).

### Parsing a command

`Command::from_wire(&[u8]) -> Result<Command, FromWireError>` is the
inverse of `encode`. It takes the command in any precision and sign
form the controller accepts ("Input data ... will be recognized in any
format", [CMD]), with or without a space after the letters, and refuses
anything outside the command set by name (`NotInCommandSet`), a value out
of range, and a missing `#`. In particular:

- An hours argument takes every precision a reply does, whole seconds
  (`HH:MM:SS`, the form [CMD] prints for the setters) among them.
- `:SG` takes the offset signed, or unsigned in the 24-hour form, a value
  above 12 h folding to a negative one; `:SC` takes the date grammar of
  `:GC#`'s reply.
- `:St` and `:Sg` take a degrees field in any precision whose value is
  whole arcseconds, the unit `SiteLatitude` and `SiteLongitude` hold; a
  tenth other than `.0` is `OutOfRange`.
- A pulse's letters with no digits (`:Ms#`) are an open-ended move,
  outside the set, so `NotInCommandSet`; `:Mn000#` is `OutOfRange`, since
  a `PulseDuration` cannot be zero.
- A `#` inside the frame, such as two commands in one write (`#:U#`), is
  `Malformed("frame")`: one frame is one command.

Two users need it:

- **The service's simulator**, which receives encoded frames and must
  know what was asked, so it parses them here rather than matching text.
- **The service's `CommandString` translation** for N.I.N.A.'s
  Astro-Physics park (the plan's C7), which appends the `#` N.I.N.A.
  leaves off and parses: `:Sh11:59:59.80` and `:Sh-06:00:00.00` become
  `Target::HourAngle`, `:Sd+89*59:59.0` `Target::Declination`, `:Q`
  `Stop::Quit`, `:KA` `Park`. N.I.N.A.'s `:RD0.00000` and `:SM0:00` come
  back `NotInCommandSet`, since the driver never sends them; what the
  translation does with each is the service's.

## Classification

The properties of each command, each a `const fn` on `Command`:

```rust
pub enum CommandClass { Link, Read, Setting, Target, Sync, Stop, Tracking, Motion, Park, Unpark, KeepAlive }
pub enum ParkEffect   { Keeps, Ends, Unknown }
pub enum ParkState    { Parked, Unparked }   // as a fresh status reads the mount

impl Command {
    pub const fn class(&self) -> CommandClass;
    pub const fn park_effect(&self) -> ParkEffect;
    pub const fn is_stop_class_on(&self, mount: ParkState) -> bool;
    pub const fn reply_shape(&self) -> ReplyShape;
    pub const fn silence(&self) -> Silence;
}
impl CommandClass { pub const fn changes_nothing_on_the_mount(self) -> bool; } // Link | Read
impl ParkEffect   { pub const fn may_end_park(self) -> bool; }                 // Ends | Unknown
```

**Stop-class is judged against the mount's state, not the command's
name**, as the transport's contract has it
([§ Stops and keep-alives](rusty-photon-shared-transport.md#stops-and-keep-alives)):
a quit stops an unparked mount and ends the park of a parked one, which
starts it tracking. `is_stop_class_on(mount)` is true for a `Stop`
command on an unparked mount, and on a parked mount only for a `Stop`
command whose park effect is `Keeps`; today no `Stop` command's is, so
on a parked mount nothing is stop-class. The service reads the state
first and asks with it.

**A keep-alive** renews, or starts, the servo watchdog's countdown, and
moves nothing. Whether it is one in the transport's sense, a countdown
whose end is a stop in place, depends on the action the servo holds,
which this crate cannot see: the class names what the command does to
the countdown, and the service sends it only where the plan's C5 has the
action known to be "In Place". The write that sets the action to In
Place belongs to the class only as the first half of an arm: the pair,
that write and then the reset, schedules a stop in place and nothing
else, which the transport's contract counts as one keep-alive. So the
class holds two members, `KeepAlive::Reset` and `KeepAlive::SetInPlace`,
and the second can be built only through `Arm`, a value outside
`Command` whose one method yields the pair, `SetInPlace` then `Reset`,
in that order. Each is an ordinary `Command`, one frame with its own
reply shape, sent as its own exchange: the service sends the two under
its motion lock, back to back, and treats a failed `Reset` after a sent
`SetInPlace` as a failed arm, which leaves the action In Place and no
countdown running. A write of the action on its own cannot be built by
any caller, and `from_wire` parses `SetInPlace` for the simulator as any
other frame. The class has no
members until A0 captures the reset and the action's write from APCC's
traffic; the watchdog's other commands (its interval, its action set to
anything but In Place, its disarm) are `Setting`s. Until then
`KeepAlive` is a struct over `std::convert::Infallible`, so no keep-alive
can be built, encoded or parsed, and every arm of the classification
that meets one is an empty `match`; `Arm` does not exist yet, since it
has nothing to build. A struct rather than an enum with no variants,
which the workspace's lints refuse; A0 turns it into the enum of its two
members and adds `Arm`, and each of those arms then fails to compile
until it classifies them.

| Command | Class | Park effect | Stop-class on | Reply shape | Why the park effect |
|---|---|---|---|---|---|
| `#`, `:U#` | Link | Keeps | — | `Nothing` | [CMD]'s initialization sends both to a parked mount before `:PO#`; rig2's parked mount stays parked through them (G7a) |
| `:V#`, `:GOS#`, `:G_E#`, `:GR#`, `:GD#`, `:GA#`, `:GZ#`, `:GS#`, `:GL#`, `:GC#`, `:Gt#`, `:Gg#`, `:GG#`, `:pS#`, `:Rr#`, `:Rd#`, `:ITP#`, `:IUP#` | Read | Keeps | — | `Frames(1)` | Reads; rig2's parked mount answers them and stays parked (G7a), but for `:ITP#` and `:IUP#`, which the G7a record does not hold: Astro-Physics' FindMounts sends those two to every controller on the network, parked or not, and A0 records their effect |
| `:SL…`, `:SG…`, `:St…`, `:Sg…` | Setting | Keeps | — | `Bytes(1)` | [CMD]'s initialization sends them to a parked mount before `:PO#`; rig2's parked mount stays parked through APCC's `:SL` |
| `:SC…` | Setting | Keeps | — | `Frames(2)` | As `:SL` |
| `:pP#`, `:p#` | Setting | Unknown | — | `Nothing` | Not in [CMD]'s list of what ends a park, and not observed |
| `:Sr…`, `:Sd…`, `:Sh…` | Target | Unknown | — | `Bytes(1)` | As PEM |
| `:CMR#`, `:CM#` | Sync | Ends | — | `Frames(1)` | "a move, quit, calibrate, or park-off command" ends a park ([CMD]) |
| `:Q#` | Stop | **Ends** | an unparked mount | `Nothing` | A quit |
| `:RT9#` | Stop | Unknown | an unparked mount | `Nothing` | Not in [CMD]'s list, and not observed |
| `:RT2#`, `:RT0#`, `:RT1#`, `:RT8#`, `:RT3#` | Tracking | Unknown | — | `Nothing` | As `:RT9#` |
| `:MS#` | Motion | Ends | — | `FirstDecides { alone: b"0" }`, silence an answer | A move |
| `:MnNNN#`, `:MsNNN#`, `:MeNNN#`, `:MwNNN#` | Motion | Ends | — | `Nothing` | A move |
| `:KA#` | Park | Keeps | — | `Nothing` | It parks |
| `:PO#` | Unpark | Ends | — | `Nothing` | Park-off |
| The watchdog's reset (`Reset`), and its action set to In Place (`SetInPlace`, built only through `Arm`, sent just before a `Reset`) (A0) | KeepAlive | — | — | — | A0 |

**What the service builds on it.** "A connect only reads" is a gate that
passes `Link` and `Read`, and the `Stop` commands C1 names where
`is_stop_class_on` says so for the state it has read. "A parked mount
is never sent a command that ends its park" is a gate that refuses every
command whose `park_effect().may_end_park()` on a mount a fresh status
reads parked, but for `Unpark` and the re-park C3 allows. Both read the
command's type, never its text, so a command added to the set without a
class does not compile, and one whose effect nobody has observed is
refused a parked mount until someone does.

**`Unknown` is refused, not guessed.** A command whose effect on a park
no source states and no capture shows reads `Unknown`, which the gate
treats as `Ends`. A stage that observes a parked mount keep its park
through one (A6, A7) moves it to `Keeps` with the record cited beside
it, and the change is one line in `park_effect`. `:RT9#` stops an
uninitialized controller's blind tracking (C2), which only an unparked
controller does, so its `Unknown` costs that path nothing.

## Reply shapes

The five shapes of the command language, named as the transport names
its reply specs, so the service's codec maps each one for one:

```rust
pub enum ReplyShape {
    Nothing,                                // 4. nothing comes back
    Frames(u8),                             // 1. one '#'-terminated frame; 2. two (:SC)
    Bytes(u8),                              // 3. one byte, no terminator
    FirstDecides { alone: &'static [u8] },  // 5. a byte in `alone` is the whole reply,
}                                           //    any other begins a frame to '#' (:MS#: b"0")

pub enum Silence { Failure, Answer }        // what no reply means
```

`Command::silence()` is `Answer` for `:MS#` and for every `Nothing`
command, whose silence is its reply, and `Failure` for every other.

| Reply shape, silence | The transport's `ReplySpec` |
|---|---|
| `Nothing` | `ReplySpec::Nothing` |
| `Frames(1)`, `Failure` | `ReplySpec::FRAME` |
| `Frames(2)`, `Failure` | `Expect { shape: Frames(2), silence: Failure }` |
| `Bytes(1)`, `Failure` | `Expect { shape: Bytes(1), silence: Failure }` |
| `FirstDecides { alone: b"0" }`, `Answer` | `Expect { shape: FirstDecides { alone: b"0" }, silence: Answer { after, settle } }` |

`Silence::Answer` is `:MS#`'s alone: a refused goto can answer nothing
([CMD]). The bounds of that silence, `after` and `settle`, are times,
so they are the service's. `:Sh` is `Bytes(1)` on the analogy of `:Sr`
and `:Sd`, since no source records its reply; stage A6's park confirms
it, and a different shape is a one-line change here (§ Decision
rationale).

**What the decoders receive.** The transport drops the line feed the
controller adds over TCP as reply filler, where a reply's first byte is
awaited, so a decoder sees the same bytes over TCP and serial and needs
no rule for it; a line feed inside a reply is `Malformed`. What arrived
reaches the decoder as

```rust
pub enum Received<'a> { Bytes(&'a [u8]), Silence }
```

`Bytes` holds what the shape read, terminators included, the two frames
of `Frames(2)` back to back; a late reply after an answering silence
(the transport's `Late`) is decoded from its bytes like any other, and
what its lateness means is the service's. `Silence` is the refused goto
for `:MS#`, the expected outcome for a `Nothing` command, and
`DecodeError::Empty` for every other command, whose silence the
transport reports as a timeout before a decoder sees it. Bytes for a
`Nothing` command are `TrailingBytes`.

## Replies

`Command::decode_reply(&self, received: Received<'_>) -> Result<Reply, DecodeError>`
decodes in the context of the command that asked, since the shape and
the grammar are the command's, not the reply's:

```rust
pub enum Reply {
    Nothing,                                   // a ReplyShape::Nothing command
    Version(ControllerVersion),
    Status(StatusString),
    Features(FeatureMask),
    RightAscension(Reading<RightAscension>),   // Reading<T> { value: T, precision: Precision }
    Declination(Reading<Declination>),
    Altitude(Reading<Altitude>),
    Azimuth(Reading<Azimuth>),
    SiderealTime(Reading<SiderealTime>),
    LocalTime(Reading<LocalTime>),
    Date(DateReading),                         // Set(CalendarDate), or NotSet for 0/0/0 or 1/1/0
    Latitude(Reading<Latitude>),
    Longitude(Reading<Longitude>),
    UtcOffset(Reading<UtcOffset>),
    PierSide(PierSide),
    Port(NetworkPort),                         // :ITP#, :IUP#
    Set(SetReply),                             // the Bytes(1) commands
    DateSet(SetReply),                         // :SC, Frames(2)
    Slew(SlewReply),                           // :MS#, FirstDecides
    Sync(SyncReply),                           // :CM#, :CMR#
}

pub enum SetReply  { Accepted /* '1' */, Refused /* '0' */ }
pub enum SlewReply { Accepted, RefusedWithReason(String), RefusedSilently }
pub enum SyncReply { Matched, Other(String) }
```

- **A read carries its precision**, so the service knows whether its
  port answers in long format (C1 sends `:U#` once where it does not)
  and can require high precision where an exact value matters.
- **`SetReply`**: `1` is accepted; `0`, the Meade convention INDI's
  setters test for, is refused; any other byte is a `DecodeError`.
  [CMD] documents only `1`.
- **`DateSet`** needs both frames. A first frame starting `0` is
  refused; otherwise each frame is spaces, with or without a leading `1`
  (INDIGO's code expects one where [CMD] shows none), and anything else
  is `Malformed`.
- **`SlewReply`**: `0` is accepted; `1` to `9` followed by text up to
  `#` is refused with the text after the digit, trailing spaces trimmed (the two texts
  [CMD] gives differ, so the crate keeps the text and never matches on
  it); silence is `RefusedSilently`; any other first byte is a
  `DecodeError`, which the service treats as a goto of unknown outcome
  and confirms against a status read.
- **`SyncReply`**: `Matched` when the frame, its trailing spaces trimmed
  and its remaining runs of spaces taken as one, reads
  `Coordinates matched.`, as [CMD]'s `Coordinates     matched.        #`
  does; anything else is `Other` with the
  text, since what the controller answers to a sync it ignores while
  slewing is not recorded. The service treats `Other` as a sync not
  confirmed.
- **The custom rates** (`:Rr#`, `:Rd#`) are decoded once A0 records
  their reply: a signed offset from the sidereal rate, held exactly to
  the digits the controller sends, as [CMD]'s write form `sxxx.xxxx`
  suggests, in a `Reply::CustomRate` that arrives with its decoder. Until
  then `decode_reply` for either returns
  `DecodeErrorKind::FormatNotRecorded`, whatever arrived, and the poll
  does not send them.

## Sexagesimal fields

Every position and time is held as an **exact integer** in the finest
unit the wire carries, never as a float:

| Kind | Unit | Short | Whole seconds | Long | High |
|---|---|---|---|---|---|
| Hours | centiseconds of time | `HH:MM.T` (T = tenths of a minute) | `HH:MM:SS` | `HH:MM:SS.S` | `HH:MM:SS.SS` |
| Degrees | deciarcseconds | `sDD*MM` | — | `sDD*MM:SS` | `sDD*MM:SS.S` |

`WholeSeconds` is the form an uninitialized VCP4-P02-22 answers `:GR#` in
once the controller has received a `:U#` (`00:00:00#`, rig2 after a
power-up and APCC's `:U#`, 2026-11-29; the AP1100, 2026-12-11), while the
same batch answers `:GS#` in `High`; before any `:U#` it answers `Short`
(`00:00.0#`) beside a long `:GD#`: a reading's precision is that
field's, not the port's. It is an hours precision only; a degrees field in whole
arcseconds is [CMD]'s `Long`, so no degrees reading carries
`WholeSeconds`, and a degrees value formats at it as at `Long`.

The degree field takes two or three digits in every precision, and the
sign is optional where the quantity cannot be negative: rig2 answers
`:GZ#` with `+00*02:39.0#` (G7a), and INDI records `:Gg#` as
`+77*01:42#`, so azimuth and longitude read `DD` or `DDD` degrees, a
`+` accepted, at each precision.

```rust
pub enum Precision { Short, WholeSeconds, Long, High }   // ALL: the four; DEGREES: Short, Long, High
```

The grammar is strict where the controller is: one or two digits for
hours (the same uninitialized controller answers `:GH#` with `0:00.0#`),
two for minutes and seconds, minutes and seconds `00` to `59` (a `60`, which
P01 firmware once produced, is `OutOfRange`), `*` as the degree mark,
`:` and `.` as separators, an optional `+` or `-`, nothing before the
value and nothing after it but `#`. A short reading is the value as
written: `00:00.0` is exactly zero, not "between 0 and 6 s".

Each read type formats itself at a precision (`format(Precision)`), the
reply text the simulator answers with and the property tests parse back;
a value between the precision's steps is truncated toward zero, since
whether the controller rounds or truncates is not recorded. The sign is
always written for the signed quantities; azimuth and longitude write a
`+` and two degree digits below 100°, three from it, as rig2's `:GZ#`
and INDI's Lima `:Gg#` do.

Why integers:

- **Round trips are exact.** Formatting a value at a precision and
  parsing it back gives the same value and the same precision, for
  every value the precision can hold: a property the tests state.
- **Comparisons are exact.** The power-up signature is a declination of
  exactly ±90°; a float that parsed `+90*00:00.0` might not
  compare equal to 90.0 after a conversion, an integer does.
- **Rounding happens once, with its carry, at the edge.** `from_hours`,
  `from_degrees` and their kin round an `f64` to the unit and carry into
  the next field, and fold a right ascension of 24:00:00.00 to
  00:00:00.00, which INDIGO's comments name as a value no controller
  takes.

## Wire newtypes and conversions

Each is a newtype over its exact integer, valid by construction: the
constructors check the range and return `RangeError`; the conversions
are named methods, total over the type, and no blanket arithmetic is
derived ([development-workflow.md § Typed physical quantities](../skills/development-workflow.md#typed-physical-quantities-newtypes-over-bare-f64i32)).

| Type | Wire | Holds | Range | Named conversions |
|---|---|---|---|---|
| `RightAscension` | `HH:MM:SS.SS` | centiseconds | [0, 24 h) | `from_hours(f64)`, `hours() -> f64` |
| `HourAngle` | `±HH:MM:SS.SS` | centiseconds | [−12 h, +12 h] | `from_hours(f64)`, `hours()` |
| `SiderealTime` | `HH:MM:SS.SS` | centiseconds | [0, 24 h) | `hours()` |
| `LocalTime` | reads `HH:MM:SS.SS` | centiseconds | [0, 24 h) | `hours()` |
| `ClockTime` | writes `HH:MM:SS` | whole seconds | [0, 24 h) | `from_hms(u8, u8, u8)`, `hms()` |
| `Declination` | `±DD*MM:SS.S` | deciarcseconds | [−90°, +90°] | `from_degrees(f64)`, `degrees() -> f64` |
| `Altitude` | `±DD*MM:SS.S` | deciarcseconds | [−90°, +90°] | `degrees()` |
| `Azimuth` | `DD*MM:SS.S` or `DDD*MM:SS.S`, a `+` accepted | deciarcseconds | [0°, 360°) | `degrees()` |
| `Latitude` | reads `±DD*MM:SS.S` | deciarcseconds, north positive | [−90°, +90°] | `degrees()` |
| `SiteLatitude` | writes `±DD*MM:SS` | whole arcseconds, north positive | [−90°, +90°] | `from_degrees(f64)`, `degrees()` |
| `Longitude` | reads `DD*MM:SS.S` or `DDD*MM:SS.S` (and the long and short forms), a `+` accepted | deciarcseconds **west** of Greenwich | [0°, 360°) | `east_degrees() -> f64` in (−180°, +180°] |
| `SiteLongitude` | writes `DDD*MM:SS` | whole arcseconds **west** of Greenwich | [0°, 360°) | `from_east_degrees(f64)`, `east_degrees()` |
| `UtcOffset` | writes `±HH:MM:SS`; reads signed or 24-hour | seconds **added to local time to give UTC** | [−12 h, +12 h] | `from_iso_seconds(i32)`, `iso_seconds() -> i32` |
| `CalendarDate` | `MM/DD/YY`; reads `/` or `:`, one or two digits | year, month, day | 1997-01-01 to 2096-12-31 | `from_ymd(u16, u8, u8)`, `ymd()` |
| `DateReading` | what `:GC#` reads: a date, or not set: `0/0/0` (each field one or two zeros) or `1/1/0` (the month and the day one or two digits, the year one) | `Set(CalendarDate)` or `NotSet` | — | `is_not_set()`, `date() -> Option<CalendarDate>` |
| `PierSide` | `East`, `West` | the side as reported | — | `pointing_state() -> PointingState`, `physical_side(counterweight_up: bool) -> PhysicalSide` |
| `GuideDirection` | `n`, `s`, `e`, `w` | — | — | — |
| `PulseDuration` | `NNN` | milliseconds | [1, 999] | `from_millis(u32)`, `millis()`, `split(total_ms: u32) -> impl Iterator<Item = PulseDuration>` |
| `PemPlayback` | `:pP#`, `:p#` | `On`, `Off` | — | — |
| `NetworkPort` | decimal | `u16` | [1, 65535] | `new(u16)`, `get()` |

Beside the named conversions, each sexagesimal type has an exact
constructor and accessor in its unit (`from_centiseconds` and
`centiseconds`, `from_deciarcseconds` and `deciarcseconds`,
`from_arcseconds` and `arcseconds`, `UtcOffset::wire_seconds`), which
`from_wire`, the decoders, the simulator and the property tests build
with; each checks the range as the float constructors do. The float
constructors refuse `NaN` and an input outside the quantity's ASCOM range
([0, 24] h for `RightAscension::from_hours`, [−180°, +180°] for
`SiteLongitude::from_east_degrees`) before they round, so the rounding
is the only step left that can carry.

The conversions that carry a sign convention, which ADR-006's newtypes
exist to keep out of the service's arithmetic:

- **`Longitude`** and **`SiteLongitude`**: the wire's west-positive
  0–360 against ASCOM's east-positive ±180. `SiteLongitude::from_east_degrees(e)`
  stores (−e) mod 360, rounded to the arcsecond, a rounding to 360°
  folding to 0°; `east_degrees()` folds back, so 99.38° W round-trips as
  −99.38, and 180° reads +180.
- **The site and the clock are written in whole units.**
  `SiteLatitude::from_degrees` and `SiteLongitude::from_east_degrees`
  round once, to the arcsecond, with the carry into minutes and degrees;
  an arcsecond is 0.0003°, far inside `rp`'s 0.01° site check.
  `ClockTime::from_hms` takes whole seconds, and the service builds it
  from the host clock truncated to the second, so it never rounds into
  the day after the date written with it. A write's value is therefore
  exactly what the frame carries, and what the controller answers when
  read back at its finer precision compares equal.
- **`UtcOffset`**: the wire's offset is the ISO offset negated.
  `from_iso_seconds(−6 h)` writes `:SG+06:00:00#`. A read in the 24-hour
  form folds a value above 12 h to a negative one, and a read that is not
  whole seconds is `OutOfRange`. An ISO offset beyond
  ±12 h (UTC+13, +14) is refused with `RangeError`: the signed form
  cannot hold it, and the 24-hour form reads it back as UTC−11 or −10,
  a day off.
- **`CalendarDate`**: the two-digit year wraps at 97 ([CMD]); a date
  outside 1997–2096 is refused.
- **`DateReading`**: a controller keeps no date through a power cycle
  ([CP4M] p. 40), and until one is written it answers `:GC#` with
  `0/0/0#` (rig2's VCP4-P02-22 after a power-up, before APCC's `:SC`,
  2026-11-29) or `1/1/0#` (the AP1100's VCP4-P02-08, 2026-12-08,
  `captured/vcp4-p02-08/`). Both read `NotSet`, a reading and not an
  error. A set date's year has two digits, so `1/1/0` can be no date;
  `01/01/00` is 2000-01-01 and reads as that. `:SC` cannot write a date
  not set (`from_wire` refuses `:SC0/0/0#` and `:SC1/1/0#` as
  `OutOfRange`).
- **`PierSide`**: `:pS#` reports the pointing state, in the convention
  Astro-Physics calls "mandated by ASCOM" ([CP4M] p. 32), so
  `pointing_state()` maps `East` to the normal state (ASCOM's `pierEast`)
  and `West` to through the pole (ASCOM's `pierWest`) with no inversion.
  `physical_side(true)` inverts it below the pole, where the reported
  side is the opposite of where the tube is ([PIER]); the service's
  guard and its displays use it, `SideOfPier` does not.
- **`PulseDuration`** cannot be zero: `:Mn000#` is an open-ended move
  that only a quit ends ([CMD]). Its ceiling is the published three
  digits; `split(total)` yields the consecutive pulses that deliver a
  longer one, each within [1, 999], summing to `total`, for C6's chain:
  999 ms each, then the remainder, and nothing for zero.
- **`HourAngle`** is signed and its sign written: N.I.N.A.'s
  `:Sh11:59:59.80` parses, and encodes back as `:Sh+11:59:59.80#`.

## `:GOS#`: `StatusString`

```rust
pub struct StatusString {
    pub park: ParkStatus,             // A: Parked, Unparked, UnparkedAutoParkOn
    pub ra_tracking: RaTracking,      // B: Lunar, Solar, Sidereal, King, Custom (C or c), Stopped
    pub dec_tracking: DecTracking,    // C: NoMotion, Custom
    pub slewing: SlewState,           // D: NotSlewing, Slewing
    pub ra_motion: RaMotion,          // E: None, East, West
    pub dec_motion: DecMotion,        // F: None, North, South
    pub guide_rate: GuideRate,        // G: Quarter, Half, One
    pub centering_rate: CenteringRate,// H, by the P02 table
    pub slew_rate: SlewRate,          // I
    pub pem: PemState,                // J: Off, Playback, Recording, Encoder
    pub condition: MountCondition,    // K: Normal, Stalled, LowVoltage, ServoFault, Limit(Limit), Killed
    pub ew_reversed: Reversal,        // L
    pub ns_reversed: Reversal,        // M
    pub rate_table: Option<RateTable>,// N; None in a 13-character string
    pub unpublished: Unpublished,     // the 15th character on, verbatim
}
```

- **Forms.** It parses 13 characters (GTOCP3 Rev T through VCP4-P01-14),
  14 (P02) and up to 32 (rig2's controller answers 16 on P02-17 and P02-22), all printable
  ASCII. Fewer than 13 is `Malformed`: the 11-character Rev S form
  belongs to a controller the gate refuses anyway.
- **Every field enum has an `Unrecognised(u8)` variant.** A character no
  source names is kept, not rejected, so a firmware that adds a value
  does not stop the driver reading its mount, and not guessed, so the
  service sees it. The predicates the service's safety rests on answer
  for it on the restrictive side.
- **The predicates.** `park_state()` gives the `ParkState` the
  classification's `is_stop_class_on` takes: `Parked` for `P` and for an
  unrecognised A, so a status nobody can read is judged parked and is
  sent no quit; `Unparked` for `0` and `1`. `is_slewing()`
  is true for every D but `0`, as INDI reads it, where INDIGO reads only
  `S`: a character nobody named counts as a slew, which C4 (`Slewing`
  from acceptance to end) and every gate that waits for a slew to end
  want. `is_moving()` is true for every E and F but `0`. `is_tracking()`
  is true for every B but `9`. `fault()` returns the condition when it is
  not `Normal`.
- **The GTOCP3's digit faults** (`1`, `2`, `4`) are read as their P02
  letters' meanings, so a status written either way decodes the same.
- **`unpublished`** keeps the characters past the fourteenth as they
  came (rig2's `3` and `9`), with no meaning attached, until A0 or
  Astro-Physics names them.

rig2's `P99000261P000039#` decodes to: parked, RA tracking stopped, no
Dec motion, not slewing, no axis moving, guide rate 1.0×, centering 0.5×,
slew 900×, PEM playback, normal, buttons not reversed, rate table 0,
unpublished `39`.

## `:V#`: `ControllerVersion` and `SupportedController`

```rust
pub enum ControllerVersion {
    Vcp { generation: u8, line: u8, revision: u8 },   // "VCP4-P02-17": 4, 2, 17
    ChipRevision(ChipLetter),                          // a GTOCP3: "V2", "S1"
}
pub struct SupportedController { /* only GTOCP4/5/6 on the P02 line */ }
pub enum Unsupported { Line { line: u8, revision: u8 }, Generation(u8), Chip(ChipLetter) }

impl TryFrom<ControllerVersion> for SupportedController { type Error = Unsupported; }
impl SupportedController {
    pub const fn generation(&self) -> Generation;          // Gtocp4, Gtocp5, Gtocp6
    pub const fn revision(&self) -> u8;                     // the yy of P02-yy
    pub const fn has_park_timer_fixes(&self) -> bool;       // P02-19 or later (C5)
}
```

Parsing and support are apart: `ControllerVersion` parses every reply
the controllers send (`VCP` and a digit, `-P` and two digits, `-` and two
digits; or a letter and an optional digit), so the service can log and
report exactly what it met, and `SupportedController` can only be built
for `VCP4`, `VCP5` and `VCP6` on the P02 line (the plan's decision 3):
any other line, the P01 line among them, is `Unsupported::Line`. A
connect that holds a `SupportedController` has passed the gate; nothing
else needs to check again.

## `:G_E#`: `FeatureMask`

A newtype over the decimal reply as a `u32`, with a method per bit
Astro-Physics names (`fork`, `encoders`, `encoder_types`, `stepper`,
`clutch_independent_encoders`, `modeling`) and the raw bits kept for
the log. It answers "clutch-independent encoders" for bit 7, as
Astro-Physics' text has it, not "firmware parks", as INDIGO reads it.
More than ten digits, or a value past `u32`, is `Malformed`.

## The power-up signature

```rust
pub const fn is_power_up_signature(dec: Declination, date: DateReading) -> bool;
```

True when the declination is exactly +90° or −90°, in whatever
precision it was read, **or** the date reads not set. rig2's VCP4-P02-22,
powered up and not yet initialized, answers `:GD#` with `+90*00:00#` and,
until a date is written, `:GC#` with `0/0/0#` (APCC's log, 2026-11-29;
`captured/vcp4-p02-22/2026-11-29-rig2-power-up-http.replies`); the
AP1100's VCP4-P02-08 in the same state answers `+90*00:00#` and
`1/1/0#` (`captured/vcp4-p02-08/`), and on VCP4-P02-22 `+90*00:00#` and
`0/0/0#` (`captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-tcp.replies`); [V2M] names right ascension 0 and
declination 90. Either half alone decides:
the date stays unset only until the first `:SC`, which an initialization
sends before its `:PO#`, and the declination stays at the pole only until
the first sync or slew. One predicate over both reads, rather than two
the service ORs, so that no caller can weigh one half and forget the
other.

The right ascension is not consulted: rig2's uninitialized controller
reads `00:00:00#`, but whether it stays 0 once such a controller's
tracking stops is not recorded, and a test that also required it could
pass an uninitialized controller as initialized. Either pole counts
because no source records a southern controller's reading, and a pole
the predicate missed would fail open. The crate states the fact and
leaves its weight to the service, which holds the precision of each
reading and decides which replies count, the margin near the pole, and
how a match fails closed (the plan's question 4;
[ap-mount.md](../services/ap-mount.md)). A property of the replies it
should know, in the reference (§ The power-up signature): in [CMD]'s
short format a declination near the pole reads `+90*00` across a window
of up to 30″, so a mount parked at Park 3 can match there; the date half
has no such window. The same uninitialized controller's `:GOS#` reads
parked (`P`) and tracking sidereal (`2`), so the status string does not
tell an uninitialized controller from a parked one.

## Errors

```rust
#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum RangeError {
    #[error("{quantity} {value} is outside {range}")]
    OutOfRange { quantity: &'static str, value: String, range: &'static str },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
#[error("reply to {command} {reply}: {kind}")]
pub struct DecodeError {
    pub command: &'static str,      // Command::mnemonic()
    pub reply: EscapedBytes,        // what arrived, non-printable bytes as \xNN
    pub kind: DecodeErrorKind,
}

pub enum DecodeErrorKind {
    Empty,                    // silence where the shape needs bytes
    Unterminated,             // a frame shape with no '#'
    TrailingBytes,            // bytes after the '#'
    Malformed(&'static str),  // the grammar does not match: which field
    OutOfRange(&'static str), // the grammar matches, the value does not: which field
    FormatNotRecorded,        // no decoder: the reply's format is not on record (:Rr#, :Rd#)
}

pub enum FromWireError { NotInCommandSet, Unterminated, Malformed(&'static str), OutOfRange(RangeError) }
```

A `DecodeError` names the command and carries the reply's bytes, escaped
as the transport's trace escapes them (`\` and every byte outside
printable ASCII as `\xNN`, cut at 256 bytes), so the service's log shows what
arrived for what was asked. A refusal (`SetReply::Refused`, a refused
goto) is a reply, not an error.

## Purity, Miri and property tests

- **No I/O, no ASCOM types, no `tokio`, no `unsafe`.** Every function is
  a function of its arguments, which is what lets the service's
  simulator, its BDD steps and its production codec share one decoder.
- **Miri.** The crate registers `[package.metadata.miri]` with
  `command = "cargo miri test -p ap-gto-protocol"`, so the scheduled
  Miri job runs its tests; the property tests run few cases under Miri,
  which the job's 30-minute bound needs.
- **Property tests** (`tests/property_tests.rs`), each over every value
  its generator can make:
  - every sexagesimal value formats and parses back to itself, at each
    of the precisions its kind takes (four for hours, three for degrees);
  - `from_hours`, `from_degrees` and `from_east_degrees` land within
    half a unit of their input and carry correctly at every field
    boundary, 24 h folding to 0 and 360° to 0°;
  - `SiteLongitude` and `UtcOffset` round-trip through ASCOM's
    conventions, `Longitude::east_degrees()` agrees with
    `SiteLongitude`'s on every whole arcsecond,
    and their wire values are the negation the reference states;
  - every `Command` round-trips through `encode` and `from_wire`, and
    every encoded frame is printable ASCII ending in `#`;
  - `park_effect()` is `Ends` for every `Motion`, `Sync` and `Unpark`
    command and for `Stop::Quit`;
  - `PulseDuration::split(total)` sums to `total` with every part in
    [1, 999];
  - every decoder returns, never panics, on arbitrary bytes; and every
    13- to 32-character printable string without a `#` parses as a
    `StatusString`;
  - `is_stop_class_on(Parked)` is false for every command whose park
    effect may end a park.
- **Unit tests** pin each reply table and each reference fact beside the
  code that encodes it, with `unwrap()` and `unwrap_err()` per
  [testing.md](../skills/testing.md).

## Fixtures

The plan's lesson about mocks applies in full: a simulator written from
the same document as the parser confirms only the reading of the
document (§ Options 3). So the parsers are tested on the controller's
own replies wherever a capture exists, the simulator answers with the
same bytes, and a reply that rests on a document says so in its file.

```
crates/ap-gto-protocol/tests/fixtures/
├── captured/
│   ├── vcp4-p02-08/
│   │   ├── 2026-12-08-ap1100-uninitialized-serial.replies  # the AP1100 before its upgrade, the pier3 record
│   │   └── 2026-12-08-ap1100-uninitialized-tcp.replies     # the same, over TCP
│   ├── vcp4-p02-17/
│   │   └── 2026-11-27-rig2-parked-http.replies
│   └── vcp4-p02-22/
│       ├── 2026-11-29-rig2-power-up-http.replies   # uninitialized, APCC's log before its :PO#
│       ├── 2026-11-29-rig2-still-http.replies      # the same start after :PO# and :RT9#
│       ├── 2026-12-11-ap1100-uninitialized-tcp.replies  # the AP1100 after its upgrade, the A7 record
│       └── 2026-12-11-ap1100-uninitialized-udp.replies  # the same, over UDP
└── documented/
    ├── cmd.replies          # [CMD]'s replies: :CM#, :CMR#, :MS#'s refusal, :SC, the one-character sets
    ├── indi.replies         # replies INDI's source records: Lima's :Gg#, its :SG
    └── power-up.replies     # the uninitialized reads [V2M], FindMounts and INDI give
```

**The file format.** A `.replies` file holds one controller's replies
in one state over one path:

```
# controller: VCP4-P02-17 (GTOCP4, rig2's Mach 1 GTO)
# path: http
# state: parked
# source: docs/validation/2026-11-27-mount-bridge-mach1-gto-rig2/mount-snapshots.txt
@ 2026-11-27T21:40:56-06:00 before APCC, the driver or Remote Server started
:GR#	07:31:35.64#
:GD#	+89*59:58.9#
:GA#	+31*32:50.9#
:GZ#	+00*02:39.0#
:pS#	West#
:GOS#	P99000261P000039#
:GL#	21:40:51.40#
:GC#	11/27/26#
@ 2026-11-27T21:42:14-06:00 after APCC connected to the mount
...
```

- A header of `# key: value` lines: `controller` (its `:V#`), `path`
  (`tcp`, `udp`, `serial`, `http`, or `document` for the documented
  files), `state`, `source` (a `docs/validation/` record or a
  document's key and page), and an optional `note`.
- `state` is one of the states the plan's scenarios name: `parked`,
  `tracking`, `still` (unparked, not tracking), `slewing`, `moving`,
  `uninitialized`. A document that gives replies without a state
  (`cmd.replies`, `indi.replies`) names the state they belong to,
  `tracking` for an initialized, unparked mount's, and says so in its
  `note`.
- `@` opens a snapshot with its time and what preceded it; each line
  under it is the command's bytes, a tab, and the reply's bytes as they
  came off the wire, `\xNN` for a byte outside printable ASCII and `\\`
  for a backslash. An empty reply field is silence. A line feed the
  controller adds over TCP stays in the file (`\x0a`), as the evidence
  for the transport's reply filler; `Exchange::received()` drops line
  feeds at either end of a reply before decoding, as the transport drops
  the one before the next reply's first byte.

**The first fixture** is the G7a record's seven snapshots of rig2's
parked mount, over HTTP, as `mount-snapshots.txt` gives them, the
filtered runs with only the commands they kept. The `:V#` reply there is
the AP V2 driver's decoding of it (`driver-connect.txt`), not a raw
reply, so it is a unit-test literal with that source beside it, not a
fixture line.

**The power-up fixtures** are APCC's reads in its log of its first
start after rig2's firmware upgrade, over HTTP: the uninitialized
controller before APCC's `:PO#`, and the same start after its `:PO#`,
`:RT3#`, `:RT2#` and `:RT9#` as a `still` file. They keep only the
commands of the crate's set; the other replies of APCC's batches are in
the reference. The line feeds APCC's log shows between a batch's replies
stay in them as `\x0a`. Both read `:Rr#` (`0#`, then `-54148#`), which
the test checks decodes to `FormatNotRecorded` and to nothing else:
two integers do not settle the format's units.

**The AP1100's fixtures** are the reads of the
[pier3 record](../validation/2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/README.md):
its VCP4-P02-08, powered up and not initialized, over the controller's
top RS-232 port and over TCP, before the upgrade A7 begins with replaces
that firmware. They keep only the commands of the crate's set; the
record has the rest. They read the date not set as `1/1/0`, the right
ascension `00:00.0` in short format beside a long `+90*00:00`, and a
fourteen-character `:GOS#` that reads parked; the test checks each of
these in both files.

**The AP1100's fixtures on current firmware** are the snapshot of the
[A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md):
its VCP4-P02-22, powered up after the upgrade and not initialized, over
TCP and UDP, the first commands on a new connection. They keep only the
commands of the crate's set; the record has the rest, and its HTTP
replies, whose bodies end in HTTP's own `\r\n`. They read the date not
set as `0/0/0`, the right ascension `00:00.0` in short format beside a
long `+90*00:00`, and a sixteen-character `:GOS#` that reads parked;
the test checks each of these in both files. The record also shows the
same controller's `:GR#` turn long, `00:00:00#`, after a `:U#`, on that
connection, on new TCP connections and over HTTP, as rig2's reads after
APCC's `:U#` in its log.

**What A0, A6 and A7 add.** A0 lands one file per state and path it
captures on rig2 after the firmware upgrade, under
`captured/vcp4-p02-22/`, with every read of the first version; A6 and A7
add the writes' replies. A documented reply that a capture
comes to cover stays in `documented/`, and the test that decodes it
names both.

**Shared with the service.** `tests/fixtures.rs` decodes every reply of
every file with the decoder of its command and checks the header's
claims (a `parked` file's `:GOS#` reads parked, a `tracking` file's
reads tracking, a `still` file's reads unparked and not tracking, an
`uninitialized` file's `:GD#` is the pole, and only an `uninitialized`
file reads a date not set). The `fixtures` feature, off by default, compiles
`src/fixtures.rs`: the format's parser (`fixtures::parse`, giving
`Replies` of `Snapshot`s of `Exchange`s) and the files embedded with
`include_str!` (`fixtures::ALL`, each a `Fixture` with its path and
text), so the service's simulator and BDD steps, enabling it, answer
with exactly the bytes the parsers are tested on. Under Bazel the
feature is a twin library, `ap-gto-protocol_fixtures`, with
`crate_features = ["fixtures"]` and the files as its `compile_data`;
the unit test and `tests/fixtures.rs` build against it. It is not
`testonly`, since the service's simulator behind its `mock` feature
links it.

## Decision rationale (alternatives considered)

- **Classes in the type, not a table beside it.** A `CommandClass`
  looked up from command text would let a new command default to
  nothing; nesting the class enums in `Command` makes the class a
  compile-time fact, and the gates in the service match on it.
- **`ParkEffect::Unknown` over a boolean.** A boolean forces each
  undocumented command to be called safe or unsafe on no evidence; three
  values keep the evidence visible and let the gate refuse the unknown
  without the crate pretending to know.
- **Exact integers over `f64`.** § Sexagesimal fields. The cost is a
  conversion at the ASCOM boundary, which ADR-006's newtypes already
  put there.
- **Strict grammar, tolerant field values.** A reply whose shape is
  wrong is an error (the exchange failed or the stream lost its frame),
  while a status character nobody documented is a reading the service
  should see: the line between `DecodeError` and `Unrecognised`.
- **`:Sh` as `Bytes(1)`, provisionally.** No source records its reply; `:Sr`
  and `:Sd`, its siblings, answer `1`. The alternative, slewing to a
  right ascension computed from `:GS#`, avoids the unknown but brings
  back the timing error the hour-angle command exists to remove on a
  stopped mount ([CP3REV]), small as it is for a park. A6's park
  records the reply before any night depends on it.
- **Pulses within three digits.** The published bound is three digits,
  INDI clamps to it, and INDIGO and the AP V2 driver go to 99.999 s on
  a GTOCP4 with no published wire form; the crate holds the published
  bound and `split` delivers the rest as C6's chain, until A6 shows the
  controller taking more.
- **No `serde`.** The site the driver writes comes from its
  configuration in ASCOM's conventions; nothing in this crate is
  deserialized.
- **Fixtures behind a feature, not copied.** Two copies of rig2's bytes,
  one in the crate's tests and one in the simulator, would let the
  simulator drift from what the parsers are tested on.
