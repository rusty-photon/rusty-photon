//! The simulator's state as `/debug/v1/mock-state` carries it: the patch a
//! scenario seeds or changes, and the view it reads back.
//!
//! A patch names only what it changes. Its fields apply in a fixed order,
//! whatever order the JSON gives them: the controller's settings and knobs,
//! then `initialized`, then `mount`, then the pointing, then another
//! commander's acts, then `power` and `link`. So `{"initialized": false,
//! "mount": "parked"}` is an uninitialized controller parked by Auto-Park,
//! and a declination in the same patch moves the pointing the mount state
//! left.

use serde::{Deserialize, Serialize};

/// What the mount is doing, as the tenet-3 matrix names the states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountSeed {
    /// Parked where it stands, the position stored as a `:KA#` stores it.
    Parked,
    /// Not parked, tracking at the selected rate.
    Tracking,
    /// Not parked, not tracking, nothing moving.
    Still,
    /// A goto in flight, started on another port, tracking on.
    Slewing,
    /// A move with no end of its own, a keypad button held, tracking on.
    Moving,
}

/// The side `:pS#` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    East,
    West,
}

/// A tracking rate the controller selects with `:RTn#`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rate {
    Sidereal,
    Lunar,
    Solar,
    King,
}

/// The guide rate the status's seventh character reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideRate {
    /// 0.25× sidereal.
    Quarter,
    /// 0.5× sidereal.
    Half,
    /// 1.0× sidereal.
    One,
}

/// PEM as the status's tenth character reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pem {
    Off,
    Playback,
    Recording,
    Encoder,
}

/// How a new connection answers the position reads until its first `:U#`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Short,
    Long,
}

/// How `:MS#` answers a target the horizon check and the fixed limits pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GotoAnswer {
    /// `0`, after `goto_reply_delay_ms`.
    Accept,
    /// Nothing at all, as [CMD] says a goto refused for a reason other than
    /// the horizon answers.
    RefuseSilently,
}

/// What an uninitialized controller's right ascension does once its
/// tracking stops, which no source records; the scenarios run both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaWhenStill {
    /// Reads `00:00:00` still, as a parked uninitialized controller does.
    HoldsZero,
    /// Advances with the controller's sidereal time.
    Advances,
}

/// The link between the controller and the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    /// Connections open and answer.
    Up,
    /// Every connection is closed, and opens are refused.
    Dropped,
}

/// The controller's power.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    /// Powered. Turning it on after a cut is a power-up: the controller
    /// comes back uninitialized.
    On,
    /// Cut: the link drops, the mount stops where it is.
    Cut,
}

/// A direction of a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    North,
    South,
    East,
    West,
}

/// A pointing in the controller's frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pointing {
    pub hour_angle_hours: f64,
    pub declination_degrees: f64,
}

