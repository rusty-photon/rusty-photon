//! The controller as a state machine over time: what each command does and
//! what each read answers, given the instant it arrives.
//!
//! Time is the simulator's elapsed time, passed in, so the model is a pure
//! function of its state, the command and the instant, and its tests step
//! the clock by hand. Positions are held as hours and degrees and reach the
//! wire through `ap-gto-protocol`'s types, which format each reply at the
//! precision the connection answers in.
//!
//! What it models, each a fact a commitment of `docs/services/ap-mount.md`
//! rests on:
//!
//! - the park that a quit, a timed move, an open-ended move, a calibrate, a
//!   recalibrate, a park-off and a goto end, and that lasts through a power
//!   cut; the park-off that restores the position the last `:KA#` stored;
//! - the uninitialized state after a power cut, on rig2's captured replies:
//!   the declination at the pole, the right ascension at 0, the date
//!   `0/0/0`, PEM off, the guide rate 1.0×; Auto-Park's park, or blind
//!   tracking without it; the site kept;
//! - the one-way long format per connection;
//! - gotos that take time and end at their target, on the pier side the
//!   target's hour angle selects against the meridian moved by any meridian
//!   delay; a goto refused below the horizon with the horizon check on, or
//!   in silence;
//! - timed moves at the guide rate that a quit does not end, `000` as a move
//!   with no end of its own;
//! - tracking at each rate, a custom rate left set, the fixed
//!   counterweight-up limit, which stops tracking;
//! - another commander: a goto, a target, a keypad move, a park.
//!
//! The watchdog's countdown is not modelled: its commands are not captured,
//! so no command of the set can reach it.

use std::time::Duration;

use ap_gto_protocol::{
    Altitude, Azimuth, CalendarDate, Command, Declination, FromWireError, GuideDirection, Latitude,
    Link as LinkCommand, LocalTime, Longitude, Motion, PemPlayback, Precision, RangeError, Read,
    RightAscension, Setting, SiderealTime, SiteLatitude, SiteLongitude, Stop, Sync, Target,
    Tracking as TrackingCommand,
};

use super::replies::{self, Source};
use super::state::{
    Direction, Format, GotoAnswer, GuideRate, Link, MotionView, MountSeed, Pem, Pointing, Power,
    RaWhenStill, Rate, Side, StatePatch, StateView,
};

/// Sidereal time runs this much faster than the clock.
const SIDEREAL_RATIO: f64 = 1.002_737_909_35;
/// The sidereal rate, in arcseconds of hour angle per second.
const SIDEREAL_ARCSECONDS_PER_SECOND: f64 = 15.041_067;
/// How far above 0° a target must be for the horizon check to pass it: the
/// poses on the horizon, which compute to within rounding of 0°, are
/// refused as the design has it ("Parks 1, 2, 4 and 5 need the
/// controller's horizon check off").
const HORIZON_EPSILON_DEGREES: f64 = 1e-6;
/// rig2's Park 3, as its capture reads it: hour angle −6 h, +89°59′58.9″.
const RIG2_PARK3_DECLINATION: f64 = 89.0 + 59.0 / 60.0 + 58.9 / 3600.0;

/// A reply and its source, and how long the controller takes to give it.
///
/// `delay` holds the line: nothing after the frame is answered until the
/// reply is written. `late` does not: the reply is written that long after
/// the frame while the controller goes on answering the frames that follow,
/// as a goto's `0` that comes after the silence bound does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub reply: Vec<u8>,
    pub source: Source,
    pub delay: Duration,
    pub late: Duration,
}

impl Answer {
    const fn new(reply: Vec<u8>, source: Source) -> Self {
        Self {
            reply,
            source,
            delay: Duration::ZERO,
            late: Duration::ZERO,
        }
    }

    const fn silence(source: Source) -> Self {
        Self::new(Vec::new(), source)
    }
}

/// What a still or tracking mount's position is fixed in.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Anchor {
    /// Tracking: the right ascension holds, the hour angle grows.
    RightAscension(f64),
    /// Still: the hour angle holds, the right ascension falls behind.
    HourAngle(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum GotoTarget {
    RightAscension(f64),
    HourAngle(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Goto {
    from_ha: f64,
    from_dec: f64,
    target: GotoTarget,
    to_dec: f64,
    side: Side,
    start: Duration,
    duration: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PulseRun {
    direction: GuideDirection,
    /// Up to when the mount has been moved for it.
    moved_to: Duration,
    ends: Duration,
    /// The pulse has carried the mount over a pole: the axis turns on the
    /// same way, so the declination changes the other way.
    past_pole: bool,
}

/// The servo's settings a scenario seeds and no command of the set writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Servo {
    /// Auto-Park: a power cut parks the mount where it stops.
    auto_park: bool,
    /// Refuses a goto below 0° altitude.
    horizon_check: bool,
    /// A custom rate left set, as APCC's model leaves one.
    custom_rate_set: bool,
}

/// How the controller's replies reach the wire.
#[derive(Debug, Clone, PartialEq)]
struct Wire {
    connections_answer: Format,
    long_format: LongFormat,
    line_feed: bool,
    goto_answer: GotoAnswer,
    goto_reply_delay: Duration,
    reply_delay: Duration,
    slew_degrees_per_second: f64,
    garble_reads_after_sync: bool,
    garbling: bool,
    /// The frames of the reads that answer a reply that does not decode.
    garbled_reads: Vec<String>,
    garble_after_goto: u32,
    garbled_statuses_left: u32,
}

/// What the controller does with `:U#`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LongFormat {
    /// Has the port answer in long format from then on.
    Honoured,
    /// Changes nothing, so a port that answers short stays short.
    Ignored,
}

/// What the controller does with `:St` and `:Sg`, and with `:SC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SiteWrites {
    /// Keeps the value written.
    Applied,
    /// Answers as it does a value it takes and keeps its own, so a
    /// read-back finds the value unwritten.
    Ignored,
}

/// The controller.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    firmware: String,
    lst_at_zero_hours: f64,
    latitude: f64,
    longitude_east: f64,
    utc_offset_iso_seconds: i32,
    date: Option<CalendarDate>,
    local_time_at_zero_seconds: f64,
    anchor: Anchor,
    declination: f64,
    side: Side,
    parked: bool,
    tracking: Option<Rate>,
    selected_rate: Rate,
    goto: Option<Goto>,
    open_move: Option<Direction>,
    ra_pulse: Option<PulseRun>,
    dec_pulse: Option<PulseRun>,
    target_ra_or_ha: Option<GotoTarget>,
    target_dec: Option<f64>,
    stored_park: Option<Pointing>,
    stored_side: Side,
    /// The controller has not known where it points since a power-up.
    lost: bool,
    ra_when_lost_and_still: RaWhenStill,
    guide_rate: GuideRate,
    pem: Pem,
    servo: Servo,
    meridian_delay_hours: f64,
    fixed_limit_hours: f64,
    limit_reached: bool,
    centering_char: u8,
    slew_char: u8,
    wire: Wire,
    site_writes: SiteWrites,
    date_writes: SiteWrites,
    power: Power,
    link: Link,
}

impl Default for Model {
    /// rig2's mount as its capture reads it: initialized, parked at Park 3,
    /// tracking stopped, guide rate 1.0×, PEM playback.
    fn default() -> Self {
        let park = Pointing {
            hour_angle_hours: -6.0,
            declination_degrees: RIG2_PARK3_DECLINATION,
        };
        Self {
            firmware: replies::DEFAULT_FIRMWARE.to_owned(),
            lst_at_zero_hours: 6.0,
            latitude: 31.0 + 32.0 / 60.0 + 51.0 / 3600.0,
            longitude_east: -(99.0 + 23.0 / 60.0),
            utc_offset_iso_seconds: -6 * 3_600,
            date: CalendarDate::from_ymd(2026, 11, 27).ok(),
            local_time_at_zero_seconds: 21.0 * 3_600.0,
            anchor: Anchor::HourAngle(park.hour_angle_hours),
            declination: park.declination_degrees,
            side: Side::West,
            parked: true,
            tracking: None,
            selected_rate: Rate::Sidereal,
            goto: None,
            open_move: None,
            ra_pulse: None,
            dec_pulse: None,
            target_ra_or_ha: None,
            target_dec: None,
            stored_park: Some(park),
            stored_side: Side::West,
            lost: false,
            ra_when_lost_and_still: RaWhenStill::HoldsZero,
            guide_rate: GuideRate::One,
            pem: Pem::Playback,
            servo: Servo {
                auto_park: true,
                horizon_check: false,
                custom_rate_set: false,
            },
            meridian_delay_hours: 0.0,
            fixed_limit_hours: 2.0,
            limit_reached: false,
            centering_char: b'6',
            slew_char: b'1',
            wire: Wire {
                connections_answer: Format::Short,
                long_format: LongFormat::Honoured,
                line_feed: false,
                goto_answer: GotoAnswer::Accept,
                goto_reply_delay: Duration::ZERO,
                reply_delay: Duration::ZERO,
                slew_degrees_per_second: 3.75,
                garble_reads_after_sync: false,
                garbling: false,
                garbled_reads: Vec::new(),
                garble_after_goto: 0,
                garbled_statuses_left: 0,
            },
            site_writes: SiteWrites::Applied,
            date_writes: SiteWrites::Applied,
            power: Power::On,
            link: Link::Up,
        }
    }
}

/// An hour angle folded into [−12, +12).
fn fold12(hours: f64) -> f64 {
    (hours + 12.0).rem_euclid(24.0) - 12.0
}

/// A time of day or right ascension folded into [0, 24).
fn fold24(hours: f64) -> f64 {
    hours.rem_euclid(24.0)
}

const fn seconds(d: Duration) -> f64 {
    d.as_secs_f64()
}

/// The side the controller takes for a target at `hour_angle`, the meridian
/// moved by `delay`: `West` east of the meridian, `East` west of it.
fn side_for(hour_angle: f64, delay: f64) -> Side {
    if fold12(hour_angle - delay) < 0.0 {
        Side::West
    } else {
        Side::East
    }
}

/// The mechanical hour angle: the hour angle on the `West` side, that plus
/// 12 h on the other, folded into [−12, +12); 0 is the counterweight shaft
/// level, +6 h straight up.
fn mechanical(hour_angle: f64, side: Side) -> f64 {
    match side {
        Side::West => fold12(hour_angle),
        Side::East => fold12(hour_angle + 12.0),
    }
}

