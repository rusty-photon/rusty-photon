//! N.I.N.A.'s Astro-Physics park through `CommandString`.
//!
//! The Astro-Physics Tools plugin parks by sending raw controller commands,
//! each a separate `CommandString` call without a terminator: the opening
//! `:Q`, `:RD0.00000`, `:RT9`, `:SM0:00`, `:Sd`, `:Sh`, `:MS`, then the
//! closing `:RT9`, `:Q`, `:Q`, `:KA`; for its Park 0 (the current position)
//! the closing alone. The translation follows that sequence and sends none
//! of it: the opening's `:MS` starts the driver's own `Park` to the pose the
//! held hour angle and declination match, and the closing's `:KA` answers
//! from that park's outcome, or, after a closing with no opening, runs the
//! driver's park in place. Every string outside the sequence, and every
//! string out of its place in it, answers `INVALID_VALUE` with nothing
//! sent, so `CommandString` is no way around the driver's gates. The
//! closing of a park that ended parked is the driver's park in place,
//! which sends nothing to a mount still parked; a park that failed, was
//! aborted or was superseded answers its error, nothing sent. See
//! `docs/services/ap-mount.md` § N.I.N.A.'s Astro-Physics park through
//! `CommandString`.

use std::time::Duration;

use ap_gto_protocol::{Command, Declination, HourAngle, Target};
use tokio::time::Instant;
use tracing::debug;

use super::park::{ParkAsker, ParkServed};
use super::MountDevice;
use crate::config::{NinaParkConfig, ParkPosition};
use crate::error::ApMountError;
use crate::motion::{EndWatch, SlewEnd};
use crate::park::ParkSettings;

/// The poses a translation may park to; Park 0 is the park in place.
const POSITIONS: [ParkPosition; 5] = [
    ParkPosition::Park1,
    ParkPosition::Park2,
    ParkPosition::Park3,
    ParkPosition::Park4,
    ParkPosition::Park5,
];

/// The opening's steps after its `:Q`, in the plugin's order.
const OPENING_RATE: u8 = 1;
const OPENING_TRACKING: u8 = 2;
const OPENING_DELAY: u8 = 3;
const OPENING_DECLINATION: u8 = 4;
const OPENING_HOUR_ANGLE: u8 = 5;
const OPENING_GOTO: u8 = 6;

/// The closing's steps, in the plugin's order: `:RT9`, `:Q`, `:Q`, `:KA`.
const CLOSING_TRACKING: u8 = 0;
const CLOSING_FIRST_QUIT: u8 = 1;
const CLOSING_SECOND_QUIT: u8 = 2;
const CLOSING_PARK: u8 = 3;

/// One string of the plugin's park, recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    /// `:Q`.
    Quit,
    /// `:RD0.00000`, which the protocol crate does not hold.
    ClearRate,
    /// `:RT9`.
    TrackingOff,
    /// `:SM0:00`, which the protocol crate does not hold.
    ClearDelay,
    /// `:Sd` with its declination.
    Declination(Declination),
    /// `:Sh` with its hour angle.
    HourAngle(HourAngle),
    /// `:MS`.
    Goto,
    /// `:KA`.
    Park,
}