/// A change to the simulator's state; every field optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StatePatch {
    /// The `:V#` reply, without its `#`.
    pub firmware: Option<String>,
    pub sidereal_time_hours: Option<f64>,
    pub site_latitude_degrees: Option<f64>,
    /// East positive, as ASCOM has it; the wire's west-positive form is the
    /// protocol crate's conversion.
    pub site_longitude_degrees: Option<f64>,
    pub tracking_rate: Option<Rate>,
    /// A custom rate left in the servo, as APCC's model leaves one.
    pub custom_rate_set: Option<bool>,
    pub guide_rate: Option<GuideRate>,
    pub pem: Option<Pem>,
    /// The servo's Auto-Park: a power cut parks the mount where it stops.
    pub auto_park: Option<bool>,
    /// The controller's horizon check, which refuses a goto below 0°.
    pub horizon_check: Option<bool>,
    /// Moves the meridian the controller takes a goto's pier side from.
    pub meridian_delay_hours: Option<f64>,
    /// The controller's fixed counterweight-up limit, in the mechanical hour
    /// angle: tracking stops inside (limit, 12 − limit).
    pub fixed_limit_hours: Option<f64>,
    pub connections_answer: Option<Format>,
    /// `true` has the controller ignore `:U#`, so a connection that answers
    /// short stays short: no controller on record does, and it is the port
    /// the driver's open refuses.
    pub long_format_ignored: Option<bool>,
    /// The line feed the controller adds after each reply over TCP.
    pub line_feed_after_reply: Option<bool>,
    pub goto_answer: Option<GotoAnswer>,
    /// How long `:MS#`'s `0` takes: past the driver's silence bound it is a
    /// late `0`.
    pub goto_reply_delay_ms: Option<u64>,
    /// How long every reply takes; long enough, and the poll's ticks stop
    /// completing.
    pub reply_delay_ms: Option<u64>,
    /// How fast a goto travels, on the larger of its two axes.
    pub slew_degrees_per_second: Option<f64>,
    pub ra_when_uninitialized_and_still: Option<RaWhenStill>,
    /// The controller answers `1` to the site's writes and keeps its own
    /// site, so a read-back after them finds the site unwritten.
    pub ignore_site_writes: Option<bool>,
    /// The controller answers `:SC` as it does a date it takes and keeps
    /// its date unwritten, so a read-back after it finds `0/0/0`.
    pub ignore_date_writes: Option<bool>,
    /// Every read after the next sync answers a reply that does not
    /// decode, as a noisy line gives one; the link stays up.
    pub garble_reads_after_sync: Option<bool>,
    /// Every read answers a reply that does not decode from now on, as a
    /// noisy line gives one; the link stays up. `false` ends it.
    pub garble_reads: Option<bool>,
    /// The reads named here by their frames (`":GA#"`) answer a reply that
    /// does not decode from now on, as a noisy line gives one, while every
    /// other read answers; the link stays up. An empty list ends it.
    pub garbled_reads: Option<Vec<String>>,
    /// Each goto the controller accepts is carried out and its `:MS#`
    /// answers a reply that does not decode, and so do this many `:GOS#` reads after it, as a late
    /// `0` landing in a status reply gives them; `0` ends it.
    pub garble_after_goto: Option<u32>,
    /// `false` gives the controller a power-up's uninitialized state with
    /// the power left on, its stored park kept; `true` gives an
    /// uninitialized controller back a pointing, the stored park's pose as
    /// `:PO#` restores it, which a position in the same patch then moves.
    /// An uninitialized controller seeded `parked` is Auto-Park's park,
    /// which stores nothing.
    pub initialized: Option<bool>,
    /// `false` leaves the controller's date unwritten, so `:GC#` answers
    /// `0/0/0`, as after a power-up; `true` writes one. Applied after
    /// `initialized`, so either half of the uninitialized signature can be
    /// seeded alone.
    pub date_set: Option<bool>,
    pub mount: Option<MountSeed>,
    pub hour_angle_hours: Option<f64>,
    pub declination_degrees: Option<f64>,
    /// Overrides the side the hour angle implies.
    pub pier_side: Option<Side>,
    /// The park position the controller holds as stored, as a `:KA#` there
    /// would have stored it.
    pub stored_park: Option<Pointing>,
    /// Another commander's goto, on another port of the controller.
    pub commander_goto: Option<Pointing>,
    /// Another commander's target right ascension, which "move and
    /// calibrate commands operate on" ([CMD]).
    pub commander_target_right_ascension_hours: Option<f64>,
    /// A keypad button held: a move with no end of its own.
    pub keypad_move: Option<Direction>,
    /// Another commander's `:KA#`.
    pub commander_park: Option<bool>,
    pub power: Option<Power>,
    pub link: Option<Link>,
}

/// The simulator's state as a scenario reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateView {
    /// The controller knows where it points: not since a power-up without a
    /// `:PO#`, a calibrate or a recalibrate.
    pub initialized: bool,
    pub date_set: bool,
    pub parked: bool,
    pub tracking: Option<Rate>,
    pub motion: MotionView,
    pub hour_angle_hours: f64,
    pub right_ascension_hours: f64,
    pub declination_degrees: f64,
    pub pier_side: Side,
    pub sidereal_time_hours: f64,
    pub site_latitude_degrees: f64,
    pub site_longitude_degrees: f64,
    pub pem: Pem,
    pub guide_rate: GuideRate,
    pub stored_park: Option<Pointing>,
    pub power: Power,
    pub link: Link,
    /// What `:GOS#` answers now, without its `#`.
    pub status: String,
}

/// What moves the mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionView {
    /// A goto in flight.
    pub slewing: bool,
    /// An axis moving: a goto, or a move with no end of its own.
    pub moving: bool,
    /// A timed move running.
    pub pulse_guiding: bool,
}

/// One frame the simulator received, and what it answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggedFrame {
    /// Milliseconds since the simulator was made.
    pub at_ms: u64,
    /// The connection it came on, numbered from 1 in the order they opened.
    pub connection: u64,
    /// The frame as received, `#` included, a byte outside printable ASCII
    /// written `\xNN`.
    pub frame: String,
    /// The command's mnemonic, for a frame `Command::from_wire` parsed.
    pub command: Option<String>,
    /// Why `Command::from_wire` refused the frame, for one it did not parse.
    pub refused: Option<String>,
    /// The reply, written as `frame` is; empty for a silence.
    pub reply: String,
    /// Where the reply comes from: a capture, a document, or the model.
    pub reply_source: String,
}