const fn guide_multiplier(rate: GuideRate) -> f64 {
    match rate {
        GuideRate::Quarter => 0.25,
        GuideRate::Half => 0.5,
        GuideRate::One => 1.0,
    }
}

impl Model {
    /// The connection format a new connection starts in.
    #[must_use]
    pub const fn connections_answer(&self) -> Format {
        self.wire.connections_answer
    }

    /// Whether each reply is followed by a line feed, as over TCP.
    #[must_use]
    pub const fn line_feed(&self) -> bool {
        self.wire.line_feed
    }

    #[must_use]
    pub const fn link(&self) -> Link {
        self.link
    }

    #[must_use]
    pub const fn power(&self) -> Power {
        self.power
    }

    fn lst(&self, now: Duration) -> f64 {
        fold24(self.lst_at_zero_hours + seconds(now) * SIDEREAL_RATIO / 3_600.0)
    }

    fn goto_end_ha(&self, goto: &Goto) -> f64 {
        match goto.target {
            GotoTarget::HourAngle(ha) => ha,
            GotoTarget::RightAscension(ra) => {
                fold12(self.lst(goto.start.saturating_add(goto.duration)) - ra)
            }
        }
    }

    fn goto_fraction(goto: &Goto, now: Duration) -> f64 {
        let total = seconds(goto.duration);
        if total <= 0.0 {
            return 1.0;
        }
        (seconds(now.saturating_sub(goto.start)) / total).clamp(0.0, 1.0)
    }

    fn hour_angle(&self, now: Duration) -> f64 {
        if let Some(goto) = &self.goto {
            let end = self.goto_end_ha(goto);
            let f = Self::goto_fraction(goto, now);
            return fold12(fold12(end - goto.from_ha).mul_add(f, goto.from_ha));
        }
        match self.anchor {
            Anchor::HourAngle(ha) => fold12(ha),
            Anchor::RightAscension(ra) => fold12(self.lst(now) - ra),
        }
    }

    fn declination_now(&self, now: Duration) -> f64 {
        self.goto.as_ref().map_or(self.declination, |goto| {
            let f = Self::goto_fraction(goto, now);
            (goto.to_dec - goto.from_dec).mul_add(f, goto.from_dec)
        })
    }

    fn right_ascension(&self, now: Duration) -> f64 {
        fold24(self.lst(now) - self.hour_angle(now))
    }

    /// Fixes the position in what the tracking state holds still.
    fn re_anchor(&mut self, now: Duration) {
        let ha = self.hour_angle(now);
        self.anchor = if self.tracking.is_some() && !self.parked {
            Anchor::RightAscension(fold24(self.lst(now) - ha))
        } else {
            Anchor::HourAngle(ha)
        };
    }

    fn altitude_of(&self, hour_angle: f64, declination: f64) -> f64 {
        let (phi, dec, h) = (
            self.latitude.to_radians(),
            declination.to_radians(),
            (hour_angle * 15.0).to_radians(),
        );
        phi.sin()
            .mul_add(dec.sin(), phi.cos() * dec.cos() * h.cos())
            .clamp(-1.0, 1.0)
            .asin()
            .to_degrees()
    }

    fn azimuth_of(&self, hour_angle: f64, declination: f64) -> f64 {
        let (phi, dec, h) = (
            self.latitude.to_radians(),
            declination.to_radians(),
            (hour_angle * 15.0).to_radians(),
        );
        let y = -h.sin() * dec.cos();
        let x = dec
            .sin()
            .mul_add(phi.cos(), -(dec.cos() * phi.sin() * h.cos()));
        y.atan2(x).to_degrees().rem_euclid(360.0)
    }

    /// Runs the model forward to `now`: a goto that has arrived ends, a
    /// timed move has moved the mount for as long as it has run, a tracking
    /// mount past the fixed limit stops. A goto ends at the instant it
    /// arrives, however long before `now` that was, so a tracking mount has
    /// tracked since.
    pub fn advance(&mut self, now: Duration) {
        if let Some(goto) = self.goto {
            let arrived = goto.start.saturating_add(goto.duration);
            if now >= arrived {
                let ha = self.goto_end_ha(&goto);
                self.goto = None;
                self.declination = goto.to_dec;
                self.side = goto.side;
                self.anchor = Anchor::HourAngle(ha);
                self.re_anchor(arrived);
            }
        }
        self.ra_pulse = self.ra_pulse.and_then(|pulse| self.run_pulse(now, pulse));
        self.dec_pulse = self.dec_pulse.and_then(|pulse| self.run_pulse(now, pulse));
        // The fixed limit is held against the hour angle the controller
        // believes in. An uninitialized controller believes it points at the
        // pole from right ascension 0, an hour angle that is the sidereal
        // time and says nothing of where the mount is; what its limit does
        // then is not on record, and the model leaves its blind tracking
        // running, as a controller without Auto-Park "may begin tracking
        // when next powered up" ([PARK]).
        if self.tracking.is_some() && !self.parked && self.goto.is_none() && !self.lost {
            let mech = mechanical(self.hour_angle(now), self.side);
            if mech > self.fixed_limit_hours && mech < 12.0 - self.fixed_limit_hours {
                self.tracking = None;
                self.limit_reached = true;
                self.re_anchor(now);
            }
        }
    }

    /// Moves the mount at the guide rate for as much of `pulse` as has run
    /// by `now` since it was last moved for it: what is left of the pulse,
    /// or `None` once it has run out.
    fn run_pulse(&mut self, now: Duration, mut pulse: PulseRun) -> Option<PulseRun> {
        let ran = now.min(pulse.ends).saturating_sub(pulse.moved_to);
        let arcseconds =
            guide_multiplier(self.guide_rate) * SIDEREAL_ARCSECONDS_PER_SECOND * seconds(ran);
        match pulse.direction {
            GuideDirection::North | GuideDirection::South => {
                let degrees = arcseconds / 3_600.0;
                let northward = (pulse.direction == GuideDirection::North) != pulse.past_pole;
                let shift = if northward { degrees } else { -degrees };
                if self.move_declination(self.declination + shift) {
                    pulse.past_pole = !pulse.past_pole;
                }
            }
            GuideDirection::East | GuideDirection::West => {
                let hours = arcseconds / 15.0 / 3_600.0;
                let shift = if pulse.direction == GuideDirection::West {
                    hours
                } else {
                    -hours
                };
                self.anchor = match self.anchor {
                    Anchor::HourAngle(ha) => Anchor::HourAngle(fold12(ha + shift)),
                    Anchor::RightAscension(ra) => Anchor::RightAscension(fold24(ra - shift)),
                };
            }
        }
        pulse.moved_to = pulse.moved_to.max(now);
        (now < pulse.ends).then_some(pulse)
    }

    /// Moves the declination axis to `dec`, carrying the mount over a pole
    /// it passes: the declination folds back from it, and the hour angle
    /// and the side flip, as the axis turning on through the pole does.
    /// Says whether it passed one.
    fn move_declination(&mut self, dec: f64) -> bool {
        let folded = if dec > 90.0 {
            Some(180.0 - dec)
        } else if dec < -90.0 {
            Some(-180.0 - dec)
        } else {
            None
        };
        let Some(folded) = folded else {
            self.declination = dec;
            return false;
        };
        self.declination = folded;
        self.side = match self.side {
            Side::East => Side::West,
            Side::West => Side::East,
        };
        self.anchor = match self.anchor {
            Anchor::HourAngle(ha) => Anchor::HourAngle(fold12(ha + 12.0)),
            Anchor::RightAscension(ra) => Anchor::RightAscension(fold24(ra + 12.0)),
        };
        true
    }

    /// Ends a park, as "a move, quit, calibrate, or park-off command" does
    /// ([CMD]).
    fn end_park(&mut self, now: Duration) {
        if self.parked {
            self.parked = false;
            self.re_anchor(now);
        }
    }

    fn start_tracking(&mut self, now: Duration, rate: Rate) {
        let ha = self.hour_angle(now);
        self.tracking = Some(rate);
        self.anchor = Anchor::RightAscension(fold24(self.lst(now) - ha));
    }

    fn stop_tracking(&mut self, now: Duration) {
        let ha = self.hour_angle(now);
        self.tracking = None;
        self.anchor = Anchor::HourAngle(ha);
    }

    /// Freezes a goto in flight where it has reached.
    fn stop_goto(&mut self, now: Duration) {
        if self.goto.is_some() {
            let ha = self.hour_angle(now);
            self.declination = self.declination_now(now);
            self.goto = None;
            self.anchor = Anchor::HourAngle(ha);
            self.re_anchor(now);
        }
    }

    fn start_goto(&mut self, now: Duration, target: GotoTarget, to_dec: f64) {
        let from_ha = self.hour_angle(now);
        let from_dec = self.declination_now(now);
        let to_ha_now = match target {
            GotoTarget::HourAngle(ha) => ha,
            GotoTarget::RightAscension(ra) => fold12(self.lst(now) - ra),
        };
        let travel = (fold12(to_ha_now - from_ha).abs() * 15.0).max((to_dec - from_dec).abs());
        let duration = Duration::try_from_secs_f64(travel / self.wire.slew_degrees_per_second)
            .unwrap_or(Duration::ZERO);
        self.goto = Some(Goto {
            from_ha,
            from_dec,
            target,
            to_dec,
            side: side_for(to_ha_now, self.meridian_delay_hours),
            start: now,
            duration,
        });
        self.open_move = None;
        self.parked = false;
    }

    /// Parks where the mount stands, as `:KA#` does, storing the position
    /// as the park a later `:PO#` restores.
    fn park_here(&mut self, now: Duration) {
        self.park_in_place(now);
        let ha = self.hour_angle(now);
        self.stored_park = Some(Pointing {
            hour_angle_hours: ha,
            declination_degrees: self.declination,
        });
        self.stored_side = self.side;
    }

    /// Parks where the mount stands and stores nothing: Auto-Park's park,
    /// which keeps the stored park the last `:KA#` left.
    fn park_in_place(&mut self, now: Duration) {
        self.stop_goto(now);
        self.open_move = None;
        self.ra_pulse = None;
        self.dec_pulse = None;
        self.tracking = None;
        self.parked = true;
        let ha = self.hour_angle(now);
        self.anchor = Anchor::HourAngle(ha);
    }

    /// Gives a controller that lost its pointing the stored park's pose, as
    /// `:PO#` restores it.
    const fn restore_stored_park(&mut self) {
        if let Some(park) = self.stored_park {
            self.declination = park.declination_degrees;
            self.side = self.stored_side;
            self.anchor = Anchor::HourAngle(park.hour_angle_hours);
        }
        self.lost = false;
    }