/// `command` as a string of the plugin's park, with or without its `#`;
/// `None` for anything else.
fn word(command: &str) -> Option<Word> {
    let bare = command.strip_suffix('#').unwrap_or(command);
    match bare {
        ":Q" => Some(Word::Quit),
        ":RD0.00000" => Some(Word::ClearRate),
        ":RT9" => Some(Word::TrackingOff),
        ":SM0:00" => Some(Word::ClearDelay),
        ":MS" => Some(Word::Goto),
        ":KA" => Some(Word::Park),
        _ if bare.starts_with(":Sd") || bare.starts_with(":Sh") => {
            match Command::from_wire(format!("{bare}#").as_bytes()).ok()? {
                Command::Target(Target::Declination(dec)) => Some(Word::Declination(dec)),
                Command::Target(Target::HourAngle(ha)) => Some(Word::HourAngle(ha)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// How a translated park ended, or the means to learn it.
#[derive(Debug, Clone)]
pub(super) enum Outcome {
    /// Its sequence ended at once: the mount was parked at the pose, or an
    /// uninitialized controller read parked.
    Done,
    /// A park to the pose named is on its way, the translation's own or
    /// one it joined.
    Underway(ParkPosition, EndWatch),
    /// The park failed when it was asked, for the reason given.
    Failed(String),
}

/// What the closing `:KA` of a translated park does.
#[derive(Debug)]
enum Closing {
    /// The park is still on its way: success, nothing sent.
    Underway,
    /// The park ended parked: the driver's park in place, which sends
    /// nothing to a mount still parked and parks one that has moved since.
    ParkInPlace,
    /// The park failed, was aborted or was superseded: its error, nothing
    /// sent, and never a park in place.
    Refuse(ApMountError),
}

impl Outcome {
    /// What the closing `:KA` does with the translated park's outcome.
    fn closing(&self) -> Closing {
        match self {
            Self::Done => Closing::ParkInPlace,
            Self::Underway(position, end) => match end.ended() {
                None => Closing::Underway,
                Some(SlewEnd::Ended) => Closing::ParkInPlace,
                Some(why) => Closing::Refuse(ApMountError::Refused(format!(
                    "N.I.N.A.'s park to {position} did not park: {}; nothing more is sent",
                    why.message()
                ))),
            },
            Self::Failed(why) => Closing::Refuse(ApMountError::Refused(format!(
                "N.I.N.A.'s park failed: {why}; nothing more is sent"
            ))),
        }
    }
}

/// Where a translation stands.
#[derive(Debug, Default)]
pub(super) enum Translation {
    /// None in progress.
    #[default]
    Idle,
    /// An opening, begun at `since` by its `:Q`, `next` its next step.
    Opening {
        since: Instant,
        next: u8,
        declination: Option<Declination>,
        hour_angle: Option<HourAngle>,
    },
    /// A closing, `next` its next step: after an opening, with the
    /// translated park's outcome; with no opening, `None`, Park 0.
    Closing { next: u8, park: Option<Outcome> },
}

/// What a string asks of the device once the translation has taken it.
#[derive(Debug)]
enum Effect {
    /// Answer this; nothing is sent.
    Reply(&'static str),
    /// The opening's `:MS`: park to the pose these match.
    StartPark(Declination, HourAngle),
    /// The closing's `:KA`: answer from the translated park's outcome
    /// ([`Closing`]), or with none, park in place.
    Close(Option<Outcome>),
    /// Answer `INVALID_VALUE`, naming why; nothing is sent.
    Refuse(&'static str),
}

/// The translation after `word` at `now`, and what the device does. An
/// opening that has not reached its `:MS` within `timeout` of its `:Q` is
/// dropped before `word` is taken. A `:Q` outside the closing's quits
/// begins a new opening, dropping what was in progress; a string out of
/// its place drops it.
fn advance(
    state: Translation,
    word: Option<Word>,
    now: Instant,
    timeout: Duration,
) -> (Translation, Effect) {
    let state = match state {
        Translation::Opening { since, .. } if now.duration_since(since) > timeout => {
            debug!("N.I.N.A.'s park opening saw no :MS within {timeout:?}; it is dropped");
            Translation::Idle
        }
        other => other,
    };
    let Some(word) = word else {
        return (
            Translation::Idle,
            Effect::Refuse("it is not part of N.I.N.A.'s Astro-Physics park"),
        );
    };
    let taken = match state {
        Translation::Closing { next, park } => in_closing(next, park, word),
        Translation::Opening {
            since,
            next,
            declination,
            hour_angle,
        } => in_opening(since, next, declination, hour_angle, word),
        Translation::Idle => match word {
            Word::TrackingOff => Some((
                Translation::Closing {
                    next: CLOSING_FIRST_QUIT,
                    park: None,
                },
                Effect::Reply(""),
            )),
            _ => None,
        },
    };
    taken.unwrap_or_else(|| {
        if word == Word::Quit {
            (
                Translation::Opening {
                    since: now,
                    next: OPENING_RATE,
                    declination: None,
                    hour_angle: None,
                },
                Effect::Reply(""),
            )
        } else {
            (
                Translation::Idle,
                Effect::Refuse("it is out of its place in N.I.N.A.'s Astro-Physics park"),
            )
        }
    })
}

/// `word` at the opening's step `next`, or `None` where it is not that
/// step's.
fn in_opening(
    since: Instant,
    next: u8,
    declination: Option<Declination>,
    hour_angle: Option<HourAngle>,
    word: Word,
) -> Option<(Translation, Effect)> {
    let opening = |next, declination, hour_angle| Translation::Opening {
        since,
        next,
        declination,
        hour_angle,
    };
    match (next, word) {
        (OPENING_RATE, Word::ClearRate) => {
            Some((opening(OPENING_TRACKING, None, None), Effect::Reply("1")))
        }
        (OPENING_TRACKING, Word::TrackingOff) => {
            Some((opening(OPENING_DELAY, None, None), Effect::Reply("")))
        }
        (OPENING_DELAY, Word::ClearDelay) => {
            Some((opening(OPENING_DECLINATION, None, None), Effect::Reply("")))
        }
        (OPENING_DECLINATION, Word::Declination(dec)) => Some((
            opening(OPENING_HOUR_ANGLE, Some(dec), None),
            Effect::Reply("1"),
        )),
        (OPENING_HOUR_ANGLE, Word::HourAngle(ha)) => Some((
            opening(OPENING_GOTO, declination, Some(ha)),
            Effect::Reply("1"),
        )),
        (OPENING_GOTO, Word::Goto) => match (declination, hour_angle) {
            (Some(dec), Some(ha)) => Some((Translation::Idle, Effect::StartPark(dec, ha))),
            _ => None,
        },
        _ => None,
    }
}

/// `word` at the closing's step `next`, or `None` where it is not that
/// step's.
fn in_closing(next: u8, park: Option<Outcome>, word: Word) -> Option<(Translation, Effect)> {
    let closing = |next, park| Some((Translation::Closing { next, park }, Effect::Reply("")));
    match (next, word) {
        (CLOSING_TRACKING, Word::TrackingOff) => closing(CLOSING_FIRST_QUIT, park),
        (CLOSING_FIRST_QUIT, Word::Quit) => closing(CLOSING_SECOND_QUIT, park),
        (CLOSING_SECOND_QUIT, Word::Quit) => closing(CLOSING_PARK, park),
        (CLOSING_PARK, Word::Park) => Some((Translation::Idle, Effect::Close(park))),
        _ => None,
    }
}

/// The pose whose hour angle lies within the window of `ha`, compared as
/// the signed values sent and never folded, and whose declination for the
/// configured latitude lies within the window of `dec`.
fn matched_position(
    settings: &ParkSettings,
    windows: &NinaParkConfig,
    dec: Declination,
    ha: HourAngle,
) -> Option<ParkPosition> {
    let ha_window_centiseconds = windows.hour_angle_window_seconds * 100.0;
    POSITIONS.into_iter().find(|&position| {
        settings.pose(position).is_ok_and(|pose| {
            let ha_off = f64::from(ha.centiseconds().abs_diff(pose.hour_angle.centiseconds()));
            let dec_off = (dec.degrees() - pose.declination.degrees()).abs();
            ha_off <= ha_window_centiseconds && dec_off <= windows.declination_window_degrees
        })
    })
}

impl MountDevice {
    /// `CommandString`: one string of N.I.N.A.'s park, translated. The
    /// translation's lock is held for the whole string, the park it starts
    /// included, so strings from several clients are taken one at a time.
    ///
    /// # Errors
    ///
    /// `INVALID_VALUE` for a string outside the plugin's park or out of its
    /// place, and for an `:MS` whose hour angle and declination match no
    /// pose; the park's own refusals for the `:MS` that starts it and the
    /// `:KA` that ends it.
    pub(super) async fn translate_nina_park(&self, command: &str) -> Result<String, ApMountError> {
        let mut translation = self.nina.lock().await;
        let answer = self.take_nina_string(&mut translation, command).await;
        drop(translation);
        answer
    }

    async fn take_nina_string(
        &self,
        translation: &mut Translation,
        command: &str,
    ) -> Result<String, ApMountError> {
        let state = std::mem::take(translation);
        let (next, effect) = advance(
            state,
            word(command),
            Instant::now(),
            self.config.nina_park.opening_timeout,
        );
        *translation = next;
        match effect {
            Effect::Reply(answer) => {
                debug!(command, answer, "N.I.N.A.'s park: answered, nothing sent");
                Ok(answer.to_owned())
            }
            Effect::Refuse(why) => {
                debug!(command, why, "N.I.N.A.'s park: refused, nothing sent");
                Err(ApMountError::InvalidValue(format!(
                    "CommandString {command:?} is refused: {why}; nothing is sent"
                )))
            }
            Effect::StartPark(dec, ha) => {
                let (outcome, answer) = self.start_nina_park(dec, ha).await?;
                *translation = Translation::Closing {
                    next: CLOSING_TRACKING,
                    park: Some(outcome),
                };
                answer
            }
            Effect::Close(Some(outcome)) => match outcome.closing() {
                Closing::Underway => {
                    debug!("N.I.N.A.'s park: the closing :KA finds the park on its way");
                    Ok(String::new())
                }
                Closing::ParkInPlace => {
                    debug!("N.I.N.A.'s park: the park ended parked; the closing parks in place");
                    self.park_in_place().await.map(|_| String::new())
                }
                Closing::Refuse(e) => {
                    debug!("N.I.N.A.'s park: the closing :KA answers the park's error");
                    Err(e)
                }
            },
            Effect::Close(None) => {
                debug!("N.I.N.A.'s park: Park 0, the driver's park in place");
                self.park_in_place().await.map(|_| String::new())
            }
        }
    }

    /// The opening's `:MS`: the driver's park to the pose `dec` and `ha`
    /// match, its outcome and the `:MS`'s answer. No match is
    /// `INVALID_VALUE`, nothing sent, and leaves no translation. A park
    /// whose goto's outcome is unknown answers its error at the `:MS` and
    /// is followed as underway, since its watch goes on.
    async fn start_nina_park(
        &self,
        dec: Declination,
        ha: HourAngle,
    ) -> Result<(Outcome, Result<String, ApMountError>), ApMountError> {
        let Some(position) = matched_position(self.manager.park(), &self.config.nina_park, dec, ha)
        else {
            debug!("N.I.N.A.'s park: no pose matches, nothing sent");
            return Err(ApMountError::InvalidValue(format!(
                "N.I.N.A.'s park: the hour angle {} and declination {} match no park pose \
                 within mount.nina_park's windows; nothing is sent",
                ha.format(ap_gto_protocol::Precision::High),
                dec.format(ap_gto_protocol::Precision::High)
            )));
        };
        debug!(%position, "N.I.N.A.'s park: the driver's park to the matched pose");
        Ok(match self.park_to(position, ParkAsker::Nina).await {
            Ok(ParkServed::Nothing) => (Outcome::Done, Ok("0".to_owned())),
            Ok(ParkServed::Underway(end)) => (Outcome::Underway(position, end), Ok("0".to_owned())),
            // A goto of unknown outcome is watched as an accepted park,
            // its claim kept, so the closing answers how that park ends.
            Err(e @ ApMountError::Unconfirmed(_)) => match self.motion.slot.park_in_flight_end() {
                Some((in_flight, end)) if in_flight == position => {
                    (Outcome::Underway(position, end), Err(e))
                }
                _ => (Outcome::Failed(e.to_string()), Err(e)),
            },
            Err(e) => (Outcome::Failed(e.to_string()), Err(e)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(30);

    fn dec(text: &str) -> Declination {
        let Some(Word::Declination(d)) = word(&format!(":Sd{text}")) else {
            panic!("{text} is not a declination");
        };
        d
    }

    fn ha(text: &str) -> HourAngle {
        let Some(Word::HourAngle(h)) = word(&format!(":Sh{text}")) else {
            panic!("{text} is not an hour angle");
        };
        h
    }

    /// Runs `commands` from no translation at `now`, and answers the last
    /// effect.
    fn run(commands: &[&str], now: Instant) -> (Translation, Effect) {
        let mut state = Translation::Idle;
        let mut last = None;
        for command in commands {
            let (next, effect) = advance(state, word(command), now, TIMEOUT);
            state = next;
            last = Some(effect);
        }
        (state, last.unwrap())
    }

    const OPENING: [&str; 7] = [
        ":Q",
        ":RD0.00000",
        ":RT9",
        ":SM0:00",
        ":Sd+89*59:59.0",
        ":Sh-06:00:00.00",
        ":MS",
    ];

    #[test]
    fn test_word_takes_each_string_with_or_without_its_terminator() {
        assert_eq!(word(":Q"), Some(Word::Quit));
        assert_eq!(word(":Q#"), Some(Word::Quit));
        assert_eq!(word(":RD0.00000"), Some(Word::ClearRate));
        assert_eq!(word(":SM0:00#"), Some(Word::ClearDelay));
        assert_eq!(word(":KA"), Some(Word::Park));
    }

    #[test]
    fn test_word_reads_the_plugins_targets_as_it_writes_them() {
        assert_eq!(dec("+58*30:00").degrees(), 58.5);
        assert_eq!(ha("11:59:59.80").centiseconds(), 4_319_980);
        assert_eq!(ha("+00:00:00.20").centiseconds(), 20);
        assert_eq!(ha("-11:59:59.80").centiseconds(), -4_319_980);
    }

    #[test]
    fn test_word_refuses_everything_outside_the_park() {
        for other in [
            ":PO",
            ":RT2",
            ":Mn500",
            ":SL21:00:00",
            ":GOS",
            ":RD1.00000",
            ":SM1:00",
            ":Q#:PO",
            ":Sr05:00:00",
            "",
            "Q",
        ] {
            assert_eq!(word(other), None, "{other}");
        }
    }

    #[test]
    fn test_advance_opening_answers_as_the_controller_and_starts_the_park() {
        let now = Instant::now();
        let mut state = Translation::Idle;
        let mut answers = Vec::new();
        for command in &OPENING[..6] {
            let (next, effect) = advance(state, word(command), now, TIMEOUT);
            state = next;
            let Effect::Reply(answer) = effect else {
                panic!("{command} answered {effect:?}");
            };
            answers.push(answer);
        }
        assert_eq!(answers, ["", "1", "", "", "1", "1"]);
        let (state, effect) = advance(state, word(":MS"), now, TIMEOUT);
        assert!(matches!(state, Translation::Idle), "{state:?}");
        let Effect::StartPark(d, h) = effect else {
            panic!("{effect:?}");
        };
        assert_eq!((d, h), (dec("+89*59:59.0"), ha("-06:00:00.00")));
    }

    #[test]
    fn test_advance_closing_with_no_opening_is_park_0() {
        let (_, effect) = run(&[":RT9", ":Q", ":Q", ":KA"], Instant::now());
        assert!(matches!(effect, Effect::Close(None)), "{effect:?}");
    }

    #[test]
    fn test_advance_closing_after_an_opening_answers_its_park() {
        let now = Instant::now();
        let state = Translation::Closing {
            next: CLOSING_TRACKING,
            park: Some(Outcome::Done),
        };
        let mut state = state;
        let mut effect = Effect::Reply("");
        for command in [":RT9", ":Q", ":Q", ":KA"] {
            (state, effect) = advance(state, word(command), now, TIMEOUT);
        }
        assert!(
            matches!(effect, Effect::Close(Some(Outcome::Done))),
            "{effect:?}"
        );
    }

    #[test]
    fn test_advance_string_out_of_its_place_drops_the_translation() {
        let (state, effect) = run(&[":Q", ":RD0.00000", ":Sd+89*59:59.0"], Instant::now());
        assert!(matches!(effect, Effect::Refuse(_)), "{effect:?}");
        assert!(matches!(state, Translation::Idle), "{state:?}");
    }

    #[test]
    fn test_advance_goto_without_its_opening_is_refused() {
        let (_, effect) = run(&[":MS"], Instant::now());
        assert!(matches!(effect, Effect::Refuse(_)), "{effect:?}");
    }

    #[test]
    fn test_advance_park_without_its_closing_is_refused() {
        let (_, effect) = run(&[":KA"], Instant::now());
        assert!(matches!(effect, Effect::Refuse(_)), "{effect:?}");
    }

    #[test]
    fn test_advance_string_outside_the_park_drops_the_translation() {
        let (state, effect) = run(&[":Q", ":PO"], Instant::now());
        assert!(matches!(effect, Effect::Refuse(_)), "{effect:?}");
        assert!(matches!(state, Translation::Idle), "{state:?}");
    }

    #[test]
    fn test_advance_quit_begins_a_new_opening() {
        let (state, _) = run(&[":Q", ":RD0.00000", ":RT9", ":Q"], Instant::now());
        assert!(
            matches!(
                state,
                Translation::Opening {
                    next: OPENING_RATE,
                    ..
                }
            ),
            "{state:?}"
        );
    }

    #[test]
    fn test_advance_opening_past_its_timeout_is_dropped() {
        let start = Instant::now();
        let (state, _) = run(&OPENING[..6], start);
        let late = start + TIMEOUT + Duration::from_secs(1);
        let (state, effect) = advance(state, word(":MS"), late, TIMEOUT);
        assert!(matches!(effect, Effect::Refuse(_)), "{effect:?}");
        assert!(matches!(state, Translation::Idle), "{state:?}");
    }

    #[test]
    fn test_advance_opening_keeps_the_time_of_its_quit() {
        let start = Instant::now();
        let mut state = Translation::Idle;
        for (i, command) in OPENING[..6].iter().enumerate() {
            let at = start + Duration::from_secs(u64::try_from(i).unwrap() * 6);
            (state, _) = advance(state, word(command), at, TIMEOUT);
        }
        let (_, effect) = advance(state, word(":MS"), start + Duration::from_secs(31), TIMEOUT);
        assert!(matches!(effect, Effect::Refuse(_)), "{effect:?}");
    }

    fn settings() -> ParkSettings {
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23},
            "mount": {"site": {"latitude_degrees": 31.5, "longitude_degrees": -99.38}}
        }))
        .unwrap();
        ParkSettings::from_config(&config)
    }

    fn matched(d: &str, h: &str) -> Option<ParkPosition> {
        matched_position(&settings(), &NinaParkConfig::default(), dec(d), ha(h))
    }

    #[test]
    fn test_matched_position_finds_each_pose_the_plugin_sends() {
        assert_eq!(
            matched("+58*30:00", "11:59:59.80"),
            Some(ParkPosition::Park1)
        );
        assert_eq!(
            matched("+00*00:00.0", "-06:00:00.00"),
            Some(ParkPosition::Park2)
        );
        assert_eq!(
            matched("+89*59:59.0", "-06:00:00.00"),
            Some(ParkPosition::Park3)
        );
        assert_eq!(
            matched("-58*30:00", "+00:00:00.20"),
            Some(ParkPosition::Park4)
        );
        assert_eq!(
            matched("+58*30:00", "-11:59:59.80"),
            Some(ParkPosition::Park5)
        );
    }

    #[test]
    fn test_matched_position_never_folds_the_hour_angle() {
        assert_eq!(
            matched("+58*30:00", "-11:59:59.80"),
            Some(ParkPosition::Park5)
        );
        assert_eq!(
            matched("+58*30:00", "11:59:59.80"),
            Some(ParkPosition::Park1)
        );
    }

    #[test]
    fn test_matched_position_refuses_outside_the_windows() {
        assert_eq!(matched("+58*30:00", "11:59:57.00"), None);
        assert_eq!(matched("+45*00:00", "-06:00:00.00"), None);
    }

    #[test]
    fn test_outcome_underway_until_it_is_aborted() {
        let slot = crate::motion::Slot::new();
        let claim = slot.claim_park(ParkPosition::Park3).unwrap();
        let outcome = Outcome::Underway(ParkPosition::Park3, claim.end_watch());
        assert!(matches!(outcome.closing(), Closing::Underway));
        slot.end(claim.id(), SlewEnd::Aborted);
        let Closing::Refuse(err) = outcome.closing() else {
            panic!("an aborted park does not refuse");
        };
        assert!(err.to_string().contains("aborted"), "{err}");
    }

    #[test]
    fn test_outcome_ended_parked_parks_in_place() {
        let slot = crate::motion::Slot::new();
        let claim = slot.claim_park(ParkPosition::Park3).unwrap();
        let outcome = Outcome::Underway(ParkPosition::Park3, claim.end_watch());
        slot.end(claim.id(), SlewEnd::Ended);
        assert!(matches!(outcome.closing(), Closing::ParkInPlace));
        assert!(matches!(Outcome::Done.closing(), Closing::ParkInPlace));
    }

    #[test]
    fn test_outcome_superseded_refuses() {
        let slot = crate::motion::Slot::new();
        let claim = slot.claim_park(ParkPosition::Park2).unwrap();
        let outcome = Outcome::Underway(ParkPosition::Park2, claim.end_watch());
        let _park = slot.claim_park(ParkPosition::Park3).unwrap();
        assert!(matches!(outcome.closing(), Closing::Refuse(_)));
    }

    #[test]
    fn test_outcome_failed_refuses() {
        let Closing::Refuse(err) = Outcome::Failed("refused".to_owned()).closing() else {
            panic!("a failed park does not refuse");
        };
        assert!(err.to_string().contains("refused"), "{err}");
    }
}

/// The translation served against the simulator in process.
#[cfg(all(test, feature = "mock"))]
mod served {
    use ascom_alpaca::api::Device;
    use serde_json::json;

    use super::super::test_rig::{rig, Rig};
    use super::*;
    use crate::simulator::state::{GotoAnswer, MountSeed, StatePatch};

    const OPENING: [&str; 4] = [":Q", ":RD0.00000", ":RT9", ":SM0:00"];
    const CLOSING: [&str; 4] = [":RT9", ":Q", ":Q", ":KA"];

    fn tracking() -> StatePatch {
        StatePatch {
            mount: Some(MountSeed::Tracking),
            hour_angle_hours: Some(-2.0),
            declination_degrees: Some(20.0),
            slew_degrees_per_second: Some(30.0),
            ..StatePatch::default()
        }
    }

    fn parked() -> StatePatch {
        StatePatch {
            mount: Some(MountSeed::Parked),
            ..StatePatch::default()
        }
    }

    fn uninitialized_and_still() -> StatePatch {
        StatePatch {
            initialized: Some(false),
            auto_park: Some(false),
            mount: Some(MountSeed::Still),
            ..StatePatch::default()
        }
    }

    /// N.I.N.A.'s opening with `dec` and `ha`: the last answer, the `:MS`'s.
    async fn opening(rig: &Rig, dec: &str, ha: &str) -> Result<String, ApMountError> {
        for command in OPENING {
            let want = if command == ":RD0.00000" { "1" } else { "" };
            assert_eq!(rig.device.translate_nina_park(command).await.unwrap(), want);
        }
        for command in [format!(":Sd{dec}"), format!(":Sh{ha}")] {
            assert_eq!(rig.device.translate_nina_park(&command).await.unwrap(), "1");
        }
        rig.device.translate_nina_park(":MS").await
    }

    /// Waits until no park of the driver's holds the slot.
    async fn until_no_park_in_flight(rig: &Rig) {
        let until = tokio::time::Instant::now() + Duration::from_secs(30);
        while rig.device.motion.slot.park_in_flight().is_some() {
            assert!(tokio::time::Instant::now() < until, "the park did not end");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// N.I.N.A.'s closing: the `:KA`'s answer.
    async fn closing(rig: &Rig) -> Result<String, ApMountError> {
        for command in &CLOSING[..3] {
            assert_eq!(rig.device.translate_nina_park(command).await.unwrap(), "");
        }
        rig.device.translate_nina_park(CLOSING[3]).await
    }

    #[tokio::test]
    async fn test_nina_park_3_becomes_the_drivers_park_to_its_own_pose() {
        let rig = rig(json!({}), &tracking()).await;
        let mark = rig.mark();
        let answer = opening(&rig, "+89*59:59.0", "-06:00:00.00").await.unwrap();
        assert_eq!(answer, "0");
        rig.sent_in_order_since(
            mark,
            &[":RT9#", ":Sd+89*59:00.0#", ":Sh-06:00:00.00#", ":MS#"],
        );
        rig.until_parked().await;
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_opening_sends_nothing_before_its_goto() {
        let rig = rig(json!({}), &tracking()).await;
        let mark = rig.mark();
        for command in OPENING
            .into_iter()
            .chain([":Sd+89*59:59.0", ":Sh-06:00:00.00"])
        {
            rig.device.translate_nina_park(command).await.unwrap();
        }
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_parks_to_the_pose_it_matches() {
        let rig = rig(json!({}), &tracking()).await;
        let mark = rig.mark();
        opening(&rig, "+00*00:00.0", "-06:00:00.00").await.unwrap();
        rig.sent_in_order_since(mark, &[":Sd+00*00:00.0#", ":Sh-06:00:00.00#", ":MS#"]);
        assert_eq!(
            rig.device.motion.slot.park_in_flight(),
            Some(ParkPosition::Park2)
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_goto_matching_no_pose_is_refused_with_nothing_sent() {
        let rig = rig(json!({}), &tracking()).await;
        let mark = rig.mark();
        let err = opening(&rig, "+58*30:00", "11:59:57.00").await.unwrap_err();
        assert!(matches!(err, ApMountError::InvalidValue(_)), "{err}");
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_strings_outside_the_park_send_nothing() {
        let rig = rig(json!({}), &tracking()).await;
        let mark = rig.mark();
        for command in [":PO", ":RT2", ":Mn500", ":SL21:00:00", ":GOS", ":Q#:PO"] {
            let err = rig.device.translate_nina_park(command).await.unwrap_err();
            assert!(
                matches!(err, ApMountError::InvalidValue(_)),
                "{command}: {err}"
            );
        }
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_of_a_parked_mount_sends_nothing() {
        let rig = rig(json!({}), &parked()).await;
        let mark = rig.mark();
        let answer = opening(&rig, "+89*59:59.0", "-06:00:00.00").await.unwrap();
        assert_eq!(answer, "0");
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.sent_only_reads_since(mark);
        assert!(rig.sim.view().parked);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_0_of_a_parked_mount_sends_nothing() {
        let rig = rig(json!({}), &parked()).await;
        let mark = rig.mark();
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_0_parks_in_place() {
        let rig = rig(json!({}), &tracking()).await;
        let mark = rig.mark();
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.sent_in_order_since(mark, &[":RT9#", ":KA#"]);
        assert!(!rig.frames_since(mark).iter().any(|f| f == ":MS#"));
        assert!(rig.sim.view().parked);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_0_of_an_uninitialized_controller_is_refused() {
        let rig = rig(json!({}), &uninitialized_and_still()).await;
        let mark = rig.mark();
        let err = closing(&rig).await.unwrap_err();
        assert!(err.to_string().contains("not initialized"), "{err}");
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_of_an_uninitialized_controller_is_refused() {
        let rig = rig(json!({}), &uninitialized_and_still()).await;
        let mark = rig.mark();
        let err = opening(&rig, "+89*59:59.0", "-06:00:00.00")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not initialized"), "{err}");
        rig.sent_only_reads_since(mark);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_0_supersedes_a_slew_and_quits_its_goto() {
        let rig = rig(json!({}), &tracking()).await;
        let mut slew = rig.device.motion.slot.try_claim().unwrap();
        let mark = rig.mark();
        closing(&rig).await.unwrap();
        assert_eq!(slew.ended().await, SlewEnd::Superseded);
        rig.sent_in_order_since(mark, &[":Q#", ":RT9#", ":KA#"]);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_closing_after_a_refused_park_answers_its_error_and_sends_no_park() {
        let patch = StatePatch {
            goto_answer: Some(GotoAnswer::RefuseSilently),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        let mark = rig.mark();
        opening(&rig, "+89*59:59.0", "-06:00:00.00")
            .await
            .unwrap_err();
        let err = closing(&rig).await.unwrap_err();
        assert!(err.to_string().contains("N.I.N.A.'s park failed"), "{err}");
        assert!(!rig.frames_since(mark).iter().any(|f| f == ":KA#"));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_park_joins_the_park_to_the_configured_pose_in_flight() {
        let patch = StatePatch {
            slew_degrees_per_second: Some(1.0),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        rig.device.park().await.unwrap();
        let mark = rig.mark();
        let answer = opening(&rig, "+00*00:00.0", "-06:00:00.00").await.unwrap();
        assert_eq!(answer, "0");
        rig.sent_only_reads_since(mark);
        assert_eq!(
            rig.device.motion.slot.park_in_flight(),
            Some(ParkPosition::Park3)
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_park_supersedes_a_nina_park_to_another_pose() {
        let patch = StatePatch {
            slew_degrees_per_second: Some(1.0),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        opening(&rig, "+00*00:00.0", "-06:00:00.00").await.unwrap();
        let mark = rig.mark();
        <MountDevice as ascom_alpaca::api::Telescope>::park(&rig.device)
            .await
            .unwrap();
        rig.sent_in_order_since(mark, &[":Q#", ":RT9#", ":Sd+89*59:00.0#", ":MS#"]);
        assert_eq!(
            rig.device.motion.slot.park_in_flight(),
            Some(ParkPosition::Park3)
        );
        let closing_mark = rig.mark();
        let err = closing(&rig).await.unwrap_err();
        assert!(err.to_string().contains("superseded"), "{err}");
        assert!(!rig.frames_since(closing_mark).iter().any(|f| f == ":KA#"));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_closing_after_an_abort_answers_it_and_parks_nothing() {
        let patch = StatePatch {
            slew_degrees_per_second: Some(1.0),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        opening(&rig, "+89*59:59.0", "-06:00:00.00").await.unwrap();
        <MountDevice as ascom_alpaca::api::Telescope>::abort_slew(&rig.device)
            .await
            .unwrap();
        let mark = rig.mark();
        let err = closing(&rig).await.unwrap_err();
        assert!(err.to_string().contains("abort"), "{err}");
        assert!(!rig.frames_since(mark).iter().any(|f| f == ":KA#"));
        assert!(!rig.sim.view().parked);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_closing_after_a_hand_unpark_parks_in_place() {
        let rig = rig(json!({}), &tracking()).await;
        opening(&rig, "+89*59:59.0", "-06:00:00.00").await.unwrap();
        rig.until_parked().await;
        until_no_park_in_flight(&rig).await;
        rig.sim.apply(&StatePatch {
            mount: Some(MountSeed::Tracking),
            ..StatePatch::default()
        });
        let mark = rig.mark();
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.sent_in_order_since(mark, &[":RT9#", ":KA#"]);
        assert!(rig.sim.view().parked);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_closing_of_a_park_that_ended_parked_sends_only_reads() {
        let rig = rig(json!({}), &tracking()).await;
        opening(&rig, "+89*59:59.0", "-06:00:00.00").await.unwrap();
        rig.until_parked().await;
        until_no_park_in_flight(&rig).await;
        let mark = rig.mark();
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.sent_only_reads_since(mark);
        assert!(rig.sim.view().parked);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_closing_of_a_park_left_by_an_unpark_parks_it_in_place_again() {
        let rig = rig(json!({}), &tracking()).await;
        opening(&rig, "+89*59:59.0", "-06:00:00.00").await.unwrap();
        rig.until_parked().await;
        until_no_park_in_flight(&rig).await;
        <MountDevice as ascom_alpaca::api::Telescope>::unpark(&rig.device)
            .await
            .unwrap();
        assert!(!rig.sim.view().parked);
        let mark = rig.mark();
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.sent_in_order_since(mark, &[":RT9#", ":KA#"]);
        assert!(rig.sim.view().parked);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_closing_after_an_unconfirmed_goto_follows_the_park() {
        let patch = StatePatch {
            garble_after_goto: Some(u32::MAX),
            ..tracking()
        };
        let rig = rig(json!({}), &patch).await;
        let err = opening(&rig, "+89*59:59.0", "-06:00:00.00")
            .await
            .unwrap_err();
        assert!(matches!(err, ApMountError::Unconfirmed(_)), "{err}");
        assert_eq!(closing(&rig).await.unwrap(), "");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_nina_command_string_answers_not_connected_without_a_client() {
        let rig = rig(json!({}), &tracking()).await;
        rig.device.set_connected(false).await.unwrap();
        #[expect(
            deprecated,
            reason = "N.I.N.A.'s park arrives through CommandString, which ASCOM deprecates"
        )]
        let answer = rig
            .device
            .command_string(":Q".to_owned(), "true".to_owned())
            .await;
        let err = answer.unwrap_err();
        assert_eq!(err.code, ascom_alpaca::ASCOMErrorCode::NOT_CONNECTED);
        rig.shutdown().await;
    }
}