    fn lose_pointing(&mut self, now: Duration) {
        self.lost = true;
        self.date = None;
        self.declination = 90.0;
        self.side = Side::West;
        self.goto = None;
        self.ra_pulse = None;
        self.dec_pulse = None;
        self.open_move = None;
        self.anchor = Anchor::HourAngle(fold12(self.lst(now)));
        if self.tracking.is_some() {
            self.anchor = Anchor::RightAscension(0.0);
        }
    }

    /// A power-up after a cut: rig2's capture's state, parked where a
    /// `:KA#` left it or Auto-Park parks it, tracking blindly otherwise.
    fn power_up(&mut self, now: Duration) {
        self.power = Power::On;
        if !self.parked && self.servo.auto_park {
            self.parked = true;
        }
        self.tracking = if self.parked {
            None
        } else {
            Some(Rate::Sidereal)
        };
        self.selected_rate = Rate::Sidereal;
        self.lose_pointing(now);
        self.pem = Pem::Off;
        self.guide_rate = GuideRate::One;
        self.slew_char = b'2';
        self.centering_char = b'7';
        self.servo.custom_rate_set = false;
        self.meridian_delay_hours = 0.0;
        self.servo.horizon_check = false;
        self.limit_reached = false;
        self.local_time_at_zero_seconds = -seconds(now);
    }

    fn cut_power(&mut self, now: Duration) {
        self.stop_goto(now);
        self.open_move = None;
        self.ra_pulse = None;
        self.dec_pulse = None;
        self.power = Power::Cut;
        self.link = Link::Dropped;
        let ha = self.hour_angle(now);
        self.anchor = Anchor::HourAngle(ha);
    }

    fn set_pointing(&mut self, now: Duration, ha: f64, dec: f64) {
        self.goto = None;
        self.declination = dec.clamp(-90.0, 90.0);
        self.side = side_for(ha, self.meridian_delay_hours);
        self.anchor = Anchor::HourAngle(fold12(ha));
        self.re_anchor(now);
    }

    /// Applies a patch, in the order [`StatePatch`] documents.
    pub fn apply(&mut self, now: Duration, patch: &StatePatch) {
        self.advance(now);
        self.apply_settings(now, patch);
        self.apply_knobs(patch);
        self.apply_pointing(now, patch);
        self.apply_acts(now, patch);
    }

    fn apply_settings(&mut self, now: Duration, patch: &StatePatch) {
        if let Some(firmware) = &patch.firmware {
            firmware.clone_into(&mut self.firmware);
        }
        if let Some(lst) = patch.sidereal_time_hours {
            let ha = self.hour_angle(now);
            self.lst_at_zero_hours = fold24(lst - seconds(now) * SIDEREAL_RATIO / 3_600.0);
            if matches!(self.anchor, Anchor::RightAscension(_)) {
                self.anchor = Anchor::HourAngle(ha);
                self.re_anchor(now);
            }
        }
        if let Some(lat) = patch.site_latitude_degrees {
            self.latitude = lat.clamp(-90.0, 90.0);
        }
        if let Some(lon) = patch.site_longitude_degrees {
            self.longitude_east = lon;
        }
        if let Some(rate) = patch.tracking_rate {
            self.selected_rate = rate;
            if self.tracking.is_some() {
                self.tracking = Some(rate);
            }
        }
        if let Some(v) = patch.custom_rate_set {
            self.servo.custom_rate_set = v;
        }
        if let Some(v) = patch.guide_rate {
            self.guide_rate = v;
        }
        if let Some(v) = patch.pem {
            self.pem = v;
        }
        if let Some(v) = patch.auto_park {
            self.servo.auto_park = v;
        }
        if let Some(v) = patch.horizon_check {
            self.servo.horizon_check = v;
        }
    }

    fn apply_knobs(&mut self, patch: &StatePatch) {
        if let Some(v) = patch.meridian_delay_hours {
            self.meridian_delay_hours = fold12(v);
        }
        if let Some(v) = patch.fixed_limit_hours {
            self.fixed_limit_hours = v;
        }
        if let Some(v) = patch.connections_answer {
            self.wire.connections_answer = v;
        }
        if let Some(v) = patch.long_format_ignored {
            self.wire.long_format = if v {
                LongFormat::Ignored
            } else {
                LongFormat::Honoured
            };
        }
        if let Some(v) = patch.line_feed_after_reply {
            self.wire.line_feed = v;
        }
        if let Some(v) = patch.goto_answer {
            self.wire.goto_answer = v;
        }
        if let Some(ms) = patch.goto_reply_delay_ms {
            self.wire.goto_reply_delay = Duration::from_millis(ms);
        }
        if let Some(ms) = patch.reply_delay_ms {
            self.wire.reply_delay = Duration::from_millis(ms);
        }
        if let Some(v) = patch.slew_degrees_per_second {
            if v > 0.0 {
                self.wire.slew_degrees_per_second = v;
            }
        }
        if let Some(v) = patch.garble_reads_after_sync {
            self.wire.garble_reads_after_sync = v;
            self.wire.garbling = false;
        }
        if let Some(v) = patch.garble_reads {
            self.wire.garbling = v;
        }
        if let Some(reads) = &patch.garbled_reads {
            self.wire.garbled_reads.clone_from(reads);
        }
        if let Some(n) = patch.garble_after_goto {
            self.wire.garble_after_goto = n;
            self.wire.garbled_statuses_left = 0;
        }
        if let Some(v) = patch.ignore_site_writes {
            self.site_writes = if v {
                SiteWrites::Ignored
            } else {
                SiteWrites::Applied
            };
        }
        if let Some(v) = patch.ignore_date_writes {
            self.date_writes = if v {
                SiteWrites::Ignored
            } else {
                SiteWrites::Applied
            };
        }
        if let Some(v) = patch.ra_when_uninitialized_and_still {
            self.ra_when_lost_and_still = v;
        }
    }

    fn apply_pointing(&mut self, now: Duration, patch: &StatePatch) {
        if let Some(initialized) = patch.initialized {
            if initialized {
                if self.lost {
                    self.restore_stored_park();
                }
                if self.date.is_none() {
                    self.date = CalendarDate::from_ymd(2026, 11, 29).ok();
                }
            } else {
                self.lose_pointing(now);
                self.pem = Pem::Off;
            }
        }
        match patch.date_set {
            Some(false) => self.date = None,
            Some(true) if self.date.is_none() => {
                self.date = CalendarDate::from_ymd(2026, 11, 29).ok();
            }
            _ => {}
        }
        if let Some(mount) = patch.mount {
            self.seed_mount(now, mount);
        }
        if patch.hour_angle_hours.is_some() || patch.declination_degrees.is_some() {
            let ha = patch
                .hour_angle_hours
                .unwrap_or_else(|| self.hour_angle(now));
            let dec = patch
                .declination_degrees
                .unwrap_or_else(|| self.declination_now(now));
            self.set_pointing(now, ha, dec);
            if self.parked && !self.lost {
                self.stored_park = Some(Pointing {
                    hour_angle_hours: fold12(ha),
                    declination_degrees: self.declination,
                });
                self.stored_side = self.side;
            }
        }
        if let Some(side) = patch.pier_side {
            self.side = side;
        }
        if let Some(park) = patch.stored_park {
            self.stored_park = Some(park);
            self.stored_side = side_for(park.hour_angle_hours, 0.0);
        }
    }

    fn apply_acts(&mut self, now: Duration, patch: &StatePatch) {
        if let Some(goto) = patch.commander_goto {
            self.start_goto(
                now,
                GotoTarget::HourAngle(fold12(goto.hour_angle_hours)),
                goto.declination_degrees.clamp(-90.0, 90.0),
            );
        }
        if let Some(ra) = patch.commander_target_right_ascension_hours {
            self.target_ra_or_ha = Some(GotoTarget::RightAscension(fold24(ra)));
        }
        if let Some(direction) = patch.keypad_move {
            self.end_park(now);
            self.open_move = Some(direction);
        }
        if patch.commander_park == Some(true) {
            self.park_here(now);
        }
        match patch.power {
            Some(Power::Cut) if self.power == Power::On => self.cut_power(now),
            Some(Power::On) if self.power == Power::Cut => {
                self.power_up(now);
                self.link = Link::Up;
            }
            _ => {}
        }
        if let Some(link) = patch.link {
            if self.power == Power::On || link == Link::Dropped {
                self.link = link;
            }
        }
    }

    fn seed_mount(&mut self, now: Duration, mount: MountSeed) {
        self.stop_goto(now);
        self.open_move = None;
        self.limit_reached = false;
        match mount {
            // An uninitialized controller's park is Auto-Park's, which
            // stores nothing: its stored park stays the last `:KA#`'s.
            MountSeed::Parked if self.lost => self.park_in_place(now),
            MountSeed::Parked => self.park_here(now),
            MountSeed::Still => {
                self.parked = false;
                self.stop_tracking(now);
            }
            MountSeed::Tracking => {
                self.parked = false;
                self.start_tracking(now, self.selected_rate);
            }
            MountSeed::Slewing => {
                self.parked = false;
                self.start_tracking(now, self.selected_rate);
                let ha = self.hour_angle(now);
                let dec = self.declination_now(now);
                let to_dec = if dec > 0.0 { dec - 30.0 } else { dec + 30.0 };
                // Long enough that every scenario sees it in flight.
                let speed = self.wire.slew_degrees_per_second;
                self.wire.slew_degrees_per_second = 30.0 / 120.0;
                self.start_goto(now, GotoTarget::HourAngle(ha), to_dec);
                self.wire.slew_degrees_per_second = speed;
            }
            MountSeed::Moving => {
                self.parked = false;
                self.start_tracking(now, self.selected_rate);
                self.open_move = Some(Direction::East);
            }
        }
    }

    /// True when the seeded firmware is the AP1100's VCP4-P02-08, whose
    /// uninitialized right ascension and unset date the simulator answers.
    fn is_ap1100(&self) -> bool {
        self.firmware == replies::AP1100_FIRMWARE
    }

    const fn reading_precision(long: bool) -> Precision {
        if long {
            Precision::High
        } else {
            Precision::Short
        }
    }

    fn hours_reply(hours: f64, long: bool) -> Vec<u8> {
        let mut out = RightAscension::from_hours(fold24(hours))
            .map_or_default(|r| r.format(Self::reading_precision(long)))
            .into_bytes();
        out.push(b'#');
        out
    }

    /// A declination reply. The short format rounds to the arcminute, so a
    /// declination within 30″ of a pole reads `+90*00` there, as the
    /// command set gives it.
    fn degrees_reply(degrees: f64, precision: Precision) -> Vec<u8> {
        let degrees = if precision == Precision::Short {
            (degrees * 60.0).round() / 60.0
        } else {
            degrees
        };
        let mut out = Declination::from_degrees(degrees.clamp(-90.0, 90.0))
            .map_or_default(|d| d.format(precision))
            .into_bytes();
        out.push(b'#');
        out
    }

    fn with_hash(mut text: String) -> Vec<u8> {
        text.push('#');
        text.into_bytes()
    }

    /// The status string, without its `#`.
    #[must_use]
    pub fn status(&self) -> Vec<u8> {
        if self.lost && self.parked {
            return replies::power_up_status();
        }
        let mut s = replies::initialized_status();
        let chars = [
            if self.parked {
                b'P'
            } else if self.servo.auto_park {
                b'1'
            } else {
                b'0'
            },
            match (self.tracking, self.servo.custom_rate_set) {
                (None, _) => b'9',
                (Some(_), true) => b'C',
                (Some(Rate::Sidereal), false) => b'2',
                (Some(Rate::Lunar), false) => b'0',
                (Some(Rate::Solar), false) => b'1',
                (Some(Rate::King), false) => b'T',
            },
            if self.servo.custom_rate_set {
                b'C'
            } else {
                b'9'
            },
            if self.goto.is_some() { b'S' } else { b'0' },
            match (self.goto.is_some(), self.open_move, self.ra_pulse) {
                (true, _, _) | (_, Some(Direction::East), _) => b'E',
                (_, Some(Direction::West), _) => b'W',
                (_, _, Some(p)) if p.direction == GuideDirection::East => b'E',
                (_, _, Some(_)) => b'W',
                _ => b'0',
            },
            match (self.open_move, self.dec_pulse) {
                (Some(Direction::North), _) => b'N',
                (Some(Direction::South), _) => b'S',
                (_, Some(p)) if p.direction == GuideDirection::North => b'N',
                (_, Some(_)) => b'S',
                _ => b'0',
            },
            match self.guide_rate {
                GuideRate::Quarter => b'0',
                GuideRate::Half => b'1',
                GuideRate::One => b'2',
            },
            self.centering_char,
            self.slew_char,
            match self.pem {
                Pem::Off => b'O',
                Pem::Playback => b'P',
                Pem::Recording => b'R',
                Pem::Encoder => b'E',
            },
            if self.limit_reached { b'W' } else { b'0' },
        ];
        for (slot, c) in s.iter_mut().zip(chars) {
            *slot = c;
        }
        s
    }

    /// The state as a scenario reads it.
    #[must_use]
    pub fn view(&self, now: Duration) -> StateView {
        StateView {
            initialized: !self.lost,
            date_set: self.date.is_some(),
            parked: self.parked,
            tracking: self.tracking,
            motion: MotionView {
                slewing: self.goto.is_some(),
                moving: self.goto.is_some() || self.open_move.is_some(),
                pulse_guiding: self.ra_pulse.is_some() || self.dec_pulse.is_some(),
            },
            hour_angle_hours: self.hour_angle(now),
            right_ascension_hours: self.right_ascension(now),
            declination_degrees: self.declination_now(now),
            pier_side: self.side,
            sidereal_time_hours: self.lst(now),
            site_latitude_degrees: self.latitude,
            site_longitude_degrees: self.longitude_east,
            pem: self.pem,
            guide_rate: self.guide_rate,
            stored_park: self.stored_park,
            power: self.power,
            link: self.link,
            status: String::from_utf8_lossy(&self.status()).into_owned(),
        }
    }

    /// The controller's answer to one frame, received at `now` on a
    /// connection whose format `long` holds.
    pub fn exchange(
        &mut self,
        now: Duration,
        frame: &Result<Command, FromWireError>,
        long: &mut bool,
    ) -> Answer {
        self.advance(now);
        let answer = self.answer(now, frame, long);
        let is_read = matches!(frame, Ok(Command::Read(_)));
        let named = matches!(frame, Ok(command @ Command::Read(_))
            if self.wire.garbled_reads.iter().any(|r| r == command.mnemonic()));
        let counted =
            matches!(frame, Ok(Command::Read(Read::Status))) && self.wire.garbled_statuses_left > 0;
        if counted {
            self.wire.garbled_statuses_left = self.wire.garbled_statuses_left.saturating_sub(1);
        }
        let goto_garbled = self.wire.garble_after_goto > 0
            && matches!(frame, Ok(Command::Motion(Motion::Slew)))
            && answer.reply.first() == Some(&b'0');
        let mut answer = if (self.wire.garbling && is_read) || named || counted || goto_garbled {
            Answer::new(
                b"?#".to_vec(),
                Source::Modelled("a garbled reply, as a noisy line gives one"),
            )
        } else {
            answer
        };
        if goto_garbled {
            self.wire.garbled_statuses_left = self.wire.garble_after_goto;
        }
        if self.wire.garble_reads_after_sync && matches!(frame, Ok(Command::Sync(_))) {
            self.wire.garbling = true;
        }
        if !answer.reply.is_empty() {
            answer.delay = answer.delay.saturating_add(self.wire.reply_delay);
        }
        answer
    }

    fn answer(
        &mut self,
        now: Duration,
        frame: &Result<Command, FromWireError>,
        long: &mut bool,
    ) -> Answer {
        match frame {
            Ok(command) => self.command(now, command, long),
            // [CMD]: "If xxx has a value of zero, motion is continuous and
            // requires a quit command to terminate". The direction is not
            // kept by the error; the move's direction matters to nothing
            // the scenarios check.
            Err(FromWireError::OutOfRange(RangeError::OutOfRange {
                quantity: "pulse duration",
                value,
                ..
            })) if value == "0" => {
                self.end_park(now);
                self.open_move = Some(Direction::East);
                Answer::silence(Source::Documented(
                    "[CMD]: a zero duration is continuous motion",
                ))
            }
            Err(_) => Answer::silence(Source::Modelled(
                "a frame outside the command set is ignored",
            )),
        }
    }

    fn command(&mut self, now: Duration, command: &Command, long: &mut bool) -> Answer {
        let nothing = Source::Documented("[CMD]: this command answers nothing");
        match command {
            Command::Link(LinkCommand::ClearBuffer) | Command::KeepAlive(_) => {
                Answer::silence(nothing)
            }
            Command::Link(LinkCommand::LongFormat) => {
                // [CMD]: "Only the first occurrence of :U# acts upon the
                // port in question".
                if self.wire.long_format == LongFormat::Honoured {
                    *long = true;
                }
                Answer::silence(nothing)
            }
            Command::Read(read) => self.read(now, *read, *long),
            Command::Setting(setting) => self.setting(now, *setting),
            Command::Target(target) => self.target(*target),
            Command::Sync(sync) => self.sync(now, *sync),
            Command::Stop(Stop::Quit) => {
                self.stop_goto(now);
                self.open_move = None;
                if self.parked {
                    self.parked = false;
                    self.start_tracking(now, self.selected_rate);
                }
                Answer::silence(nothing)
            }
            Command::Stop(Stop::TrackingOff) => {
                self.stop_tracking(now);
                Answer::silence(nothing)
            }
            Command::Tracking(rate) => {
                let rate = match rate {
                    TrackingCommand::Sidereal | TrackingCommand::KingOff => Rate::Sidereal,
                    TrackingCommand::Lunar => Rate::Lunar,
                    TrackingCommand::Solar => Rate::Solar,
                    TrackingCommand::King => Rate::King,
                };
                self.selected_rate = rate;
                if !self.parked {
                    self.start_tracking(now, rate);
                }
                Answer::silence(nothing)
            }
            Command::Motion(Motion::Slew) => self.goto(now),
            Command::Motion(Motion::Pulse(pulse)) => {
                self.end_park(now);
                // One in flight on the axis is cut here, what it has moved
                // the mount kept. Whether the controller lengthens it
                // instead is not on record.
                let run = PulseRun {
                    direction: pulse.direction,
                    moved_to: now,
                    ends: now
                        .saturating_add(Duration::from_millis(u64::from(pulse.duration.millis()))),
                    past_pole: false,
                };
                match pulse.direction {
                    GuideDirection::North | GuideDirection::South => self.dec_pulse = Some(run),
                    GuideDirection::East | GuideDirection::West => self.ra_pulse = Some(run),
                }
                Answer::silence(nothing)
            }
            Command::Park => {
                self.park_here(now);
                Answer::silence(nothing)
            }
            Command::Unpark => {
                if self.stored_park.is_some() {
                    self.restore_stored_park();
                }
                self.parked = false;
                self.goto = None;
                self.start_tracking(now, self.selected_rate);
                Answer::silence(nothing)
            }
        }
    }

    fn read(&self, now: Duration, read: Read, long: bool) -> Answer {
        let model = Source::Modelled("the model's value in the captured form");
        let precision = Self::reading_precision(long);
        match read {
            Read::Version => Answer::new(
                Self::with_hash(self.firmware.clone()),
                if self.firmware == replies::DEFAULT_FIRMWARE {
                    Source::Captured(replies::POWER_UP)
                } else if self.is_ap1100() {
                    Source::Captured(replies::AP1100)
                } else {
                    Source::Modelled("a seeded firmware, in the captured form")
                },
            ),
            Read::Status => {
                let mut s = self.status();
                s.push(b'#');
                let source = if self.lost && self.parked {
                    Source::Captured(replies::POWER_UP)
                } else {
                    Source::Modelled("rig2's captured layout, its fields the model's")
                };
                Answer::new(s, source)
            }
            Read::Features => Answer::new(
                b"0#".to_vec(),
                Source::Modelled("a German mount without encoders"),
            ),
            Read::RightAscension => {
                let holds_zero = self.tracking.is_some()
                    || self.parked
                    || self.ra_when_lost_and_still == RaWhenStill::HoldsZero;
                if self.lost && holds_zero {
                    if self.is_ap1100() {
                        Answer::new(
                            replies::ap1100_right_ascension(),
                            Source::Captured(replies::AP1100),
                        )
                    } else if long {
                        Answer::new(
                            replies::power_up_right_ascension(),
                            Source::Captured(replies::POWER_UP),
                        )
                    } else {
                        Answer::new(
                            b"00:00.0#".to_vec(),
                            Source::Documented("FindMounts and INDI's short form"),
                        )
                    }
                } else if self.lost && self.is_ap1100() {
                    Answer::new(
                        Self::hours_reply(self.right_ascension(now), false),
                        Source::Modelled(
                            "the AP1100's short form, its value advancing, which is not on record",
                        ),
                    )
                } else {
                    Answer::new(Self::hours_reply(self.right_ascension(now), long), model)
                }
            }
            Read::Declination => {
                if self.lost {
                    let precision = if long {
                        Precision::Long
                    } else {
                        Precision::Short
                    };
                    let dec = self.declination_now(now);
                    let source = if long && (dec - 90.0).abs() < f64::EPSILON {
                        Source::Captured(replies::POWER_UP)
                    } else {
                        Source::Modelled("an uninitialized reading other than the captured one")
                    };
                    Answer::new(Self::degrees_reply(dec, precision), source)
                } else {
                    Answer::new(
                        Self::degrees_reply(self.declination_now(now), precision),
                        model,
                    )
                }
            }
            _ => self.clock_and_site(now, read, precision),
        }
    }

    fn clock_and_site(&self, now: Duration, read: Read, precision: Precision) -> Answer {
        let model = Source::Modelled("the model's value in the captured form");
        match read {
            Read::Altitude => {
                let alt = self.altitude_of(self.hour_angle(now), self.declination_now(now));
                let text = Declination::from_degrees(alt)
                    .ok()
                    .and_then(|d| Altitude::from_deciarcseconds(d.deciarcseconds()).ok())
                    .map_or_default(|a| a.format(precision));
                Answer::new(Self::with_hash(text), model)
            }
            Read::Azimuth => {
                let az = self.azimuth_of(self.hour_angle(now), self.declination_now(now));
                let text = SiteLongitude::from_east_degrees(fold_east(-az))
                    .ok()
                    .and_then(|l| l.arcseconds().checked_mul(10))
                    .and_then(|das| Azimuth::from_deciarcseconds(das).ok())
                    .map_or_default(|a| a.format(precision));
                Answer::new(Self::with_hash(text), model)
            }
            Read::SiderealTime => {
                let text = RightAscension::from_hours(self.lst(now))
                    .ok()
                    .and_then(|r| SiderealTime::from_centiseconds(r.centiseconds()).ok())
                    .map_or_default(|t| t.format(precision));
                Answer::new(Self::with_hash(text), model)
            }
            Read::LocalTime => {
                let hours = fold24((self.local_time_at_zero_seconds + seconds(now)) / 3_600.0);
                let text = RightAscension::from_hours(hours)
                    .ok()
                    .and_then(|r| LocalTime::from_centiseconds(r.centiseconds()).ok())
                    .map_or_default(|t| t.format(Precision::High));
                Answer::new(Self::with_hash(text), model)
            }
            Read::Date => self.date.map_or_else(
                || {
                    if self.is_ap1100() {
                        Answer::new(replies::ap1100_date(), Source::Captured(replies::AP1100))
                    } else {
                        Answer::new(
                            replies::power_up_date(),
                            Source::Captured(replies::POWER_UP),
                        )
                    }
                },
                |date| Answer::new(Self::with_hash(date.format()), model),
            ),
            Read::Latitude => {
                let text = SiteLatitude::from_degrees(self.latitude)
                    .ok()
                    .and_then(|l| l.arcseconds().checked_mul(10))
                    .and_then(|das| Latitude::from_deciarcseconds(das).ok())
                    .map_or_default(|l| l.format(precision));
                Answer::new(Self::with_hash(text), model)
            }
            Read::Longitude => {
                let text = SiteLongitude::from_east_degrees(fold_east(self.longitude_east))
                    .ok()
                    .and_then(|l| l.arcseconds().checked_mul(10))
                    .and_then(|das| Longitude::from_deciarcseconds(das).ok())
                    .map_or_default(|l| l.format(precision));
                Answer::new(Self::with_hash(text), model)
            }
            Read::UtcOffset => {
                let text =
                    ap_gto_protocol::UtcOffset::from_iso_seconds(self.utc_offset_iso_seconds)
                        .map_or_default(|o| o.format_reading(Precision::High));
                // rig2 answers `06:00:00.00`, the sign left off a positive
                // offset.
                let text = text
                    .strip_prefix('+')
                    .map_or_else(|| text.clone(), str::to_owned);
                // rig2's controller sits at UTC-6, which the wire writes +6 h.
                let source = if self.utc_offset_iso_seconds == -6 * 3_600 {
                    Source::Captured(replies::POWER_UP)
                } else {
                    Source::Modelled("an offset other than the captured one, in its form")
                };
                Answer::new(Self::with_hash(text), source)
            }
            Read::PierSide
            | Read::CustomRaRate
            | Read::CustomDecRate
            | Read::TcpPort
            | Read::UdpPort => Self::side_and_rates(self.side, self.servo.custom_rate_set, read),
            Read::Version
            | Read::Status
            | Read::Features
            | Read::RightAscension
            | Read::Declination => Answer::silence(Source::Modelled("not a clock or site read")),
        }
    }

    fn side_and_rates(side: Side, custom_rate_set: bool, read: Read) -> Answer {
        match read {
            Read::PierSide => match side {
                Side::West => Answer::new(
                    replies::pier_side_west(),
                    Source::Captured(replies::RIG2_PARKED),
                ),
                Side::East => Answer::new(
                    b"East#".to_vec(),
                    Source::Documented("[CP4M] p. 32: the other pointing state"),
                ),
            },
            Read::CustomRaRate | Read::CustomDecRate => {
                if custom_rate_set {
                    Answer::new(replies::custom_rate(), Source::Captured(replies::STILL))
                } else {
                    Answer::new(
                        replies::no_custom_rate(),
                        Source::Captured(replies::POWER_UP),
                    )
                }
            }
            Read::TcpPort | Read::UdpPort => Answer::new(
                b"23#".to_vec(),
                Source::Modelled("the Wi-Fi hotspot's documented port"),
            ),
            _ => Answer::silence(Source::Modelled("not a side or rate read")),
        }
    }

    fn setting(&mut self, now: Duration, setting: Setting) -> Answer {
        let one = || Answer::new(replies::set_accepted(), Source::Documented("[CMD]: 1"));
        match setting {
            Setting::LocalTime(t) => {
                let (h, m, s) = t.hms();
                let secs = f64::from(h).mul_add(3_600.0, f64::from(m).mul_add(60.0, f64::from(s)));
                self.local_time_at_zero_seconds = secs - seconds(now);
                one()
            }
            Setting::Date(d) => {
                if self.date_writes == SiteWrites::Applied {
                    self.date = Some(d);
                }
                Answer::new(
                    replies::date_set(),
                    Source::Documented("[CMD]: 32 spaces and #, twice"),
                )
            }
            Setting::UtcOffset(o) => {
                self.utc_offset_iso_seconds = o.iso_seconds();
                one()
            }
            Setting::Latitude(l) => {
                if self.site_writes == SiteWrites::Applied {
                    self.latitude = l.degrees();
                }
                one()
            }
            Setting::Longitude(l) => {
                if self.site_writes == SiteWrites::Applied {
                    self.longitude_east = l.east_degrees();
                }
                one()
            }
            Setting::PemPlayback(PemPlayback::On) => {
                self.pem = Pem::Playback;
                Answer::silence(Source::Documented("[CMD]: this command answers nothing"))
            }
            Setting::PemPlayback(PemPlayback::Off) => {
                self.pem = Pem::Off;
                Answer::silence(Source::Documented("[CMD]: this command answers nothing"))
            }
        }
    }

    fn target(&mut self, target: Target) -> Answer {
        match target {
            Target::RightAscension(ra) => {
                self.target_ra_or_ha = Some(GotoTarget::RightAscension(ra.hours()));
                Answer::new(replies::set_accepted(), Source::Documented("[CMD]: 1"))
            }
            Target::Declination(dec) => {
                self.target_dec = Some(dec.degrees());
                Answer::new(replies::set_accepted(), Source::Documented("[CMD]: 1"))
            }
            Target::HourAngle(ha) => {
                self.target_ra_or_ha = Some(GotoTarget::HourAngle(fold12(ha.hours())));
                Answer::new(
                    replies::set_accepted(),
                    Source::Modelled("1, on the analogy of :Sr and :Sd"),
                )
            }
        }
    }

    fn sync(&mut self, now: Duration, sync: Sync) -> Answer {
        let matched = Answer::new(
            replies::coordinates_matched(),
            Source::Documented("[CMD]: Coordinates matched"),
        );
        if self.goto.is_some() {
            // [CMD]: ":CMR# ... is ignored if slewing is in progress"; what
            // it answers then is not on record.
            return Answer::new(
                replies::coordinates_matched(),
                Source::Modelled("the match text, the sync ignored while slewing"),
            );
        }
        let (Some(target), Some(dec)) = (self.target_ra_or_ha, self.target_dec) else {
            return Answer::new(
                replies::coordinates_matched(),
                Source::Modelled("the match text, no target to sync to"),
            );
        };
        let ha = match target {
            GotoTarget::HourAngle(ha) => ha,
            GotoTarget::RightAscension(ra) => fold12(self.lst(now) - ra),
        };
        let side = self.side;
        self.parked = false;
        self.lost = false;
        self.set_pointing(now, ha, dec);
        if sync == Sync::Recalibrate {
            // `:CMR#` "assumes that the pier side has not changed".
            self.side = side;
        }
        matched
    }

    fn goto(&mut self, now: Duration) -> Answer {
        let (Some(target), Some(dec)) = (self.target_ra_or_ha, self.target_dec) else {
            return Answer::silence(Source::Modelled("a goto with no target answers nothing"));
        };
        let to_ha = match target {
            GotoTarget::HourAngle(ha) => ha,
            GotoTarget::RightAscension(ra) => fold12(self.lst(now) - ra),
        };
        if self.servo.horizon_check && self.altitude_of(to_ha, dec) < HORIZON_EPSILON_DEGREES {
            return Answer::new(
                replies::goto_below_horizon(),
                Source::Documented("[CMD]: refused below the horizon"),
            );
        }
        let side = side_for(to_ha, self.meridian_delay_hours);
        let mech = mechanical(to_ha, side);
        if mech > self.fixed_limit_hours && mech < 12.0 - self.fixed_limit_hours {
            return Answer::silence(Source::Documented(
                "[CMD]: a goto refused for any other reason answers nothing; [FW] P01-06's fixed limits",
            ));
        }
        if self.wire.goto_answer == GotoAnswer::RefuseSilently {
            return Answer::silence(Source::Documented(
                "[CMD]: a goto refused for any other reason answers nothing",
            ));
        }
        self.start_goto(now, target, dec);
        Answer {
            reply: replies::goto_accepted(),
            source: Source::Documented("[CMD]: 0, accepted"),
            delay: Duration::ZERO,
            late: self.wire.goto_reply_delay,
        }
    }
}

/// An east longitude folded into [−180, +180], which
/// `SiteLongitude::from_east_degrees` takes.
fn fold_east(degrees: f64) -> f64 {
    (degrees + 180.0).rem_euclid(360.0) - 180.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: Duration = Duration::ZERO;

    fn send(model: &mut Model, now: Duration, frame: &[u8], long: &mut bool) -> Answer {
        model.exchange(now, &Command::from_wire(frame), long)
    }

    fn reply(model: &mut Model, now: Duration, frame: &[u8], long: &mut bool) -> String {
        String::from_utf8(send(model, now, frame, long).reply).unwrap()
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn test_default_status_is_rig2s_capture() {
        let model = Model::default();
        assert_eq!(model.status(), b"P99000261P000039");
    }

    #[test]
    fn test_default_reads_rig2s_park3() {
        let mut m = Model::default();
        let mut long = true;
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+89*59:58.9#");
        assert_eq!(reply(&mut m, T0, b":pS#", &mut long), "West#");
        assert_eq!(reply(&mut m, T0, b":V#", &mut long), "VCP4-P02-22#");
    }

    #[test]
    fn test_connection_answers_short_until_u() {
        let mut m = Model::default();
        let mut long = false;
        // Park 3's +89°59′58.9″ rounds to the pole in short format.
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+90*00#");
        assert_eq!(reply(&mut m, T0, b":U#", &mut long), "");
        assert!(long);
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+89*59:58.9#");
    }

    #[test]
    fn test_second_u_keeps_long() {
        let mut m = Model::default();
        let mut long = false;
        send(&mut m, T0, b":U#", &mut long);
        send(&mut m, T0, b":U#", &mut long);
        assert!(long);
    }

    #[test]
    fn test_quit_ends_park_and_tracks() {
        let mut m = Model::default();
        let mut long = true;
        send(&mut m, T0, b":Q#", &mut long);
        let view = m.view(T0);
        assert!(!view.parked);
        assert_eq!(view.tracking, Some(Rate::Sidereal));
        assert_eq!(&m.status()[..2], b"12");
    }

    #[test]
    fn test_tracking_off_keeps_park() {
        let mut m = Model::default();
        let mut long = true;
        send(&mut m, T0, b":RT9#", &mut long);
        assert!(m.view(T0).parked);
    }

    #[test]
    fn test_ka_parks_and_stores_position() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Still),
                hour_angle_hours: Some(2.0),
                declination_degrees: Some(10.0),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":KA#", &mut long);
        let view = m.view(T0);
        assert!(view.parked);
        let park = view.stored_park.unwrap();
        assert!((park.hour_angle_hours - 2.0).abs() < 1e-9);
        assert!((park.declination_degrees - 10.0).abs() < 1e-9);
    }

    #[test]
    fn test_goto_takes_time_and_ends_at_target() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                slew_degrees_per_second: Some(1.0),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":Sh-01:00:00.00#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":Sd+45*00:00.0#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":MS#", &mut long), "0");
        assert_eq!(&m.status()[3..5], b"SE");
        m.advance(secs(10));
        assert!(m.view(secs(10)).motion.slewing);
        m.advance(secs(100));
        let view = m.view(secs(100));
        assert!(!view.motion.slewing);
        assert!((view.declination_degrees - 45.0).abs() < 1e-9);
        assert_eq!(view.pier_side, Side::West);
        assert_eq!(view.tracking, Some(Rate::Sidereal));
    }

    #[test]
    fn test_goto_to_a_right_ascension_ends_there_however_late_it_is_read() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                slew_degrees_per_second: Some(10.0),
                ..StatePatch::default()
            },
        );
        let target = fold24(m.view(T0).sidereal_time_hours + 1.0);
        let (h, rest) = (target.trunc(), target.fract() * 60.0);
        let frame = format!(
            ":Sr{:02}:{:02}:{:05.2}#",
            h,
            rest.trunc(),
            rest.fract() * 60.0
        );
        assert_eq!(reply(&mut m, T0, frame.as_bytes(), &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":Sd+10*00:00.0#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":MS#", &mut long), "0");
        m.advance(secs(100));
        let view = m.view(secs(100));
        assert!(!view.motion.slewing);
        let off_seconds = (view.right_ascension_hours - target) * 3_600.0;
        assert!(off_seconds.abs() < 0.01, "{off_seconds} s from the target");
    }

    #[test]
    fn test_goto_ends_park() {
        let mut m = Model::default();
        let mut long = true;
        send(&mut m, T0, b":Sh-01:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd+45*00:00.0#", &mut long);
        send(&mut m, T0, b":MS#", &mut long);
        assert!(!m.view(T0).parked);
    }

    #[test]
    fn test_goto_side_follows_meridian_delay() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                meridian_delay_hours: Some(-2.0),
                slew_degrees_per_second: Some(1000.0),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Sh-01:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd+45*00:00.0#", &mut long);
        send(&mut m, T0, b":MS#", &mut long);
        m.advance(secs(5));
        assert_eq!(m.view(secs(5)).pier_side, Side::East);
    }

    #[test]
    fn test_goto_refused_below_horizon_with_check_on() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                horizon_check: Some(true),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Sh-06:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd-10*00:00.0#", &mut long);
        let answer = send(&mut m, T0, b":MS#", &mut long);
        assert_eq!(answer.reply, b"1Object is below horizon        #");
        assert!(!m.view(T0).motion.slewing);
    }

    #[test]
    fn test_goto_refused_silently() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                goto_answer: Some(GotoAnswer::RefuseSilently),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Sh-01:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd+45*00:00.0#", &mut long);
        assert_eq!(reply(&mut m, T0, b":MS#", &mut long), "");
        assert!(!m.view(T0).motion.slewing);
    }

    #[test]
    fn test_late_zero_carries_its_delay() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                goto_reply_delay_ms: Some(1_100),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Sh-01:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd+45*00:00.0#", &mut long);
        let answer = send(&mut m, T0, b":MS#", &mut long);
        assert_eq!(answer.reply, b"0");
        assert_eq!(answer.late, Duration::from_millis(1_100));
        assert_eq!(answer.delay, Duration::ZERO);
    }

    #[test]
    fn test_quit_stops_goto_not_pulse() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                declination_degrees: Some(10.0),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Mn500#", &mut long);
        send(&mut m, T0, b":Q#", &mut long);
        assert!(m.view(T0).motion.pulse_guiding);
        m.advance(Duration::from_millis(600));
        let view = m.view(Duration::from_millis(600));
        assert!(!view.motion.pulse_guiding);
        // 1.0x sidereal for 0.5 s: 7.52".
        assert!((view.declination_degrees - (10.0 + 7.520_533_5 / 3_600.0)).abs() < 1e-6);
    }

    /// The mount tracking at declination 10°.
    fn tracking_at_ten_degrees() -> Model {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                declination_degrees: Some(10.0),
                ..StatePatch::default()
            },
        );
        m
    }

    /// The motion `millis` of a pulse makes at 1.0× sidereal, in arcseconds.
    fn pulsed(millis: f64) -> f64 {
        SIDEREAL_ARCSECONDS_PER_SECOND * millis / 1_000.0
    }

    #[test]
    fn test_pulse_moves_the_declination_as_it_runs() {
        let mut m = tracking_at_ten_degrees();
        let mut long = true;
        send(&mut m, T0, b":Ms800#", &mut long);
        for (at, ran) in [(200, 200.0), (500, 500.0), (800, 800.0), (5_000, 800.0)] {
            let at = Duration::from_millis(at);
            m.advance(at);
            let view = m.view(at);
            let moved = (view.declination_degrees - 10.0) * 3_600.0;
            assert!((moved + pulsed(ran)).abs() < 1e-6, "{at:?}: {moved}");
            assert_eq!(view.motion.pulse_guiding, ran < 800.0, "{at:?}");
        }
    }

    #[test]
    fn test_pulse_moves_the_right_ascension_as_it_runs() {
        let mut m = tracking_at_ten_degrees();
        let mut long = true;
        let from = m.view(T0).right_ascension_hours;
        send(&mut m, T0, b":Me800#", &mut long);
        for (at, ran) in [(200, 200.0), (500, 500.0), (800, 800.0), (5_000, 800.0)] {
            let at = Duration::from_millis(at);
            m.advance(at);
            let moved = (m.view(at).right_ascension_hours - from) * 15.0 * 3_600.0;
            assert!((moved - pulsed(ran)).abs() < 1e-6, "{at:?}: {moved}");
        }
    }

    #[test]
    fn test_second_pulse_on_an_axis_keeps_what_the_first_has_moved() {
        let mut m = tracking_at_ten_degrees();
        let mut long = true;
        send(&mut m, T0, b":Ms833#", &mut long);
        send(&mut m, Duration::from_millis(830), b":Ms833#", &mut long);
        m.advance(secs(5));
        let moved = (m.view(secs(5)).declination_degrees - 10.0) * 3_600.0;
        assert!((moved + pulsed(830.0 + 833.0)).abs() < 1e-6, "{moved}");
    }

    #[test]
    fn test_pulse_ends_park() {
        let mut m = Model::default();
        let mut long = true;
        send(&mut m, T0, b":Me100#", &mut long);
        assert!(!m.view(T0).parked);
    }

    #[test]
    fn test_zero_pulse_is_open_ended_move_a_quit_ends() {
        let mut m = Model::default();
        let mut long = true;
        let answer = send(&mut m, T0, b":Mn000#", &mut long);
        assert!(answer.source.to_string().contains("continuous"));
        assert!(m.view(T0).motion.moving);
        assert!(!m.view(T0).parked);
        m.advance(secs(60));
        assert!(m.view(secs(60)).motion.moving);
        send(&mut m, secs(60), b":Q#", &mut long);
        assert!(!m.view(secs(60)).motion.moving);
    }

    #[test]
    fn test_unknown_frame_answers_nothing() {
        let mut m = Model::default();
        let mut long = true;
        let answer = send(&mut m, T0, b":RG2#", &mut long);
        assert_eq!(answer.reply, b"");
        assert!(answer.source.to_string().starts_with("modelled"));
    }

    #[test]
    fn test_power_cut_with_auto_park_reads_captured_uninitialized() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                ..StatePatch::default()
            },
        );
        m.apply(
            secs(1),
            &StatePatch {
                power: Some(Power::Cut),
                ..StatePatch::default()
            },
        );
        assert_eq!(m.link(), Link::Dropped);
        m.apply(
            secs(2),
            &StatePatch {
                power: Some(Power::On),
                ..StatePatch::default()
            },
        );
        assert_eq!(m.link(), Link::Up);
        assert_eq!(
            reply(&mut m, secs(2), b":GOS#", &mut long),
            "P29000272O000039#"
        );
        assert_eq!(reply(&mut m, secs(2), b":GR#", &mut long), "00:00:00#");
        assert_eq!(reply(&mut m, secs(2), b":GD#", &mut long), "+90*00:00#");
        assert_eq!(reply(&mut m, secs(2), b":GC#", &mut long), "0/0/0#");
        assert_eq!(reply(&mut m, secs(2), b":pS#", &mut long), "West#");
        assert_eq!(reply(&mut m, secs(2), b":Rr#", &mut long), "0#");
    }

    #[test]
    fn test_power_cut_without_auto_park_tracks_blindly() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Still),
                auto_park: Some(false),
                ..StatePatch::default()
            },
        );
        m.apply(
            T0,
            &StatePatch {
                power: Some(Power::Cut),
                ..StatePatch::default()
            },
        );
        m.apply(
            secs(1),
            &StatePatch {
                power: Some(Power::On),
                ..StatePatch::default()
            },
        );
        let view = m.view(secs(1));
        assert!(!view.initialized);
        assert!(!view.parked);
        assert_eq!(view.tracking, Some(Rate::Sidereal));
        assert_eq!(reply(&mut m, secs(30), b":GR#", &mut long), "00:00:00#");
    }

    #[test]
    fn test_blind_tracking_is_not_stopped_by_the_fixed_limit() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                auto_park: Some(false),
                mount: Some(MountSeed::Tracking),
                ..StatePatch::default()
            },
        );
        m.advance(secs(60));
        assert_eq!(m.view(secs(60)).tracking, Some(Rate::Sidereal));
    }

    #[test]
    fn test_ka_park_lasts_through_a_power_cut() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                auto_park: Some(false),
                power: Some(Power::Cut),
                ..StatePatch::default()
            },
        );
        m.apply(
            T0,
            &StatePatch {
                power: Some(Power::On),
                ..StatePatch::default()
            },
        );
        assert!(m.view(T0).parked);
    }

    #[test]
    fn test_ra_when_still_runs_both_ways() {
        for (knob, holds) in [
            (RaWhenStill::HoldsZero, true),
            (RaWhenStill::Advances, false),
        ] {
            let mut m = Model::default();
            let mut long = true;
            m.apply(
                T0,
                &StatePatch {
                    mount: Some(MountSeed::Tracking),
                    initialized: Some(false),
                    ra_when_uninitialized_and_still: Some(knob),
                    ..StatePatch::default()
                },
            );
            send(&mut m, T0, b":RT9#", &mut long);
            let ra = reply(&mut m, secs(600), b":GR#", &mut long);
            assert_eq!(ra == "00:00:00#", holds, "{knob:?}: {ra}");
        }
    }

    #[test]
    fn test_park_off_restores_stored_park_and_tracks() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                power: Some(Power::Cut),
                ..StatePatch::default()
            },
        );
        m.apply(
            T0,
            &StatePatch {
                power: Some(Power::On),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":PO#", &mut long);
        let view = m.view(T0);
        assert!(view.initialized);
        assert!(!view.parked);
        assert_eq!(view.tracking, Some(Rate::Sidereal));
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+89*59:58.9#");
        assert_eq!(&m.status()[..1], b"1");
    }

    #[test]
    fn test_date_written_clears_zero_date() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":GC#", &mut long), "0/0/0#");
        let answer = send(&mut m, T0, b":SC11/29/26#", &mut long);
        assert_eq!(answer.reply.len(), 66);
        assert_eq!(reply(&mut m, T0, b":GC#", &mut long), "11/29/26#");
    }

    #[test]
    fn test_recalibrate_moves_pointing_keeps_side() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                hour_angle_hours: Some(-1.0),
                declination_degrees: Some(20.0),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Sh+01:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd+21*00:00.0#", &mut long);
        assert_eq!(
            reply(&mut m, T0, b":CMR#", &mut long),
            "Coordinates     matched.        #"
        );
        let view = m.view(T0);
        assert!((view.declination_degrees - 21.0).abs() < 1e-9);
        assert_eq!(view.pier_side, Side::West);
    }

    #[test]
    fn test_tracking_stops_at_fixed_limit() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                hour_angle_hours: Some(1.99),
                declination_degrees: Some(20.0),
                pier_side: Some(Side::West),
                fixed_limit_hours: Some(2.0),
                ..StatePatch::default()
            },
        );
        m.advance(secs(120));
        let view = m.view(secs(120));
        assert_eq!(view.tracking, None);
        assert_eq!(view.status.as_bytes()[10], b'W');
    }

    #[test]
    fn test_rate_commands_select_and_track() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Still),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":RT0#", &mut long);
        assert_eq!(m.view(T0).tracking, Some(Rate::Lunar));
        send(&mut m, T0, b":RT8#", &mut long);
        assert_eq!(&m.status()[1..2], b"T");
    }

    #[test]
    fn test_custom_rate_reads() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                custom_rate_set: Some(true),
                ..StatePatch::default()
            },
        );
        assert_eq!(&m.status()[1..3], b"CC");
        assert_eq!(reply(&mut m, T0, b":Rr#", &mut long), "-54148#");
    }

    #[test]
    fn test_commander_park_and_keypad_move() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                keypad_move: Some(Direction::West),
                ..StatePatch::default()
            },
        );
        assert!(!m.view(T0).parked);
        assert_eq!(&m.status()[4..5], b"W");
        m.apply(
            T0,
            &StatePatch {
                commander_park: Some(true),
                ..StatePatch::default()
            },
        );
        assert!(m.view(T0).parked);
        assert!(!m.view(T0).motion.moving);
    }

    #[test]
    fn test_settings_answer_one_and_apply() {
        let mut m = Model::default();
        let mut long = true;
        assert_eq!(reply(&mut m, T0, b":St+40*00:00#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":Sg105*00:00#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":Gt#", &mut long), "+40*00:00.0#");
        assert_eq!(reply(&mut m, T0, b":Gg#", &mut long), "+105*00:00.0#");
        assert_eq!(reply(&mut m, T0, b":SG+07:00:00#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":GG#", &mut long), "07:00:00.00#");
        assert_eq!(reply(&mut m, T0, b":SL21:40:51#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":GL#", &mut long), "21:40:51.00#");
    }

    #[test]
    fn test_pem_playback_commands() {
        let mut m = Model::default();
        let mut long = true;
        send(&mut m, T0, b":p#", &mut long);
        assert_eq!(m.view(T0).pem, Pem::Off);
        send(&mut m, T0, b":pP#", &mut long);
        assert_eq!(m.view(T0).pem, Pem::Playback);
    }

    #[test]
    fn test_east_side_reads_east() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                hour_angle_hours: Some(3.0),
                declination_degrees: Some(20.0),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":pS#", &mut long), "East#");
    }

    #[test]
    fn test_reads_at_each_precision_decode() {
        let mut m = Model::default();
        for long in [false, true] {
            let mut l = long;
            for frame in [
                &b":GR#"[..],
                b":GD#",
                b":GA#",
                b":GZ#",
                b":GS#",
                b":GL#",
                b":GC#",
                b":Gt#",
                b":Gg#",
                b":GG#",
                b":GOS#",
                b":V#",
                b":pS#",
            ] {
                let command = Command::from_wire(frame).unwrap();
                let answer = send(&mut m, T0, frame, &mut l);
                command
                    .decode_reply(ap_gto_protocol::Received::Bytes(&answer.reply))
                    .unwrap_or_else(|e| panic!("{}: {e}", String::from_utf8_lossy(frame)));
            }
        }
    }

    #[test]
    fn test_reply_delay_delays_every_reply_not_silences() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                reply_delay_ms: Some(700),
                ..StatePatch::default()
            },
        );
        assert_eq!(
            send(&mut m, T0, b":GOS#", &mut long).delay,
            Duration::from_millis(700)
        );
        assert_eq!(send(&mut m, T0, b":RT9#", &mut long).delay, Duration::ZERO);
    }

    #[test]
    fn test_date_unset_alone_keeps_pointing() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                date_set: Some(false),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":GC#", &mut long), "0/0/0#");
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+89*59:58.9#");
    }

    #[test]
    fn test_south_pole_signature_with_date_set() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                date_set: Some(true),
                mount: Some(MountSeed::Still),
                declination_degrees: Some(-90.0),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "-90*00:00#");
        assert_ne!(reply(&mut m, T0, b":GC#", &mut long), "0/0/0#");
    }

    fn signature_reads(m: &mut Model) -> bool {
        let mut long = true;
        let dec = send(m, T0, b":GD#", &mut long).reply;
        let date = send(m, T0, b":GC#", &mut long).reply;
        let ap_gto_protocol::Reply::Declination(dec) = Command::from_wire(b":GD#")
            .unwrap()
            .decode_reply(ap_gto_protocol::Received::Bytes(&dec))
            .unwrap()
        else {
            panic!("not a declination");
        };
        let ap_gto_protocol::Reply::Date(date) = Command::from_wire(b":GC#")
            .unwrap()
            .decode_reply(ap_gto_protocol::Received::Bytes(&date))
            .unwrap()
        else {
            panic!("not a date");
        };
        ap_gto_protocol::is_power_up_signature(dec.value, date)
    }

    #[test]
    fn test_uninitialized_replies_decode_and_read_as_the_signature() {
        let mut m = Model::default();
        assert!(!signature_reads(&mut m));
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                ..StatePatch::default()
            },
        );
        assert!(signature_reads(&mut m));
        let mut long = true;
        let ra = send(&mut m, T0, b":GR#", &mut long).reply;
        Command::from_wire(b":GR#")
            .unwrap()
            .decode_reply(ap_gto_protocol::Received::Bytes(&ra))
            .unwrap();
    }

    #[test]
    fn test_ap1100_uninitialized_reads_its_capture() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                firmware: Some(replies::AP1100_FIRMWARE.to_owned()),
                initialized: Some(false),
                mount: Some(MountSeed::Parked),
                ..StatePatch::default()
            },
        );
        let mut long = true;
        assert_eq!(reply(&mut m, T0, b":V#", &mut long), "VCP4-P02-08#");
        assert_eq!(reply(&mut m, T0, b":GR#", &mut long), "00:00.0#");
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+90*00:00#");
        assert_eq!(reply(&mut m, T0, b":GC#", &mut long), "1/1/0#");
        assert!(signature_reads(&mut m));
    }

    #[test]
    fn test_ap1100_uninitialized_advancing_right_ascension_reads_short() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                firmware: Some(replies::AP1100_FIRMWARE.to_owned()),
                initialized: Some(false),
                mount: Some(MountSeed::Still),
                ra_when_uninitialized_and_still: Some(RaWhenStill::Advances),
                ..StatePatch::default()
            },
        );
        let mut long = true;
        let ra = reply(&mut m, secs(600), b":GR#", &mut long);
        assert_ne!(ra, "00:00.0#");
        let ap_gto_protocol::Reply::RightAscension(r) = Command::from_wire(b":GR#")
            .unwrap()
            .decode_reply(ap_gto_protocol::Received::Bytes(ra.as_bytes()))
            .unwrap()
        else {
            panic!("not a right ascension: {ra}");
        };
        assert_eq!(r.precision, Precision::Short, "{ra}");
    }

    #[test]
    fn test_ap1100_date_alone_reads_as_the_signature() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                firmware: Some(replies::AP1100_FIRMWARE.to_owned()),
                date_set: Some(false),
                ..StatePatch::default()
            },
        );
        let mut long = true;
        assert_eq!(reply(&mut m, T0, b":GC#", &mut long), "1/1/0#");
        assert_ne!(reply(&mut m, T0, b":GR#", &mut long), "00:00.0#");
        assert!(signature_reads(&mut m));
    }

    #[test]
    fn test_long_format_ignored_keeps_the_port_short() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                long_format_ignored: Some(true),
                ..StatePatch::default()
            },
        );
        let mut long = false;
        send(&mut m, T0, b":U#", &mut long);
        assert!(!long);
    }

    #[test]
    fn test_either_half_of_the_signature_alone_reads_as_it() {
        let mut date_only = Model::default();
        date_only.apply(
            T0,
            &StatePatch {
                date_set: Some(false),
                ..StatePatch::default()
            },
        );
        assert!(signature_reads(&mut date_only));
        let mut pole_only = Model::default();
        pole_only.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                date_set: Some(true),
                ..StatePatch::default()
            },
        );
        assert!(signature_reads(&mut pole_only));
    }

    #[test]
    fn test_seeded_uninitialized_park_keeps_the_last_ka_park() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                mount: Some(MountSeed::Parked),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+90*00:00#");
        send(&mut m, T0, b":PO#", &mut long);
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+89*59:58.9#");
        assert!(m.view(T0).initialized);
    }

    #[test]
    fn test_initialized_seed_after_uninitialized_has_a_real_pointing() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                mount: Some(MountSeed::Parked),
                ..StatePatch::default()
            },
        );
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(true),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":GD#", &mut long), "+89*59:58.9#");
        assert!(!signature_reads(&mut m));
    }

    #[test]
    fn test_seeded_pointing_of_a_lost_parked_controller_is_not_stored() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                mount: Some(MountSeed::Parked),
                declination_degrees: Some(-90.0),
                ..StatePatch::default()
            },
        );
        let park = m.view(T0).stored_park.unwrap();
        assert!((park.declination_degrees - RIG2_PARK3_DECLINATION).abs() < 1e-9);
    }

    #[test]
    fn test_sources_say_captured_only_for_the_captured_replies() {
        let mut m = Model::default();
        let mut long = true;
        assert!(send(&mut m, T0, b":V#", &mut long)
            .source
            .to_string()
            .starts_with("captured"));
        m.apply(
            T0,
            &StatePatch {
                firmware: Some("VCP5-P02-19".to_owned()),
                initialized: Some(false),
                mount: Some(MountSeed::Still),
                ..StatePatch::default()
            },
        );
        assert!(send(&mut m, T0, b":V#", &mut long)
            .source
            .to_string()
            .starts_with("modelled"));
        assert!(send(&mut m, T0, b":GD#", &mut long)
            .source
            .to_string()
            .starts_with("captured"));
        m.apply(
            T0,
            &StatePatch {
                declination_degrees: Some(-90.0),
                ..StatePatch::default()
            },
        );
        assert!(send(&mut m, T0, b":GD#", &mut long)
            .source
            .to_string()
            .starts_with("modelled"));
    }

    #[test]
    fn test_status_and_offset_sources_follow_the_capture() {
        let mut m = Model::default();
        let mut long = true;
        let modelled = |a: Answer| a.source.to_string().starts_with("modelled");
        assert!(modelled(send(&mut m, T0, b":GOS#", &mut long)));
        assert!(!modelled(send(&mut m, T0, b":GG#", &mut long)));
        send(&mut m, T0, b":SG+07:00:00#", &mut long);
        assert!(modelled(send(&mut m, T0, b":GG#", &mut long)));
        m.apply(
            T0,
            &StatePatch {
                initialized: Some(false),
                ..StatePatch::default()
            },
        );
        assert!(!modelled(send(&mut m, T0, b":GOS#", &mut long)));
    }

    #[test]
    fn test_north_pulse_carries_the_mount_over_the_pole() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Still),
                ..StatePatch::default()
            },
        );
        // From +89°59′58.9″, 999 ms at 1.0× is 15.0″ north: 13.9″ past the
        // pole, never exactly on it.
        send(&mut m, T0, b":Mn999#", &mut long);
        m.advance(secs(2));
        let view = m.view(secs(2));
        let expected = 180.0 - (RIG2_PARK3_DECLINATION + 15.026_026 / 3_600.0);
        assert!(
            (view.declination_degrees - expected).abs() < 1e-6,
            "{view:?}"
        );
        assert_eq!(view.pier_side, Side::East);
        assert!((view.hour_angle_hours - 6.0).abs() < 1e-6, "{view:?}");
        assert!(!signature_reads(&mut m));
    }

    #[test]
    fn test_pulse_goes_on_past_the_pole_however_often_it_is_read() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Still),
                ..StatePatch::default()
            },
        );
        send(&mut m, T0, b":Mn999#", &mut long);
        for ms in (0..1_010).step_by(10) {
            m.advance(Duration::from_millis(ms));
        }
        let view = m.view(secs(2));
        let expected = 180.0 - (RIG2_PARK3_DECLINATION + pulsed(999.0) / 3_600.0);
        assert!(
            (view.declination_degrees - expected).abs() < 1e-6,
            "{view:?}"
        );
        assert_eq!(view.pier_side, Side::East);
    }

    #[test]
    fn test_horizon_check_refuses_a_pose_on_the_horizon() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Tracking),
                horizon_check: Some(true),
                ..StatePatch::default()
            },
        );
        // Park 2: hour angle −6 h, declination 0, altitude 0.
        send(&mut m, T0, b":Sh-06:00:00.00#", &mut long);
        send(&mut m, T0, b":Sd+00*00:00.0#", &mut long);
        assert_eq!(
            reply(&mut m, T0, b":MS#", &mut long),
            "1Object is below horizon        #"
        );
        send(&mut m, T0, b":Sd+01*00:00.0#", &mut long);
        assert_eq!(reply(&mut m, T0, b":MS#", &mut long), "0");
    }

    #[test]
    fn test_ignored_site_writes_answer_one_and_keep_the_site() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                site_latitude_degrees: Some(30.0),
                ignore_site_writes: Some(true),
                ..StatePatch::default()
            },
        );
        assert_eq!(reply(&mut m, T0, b":St+31*32:51#", &mut long), "1");
        assert_eq!(reply(&mut m, T0, b":Gt#", &mut long), "+30*00:00.0#");
    }

    #[test]
    fn test_ignored_date_writes_answer_and_keep_the_date_unset() {
        let mut m = Model::default();
        let mut long = true;
        m.apply(
            T0,
            &StatePatch {
                date_set: Some(false),
                ignore_date_writes: Some(true),
                ..StatePatch::default()
            },
        );
        let answer = send(&mut m, T0, b":SC12/02/26#", &mut long).reply;
        assert_eq!(answer, replies::date_set());
        assert_eq!(reply(&mut m, T0, b":GC#", &mut long), "0/0/0#");
    }

    #[test]
    fn test_meridian_delay_puts_park_4s_goto_on_the_other_side() {
        for (delay, side) in [(0.0, Side::East), (1.0, Side::West)] {
            let mut m = Model::default();
            let mut long = true;
            m.apply(
                T0,
                &StatePatch {
                    mount: Some(MountSeed::Tracking),
                    meridian_delay_hours: Some(delay),
                    slew_degrees_per_second: Some(1_000.0),
                    ..StatePatch::default()
                },
            );
            send(&mut m, T0, b":RT9#", &mut long);
            send(&mut m, T0, b":Sd-58*30:00.0#", &mut long);
            send(&mut m, T0, b":Sh+00:00:00.20#", &mut long);
            assert_eq!(reply(&mut m, T0, b":MS#", &mut long), "0");
            m.advance(secs(5));
            assert_eq!(m.view(secs(5)).pier_side, side, "delay {delay}");
        }
    }

    #[test]
    fn test_view_reports_link_and_power() {
        let m = Model::default();
        let view = m.view(T0);
        assert_eq!(view.link, Link::Up);
        assert_eq!(view.power, Power::On);
        assert!(view.initialized);
        assert!(view.date_set);
    }

    #[test]
    fn test_link_does_not_come_up_unpowered() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                power: Some(Power::Cut),
                ..StatePatch::default()
            },
        );
        m.apply(
            T0,
            &StatePatch {
                link: Some(Link::Up),
                ..StatePatch::default()
            },
        );
        assert_eq!(m.link(), Link::Dropped);
    }

    #[test]
    fn test_seeded_slewing_and_moving() {
        let mut m = Model::default();
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Slewing),
                ..StatePatch::default()
            },
        );
        assert!(m.view(secs(30)).motion.slewing);
        m.apply(
            T0,
            &StatePatch {
                mount: Some(MountSeed::Moving),
                ..StatePatch::default()
            },
        );
        let view = m.view(T0);
        assert!(view.motion.moving && !view.motion.slewing && !view.parked);
    }
}
