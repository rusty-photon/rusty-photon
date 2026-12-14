//! The controller page: what the controller reads, and the operator's
//! commands.
//!
//! The page is a view of the mount's setup page at `?controller`, served
//! behind the same TLS, Basic Auth and origin check as the pages' saves, and
//! drawn in their shell. A `GET` shows the link, the verdict, the mount,
//! the site and the clock beside the configured site and the host's clock,
//! PEM and the rates, the park record, the watchdog and the outcome of the
//! last initialization, resume or declaration, from what the driver last
//! read, and sends nothing. A `POST` runs the command its hidden `command`
//! field names (`stop`, `initialize`, `declare_initialized`,
//! `disarm_watchdog`, `arm_watchdog`) and answers `303 See Other` to
//! `?controller&ran=<n>`, which shows the outcome once ([`PageResults`]), so
//! a refresh never sends a command again. The initialization is
//! [`MountDevice::initialize`], the `InitializeController` Action's own
//! path. Each command is an operator's act on a page; nothing a start, a
//! connect, a save or a supervisory transition does reaches one. See
//! `docs/services/ap-mount.md` § The controller page.

use std::sync::{Mutex, PoisonError};

use ap_gto_protocol::status::{GuideRate, PemState, RaTracking};
use ap_gto_protocol::{Command, ParkState, PierSide, Precision, Read, StatusString, Stop};
use ascom_alpaca::{SetupRequest, SetupResponse};
use axum::http::{Method, StatusCode};
use jiff::tz::{Offset, TimeZone};
use jiff::{civil, SignedDuration, Timestamp, ZonedDateTime};
use maud::{html, Markup};
use rusty_photon_config::driver::FieldError;
use rusty_photon_setup::{
    origin, render, BoxFuture, CustomSection, DriverPages, FormValues, PageScope, SectionView,
    SetupPages,
};
use serde_json::Value;
use tokio::time::Instant;
use tracing::{debug, info};

use super::park::{InitRequest, InitSource};
use super::MountDevice;
use crate::config::ParkPosition;
use crate::controller::Controller;
use crate::error::ApMountError;
use crate::motion::SlewEnd;
use crate::setup::{ApMountDriver, DEVICE_TYPE};
use crate::state_record::Verdict;

/// The query key that asks the mount's setup page for the controller page.
pub const CONTROLLER: &str = "controller";

/// The mount's setup page, which the controller page links back to.
const MOUNT_PAGE: &str = "/setup/v1/telescope/0/setup";

/// The hidden control naming the command a form posts.
const COMMAND: &str = "command";

/// The query key a command's redirect carries its number in.
const RAN: &str = "ran";

const STOP: &str = "stop";
const INITIALIZE: &str = "initialize";
const DECLARE_INITIALIZED: &str = "declare_initialized";
const DISARM_WATCHDOG: &str = "disarm_watchdog";
const ARM_WATCHDOG: &str = "arm_watchdog";

/// The initialization form's controls.
const SOURCE: &str = "source";
const POWER_CYCLED: &str = "power_cycled";
const AT_POSE: &str = "at_pose";
/// The declaration's box.
const CONFIRMED: &str = "confirmed";
/// The arm's box.
const ACTION_IN_PLACE: &str = "action_in_place";

/// Whether `query` asks the mount's page for the controller page.
#[must_use]
pub fn is_controller_page(query: &[(String, String)]) -> bool {
    query.iter().any(|(key, _)| key == CONTROLLER)
}

/// What a completed command from the page did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ran {
    /// The stop, and what it sent: nothing to a parked mount.
    Stopped {
        quit: bool,
        tracking_off: bool,
    },
    Initialized(InitSource),
    Declared,
    Disarmed,
    Armed,
}

impl Ran {
    fn banner(&self) -> Markup {
        let text = match self {
            Self::Stopped {
                quit: false,
                tracking_off: false,
            } => "Stopped: nothing was moving or tracking, or the mount is parked, so nothing was \
                  sent."
                .to_owned(),
            Self::Stopped { quit, tracking_off } => {
                let mut sent = Vec::new();
                if *quit {
                    sent.push(":Q#, the axes now read still");
                }
                if *tracking_off {
                    sent.push(":RT9#, tracking now reads stopped");
                }
                format!("Stopped: {}.", sent.join("; "))
            }
            Self::Initialized(source) => {
                format!("The controller is initialized from {source}; the mount reads parked.")
            }
            Self::Declared => {
                "The controller is declared initialized: the verdict is cleared.".to_owned()
            }
            Self::Disarmed => "The servo's watchdog is disarmed by the operator.".to_owned(),
            Self::Armed => "The operator's disarm of the servo's watchdog is cleared.".to_owned(),
        };
        render::banner("ok", "ran", &text)
    }
}

/// The page's last command, kept until a page has shown its result: a
/// command that ran takes the next number, which its redirect carries, and
/// the page that address names shows the result once and drops it.
#[derive(Debug, Default)]
pub(super) struct PageResults {
    last: u64,
    unshown: Option<Ran>,
}

impl PageResults {
    const fn record(&mut self, ran: Ran) -> u64 {
        self.last = self.last.wrapping_add(1);
        self.unshown = Some(ran);
        self.last
    }

    const fn take(&mut self, number: u64) -> Option<Ran> {
        if number == self.last {
            self.unshown.take()
        } else {
            None
        }
    }
}

/// The outcome of the last initialization, resume or declaration, from the
/// page, an Action or an `Unpark`: what it was, when, and how it ended.
#[derive(Debug, Clone)]
pub(super) struct Outcome {
    what: String,
    at: Timestamp,
    result: Result<(), String>,
}

/// Where the driver keeps [`Outcome`] for the page.
#[derive(Debug, Default)]
pub(super) struct LastOutcome(Mutex<Option<Outcome>>);

impl LastOutcome {
    /// Keeps how `what` ended as the last outcome.
    pub(super) fn record<T>(&self, what: String, result: &Result<T, ApMountError>) {
        let outcome = Outcome {
            what,
            at: Timestamp::now(),
            result: result.as_ref().map(|_| ()).map_err(ToString::to_string),
        };
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
    }

    fn get(&self) -> Option<Outcome> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The page's answer to a command that did not run.
struct NotRun {
    status: StatusCode,
    banner: Option<Markup>,
    errors: Vec<FieldError>,
}

impl NotRun {
    /// `422`: the form again, `reason` beside `control`.
    fn unticked(control: &str, reason: &str) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            banner: None,
            errors: vec![FieldError {
                path: control.to_owned(),
                msg: reason.to_owned(),
            }],
        }
    }

    /// `409`: the page again, the refusal or the failure in a banner.
    fn refused(e: &ApMountError) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            banner: Some(render::banner("error", "refused", &e.to_string())),
            errors: Vec::new(),
        }
    }
}

impl MountDevice {
    /// Answers the mount's setup page at `?controller`: the page for a
    /// `GET`, the command its form names for a `POST`.
    pub(super) async fn controller_request(
        &self,
        pages: &SetupPages<ApMountDriver>,
        request: SetupRequest,
    ) -> SetupResponse {
        match request.method {
            Method::GET => {
                let banner = self.result_banner(&request.query);
                self.controller_view(pages, None, &[], banner.as_ref())
            }
            Method::POST => self.command_as_asked(pages, &request).await,
            _ => SetupResponse::text(
                StatusCode::METHOD_NOT_ALLOWED,
                "The controller page takes GET and POST",
            ),
        }
    }

    /// The command a `POST` names, once the request came from the page
    /// itself.
    async fn command_as_asked(
        &self,
        pages: &SetupPages<ApMountDriver>,
        request: &SetupRequest,
    ) -> SetupResponse {
        if let Err(refused) = origin::check(&request.headers) {
            debug!("the controller page refused a POST from another site");
            return SetupResponse::text(StatusCode::FORBIDDEN, refused.0);
        }
        let form = FormValues::from(request.form.clone());
        let command = form.get(COMMAND).unwrap_or_default().to_owned();
        let source = form.get(SOURCE).map(str::to_owned);
        let ran = match command.as_str() {
            STOP => self.page_stop().await.map_err(|e| NotRun::refused(&e)),
            INITIALIZE => self.initialize_as_asked(&form).await,
            DECLARE_INITIALIZED => {
                if form.contains_key(CONFIRMED) {
                    self.declare_initialized()
                        .await
                        .map(|()| Ran::Declared)
                        .map_err(|e| NotRun::refused(&e))
                } else {
                    Err(NotRun::unticked(
                        CONFIRMED,
                        "Tick the box to declare the controller initialized.",
                    ))
                }
            }
            DISARM_WATCHDOG => {
                self.disarm_watchdog().await;
                Ok(Ran::Disarmed)
            }
            ARM_WATCHDOG => {
                if form.contains_key(ACTION_IN_PLACE) {
                    self.arm_watchdog_on_word().await;
                    Ok(Ran::Armed)
                } else {
                    Err(NotRun::unticked(
                        ACTION_IN_PLACE,
                        "Tick the box to confirm the controller's Safety Park action is In Place.",
                    ))
                }
            }
            other => {
                debug!(command = other, "the controller page has no such command");
                return SetupResponse::text(
                    StatusCode::BAD_REQUEST,
                    "The controller page takes the commands stop, initialize, \
                     declare_initialized, disarm_watchdog and arm_watchdog",
                );
            }
        };
        match ran {
            Ok(ran) => {
                debug!(command, ?ran, "a command from the controller page ran");
                let number = self.page_results().record(ran);
                SetupResponse::see_other(&format!("?{CONTROLLER}&{RAN}={number}"))
            }
            Err(not_run) => {
                debug!(command, status = %not_run.status, "a command from the controller page did not run");
                self.controller_view(
                    pages,
                    source.as_deref(),
                    &not_run.errors,
                    not_run.banner.as_ref(),
                )
                .with_status(not_run.status)
            }
        }
    }

    fn page_results(&self) -> std::sync::MutexGuard<'_, PageResults> {
        self.page_results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The initialization `form` asks for, once it names a source the page
    /// offers and has both boxes ticked.
    async fn initialize_as_asked(&self, form: &FormValues) -> Result<Ran, NotRun> {
        let source = form.get(SOURCE).and_then(source_from_name).ok_or_else(|| {
            NotRun::unticked(SOURCE, "Choose the stored park or one of Park 1 to Park 5.")
        })?;
        if !form.contains_key(POWER_CYCLED) {
            return Err(NotRun::unticked(
                POWER_CYCLED,
                "Tick the box to confirm the controller has been power-cycled since it was last \
                 initialized.",
            ));
        }
        if !form.contains_key(AT_POSE) {
            return Err(NotRun::unticked(
                AT_POSE,
                "Tick the box to confirm where the mount physically sits.",
            ));
        }
        self.initialize(InitRequest {
            source,
            power_cycled: true,
            at_pose: true,
        })
        .await
        .map(|done| Ran::Initialized(done.source))
        .map_err(|e| NotRun::refused(&e))
    }

    /// The operator's disarm of the servo's watchdog, as `DisarmWatchdog`
    /// makes it.
    pub(super) async fn disarm_watchdog(&self) {
        self.record_disarm(true).await;
        info!("the operator disarmed the servo's watchdog; the park record is void");
    }

    /// The operator's arm, on their word that the watchdog's action is In
    /// Place, as `ArmWatchdog` makes it.
    pub(super) async fn arm_watchdog_on_word(&self) {
        self.record_disarm(false).await;
        info!("the operator armed the servo's watchdog again");
    }

    /// The page's stop: on a mount that is not parked, the claim of a slew
    /// or park voided, every pulse chain ended, `:Q#` if anything moves and
    /// `:RT9#` if it tracks, each confirmed by the status; a parked mount is
    /// sent nothing. It runs on a session of its own, so it needs no client
    /// connected, and serves while the safety work has stopped.
    ///
    /// # Errors
    ///
    /// The transport not serving, a wire failure, or a stop the status does
    /// not confirm.
    pub(super) async fn page_stop(&self) -> Result<Ran, ApMountError> {
        let session = self.own_session().await?;
        self.run(move |this| async move {
            let stopped = this.page_stop_on(&session).await;
            super::park::close(session).await;
            stopped
        })
        .await
    }

    async fn page_stop_on(
        &self,
        session: &rusty_photon_shared_transport::Session<crate::codec::GtoCodec>,
    ) -> Result<Ran, ApMountError> {
        let _motion_lock = self.manager.motion_lock().lock().await;
        let status = self.manager.fresh_status(session).await?;
        if status.park_state() == ParkState::Parked {
            debug!("the page's stop on a parked mount sends nothing");
            return Ok(Ran::Stopped {
                quit: false,
                tracking_off: false,
            });
        }
        self.motion.pulses.end_all();
        let claimed = self.motion.slot.void(SlewEnd::Aborted);
        let quit = claimed || status.is_slewing() || status.is_moving();
        if quit {
            self.manager.ask(session, Command::Stop(Stop::Quit)).await?;
            self.motion.slot.note_quit(Instant::now());
            let still = self
                .read_until(session, self.manager.stop_wait(), |s| {
                    !s.is_slewing() && !s.is_moving()
                })
                .await?;
            if !still {
                return Err(ApMountError::Refused(
                    "the stop sent :Q#, and the controller did not show the axes still".to_owned(),
                ));
            }
        }
        let tracking_off = self.manager.fresh_status(session).await?.is_tracking();
        if tracking_off {
            self.manager
                .ask(session, Command::Stop(Stop::TrackingOff))
                .await?;
            if !self.manager.confirm(session, |s| !s.is_tracking()).await? {
                return Err(ApMountError::Refused(
                    "the stop sent :RT9#, and the controller did not show tracking stopped"
                        .to_owned(),
                ));
            }
        }
        debug!(quit, tracking_off, "the page's stop is confirmed");
        Ok(Ran::Stopped { quit, tracking_off })
    }

    /// The operator's way out of an uninitialized verdict: cleared in memory
    /// and in the state record, on the operator's word, with nothing written
    /// to the controller. Refused while the controller reads the signature
    /// at that moment, by a declination and a date read for the request. On
    /// a transport whose start at startup failed, that start runs first, as
    /// a client's connect runs it, its own stop-class work included.
    ///
    /// # Errors
    ///
    /// The controller not judged uninitialized, the transport not serving,
    /// a read's failure, or the signature read.
    pub(super) async fn declare_initialized(&self) -> Result<(), ApMountError> {
        let result = self.declare_initialized_now().await;
        self.last_outcome
            .record("the declaration".to_owned(), &result);
        result
    }

    async fn declare_initialized_now(&self) -> Result<(), ApMountError> {
        if self.manager.controller().verdict() != Verdict::Uninitialized {
            return Err(ApMountError::Refused(
                "the controller is not judged uninitialized: there is no verdict to clear"
                    .to_owned(),
            ));
        }
        let session = self.own_session().await?;
        let read = self
            .run(move |this| async move {
                let read = this.read_signature(&session).await;
                super::park::close(session).await;
                read
            })
            .await?;
        if read {
            return Err(ApMountError::Refused(
                "the controller reads the power-up signature now (a declination of exactly ±90° \
                 or no date): initialize it instead"
                    .to_owned(),
            ));
        }
        self.manager.controller().clear_verdict();
        self.record_written("the declaration").await;
        info!("the operator declared the controller initialized");
        Ok(())
    }

    /// Reads the declination and the date for this request, each stored,
    /// and says whether they show the power-up signature.
    async fn read_signature(
        &self,
        session: &rusty_photon_shared_transport::Session<crate::codec::GtoCodec>,
    ) -> Result<bool, ApMountError> {
        self.manager
            .ask(session, Command::Read(Read::Declination))
            .await?;
        self.manager.ask(session, Command::Read(Read::Date)).await?;
        Ok(self.manager.controller().lock().readings.show_signature())
    }

    /// A session of the driver's own, once the transport serves. A
    /// transport whose start at startup failed is started first, as a
    /// client's connect starts it, so the page reaches a controller that
    /// was unreachable then.
    async fn own_session(
        &self,
    ) -> Result<rusty_photon_shared_transport::Session<crate::codec::GtoCodec>, ApMountError> {
        self.manager.ensure_serving().await?;
        let transport = self.manager.transport();
        if !transport.is_serving() {
            return Err(ApMountError::Refused(
                "the transport is not serving: nothing is sent".to_owned(),
            ));
        }
        transport.acquire().await.map_err(ApMountError::from)
    }

    /// The banner for the command `query`'s `ran` names, when that is the
    /// page's last command and no page has shown its result yet.
    fn result_banner(&self, query: &[(String, String)]) -> Option<Markup> {
        let (_, number) = query.iter().find(|(key, _)| key == RAN)?;
        let number = number.parse::<u64>().ok()?;
        let ran = self.page_results().take(number)?;
        Some(ran.banner())
    }

    /// The page: what the controller reads, then the commands' forms with
    /// `source` chosen, where a rejected submission named one, and `errors`
    /// beside their controls, under `banner`. No source is chosen
    /// otherwise: the configured pose need not be where the mount stands,
    /// so the operator names it.
    fn controller_view(
        &self,
        pages: &SetupPages<ApMountDriver>,
        source: Option<&str>,
        errors: &[FieldError],
        banner: Option<&Markup>,
    ) -> SetupResponse {
        let chosen = source.unwrap_or_default();
        let watchdog = self.watchdog_state();
        let park_record = self.park_matches_power_up_pose();
        let body = html! {
            p { a href=(MOUNT_PAGE) { "← The mount's page" } }
            div.card {
                h1 { "Controller" }
                p.subtitle {
                    "What the controller reads, and the operator's commands: stop, initialize, "
                    "declare initialized, and the servo's watchdog."
                }
                @if let Some(banner) = banner { (banner) }
                (self.readings_view())
                fieldset {
                    legend { "Park record" }
                    (dl(&park_record_lines(&park_record)))
                }
                fieldset {
                    legend { "Watchdog" }
                    (dl(&watchdog_lines(&watchdog)))
                }
                fieldset {
                    legend { "Last initialization, resume or declaration" }
                    (self.outcome_view())
                }
                (commands_view(chosen, errors))
            }
        };
        SetupResponse::html(render::document(
            pages.service(),
            "Controller",
            pages.generation(),
            &body,
        ))
    }

    /// The link, the verdict, the mount, the site and the clock, PEM and
    /// the rates, as the driver last read them.
    fn readings_view(&self) -> Markup {
        let transport = self.manager.transport();
        let link_state = if transport.is_reconnecting() {
            "reconnecting"
        } else if transport.is_available() {
            "connected"
        } else {
            "not serving"
        };
        let verdict = self.manager.controller().verdict();
        let now = Instant::now();
        let c = self.manager.controller().lock();
        let link = vec![
            ("Transport", self.link.clone()),
            ("Link", link_state.to_owned()),
            (
                "Controller",
                c.identity.map_or_else(
                    || "not read".to_owned(),
                    |i| format!("{:?} on firmware {}", i.firmware.generation(), i.version),
                ),
            ),
        ];
        let verdict_lines = vec![
            (
                "Verdict",
                match verdict {
                    Verdict::Initialized => "initialized".to_owned(),
                    Verdict::Uninitialized => "uninitialized".to_owned(),
                },
            ),
            (
                "Declination read",
                stamped(
                    c.readings.declination.get(),
                    c.readings.declination.read_at(),
                    now,
                    |d| d.value.format(d.precision),
                ),
            ),
            (
                "Date read",
                stamped(c.readings.date.get(), c.readings.date.read_at(), now, |d| {
                    d.date().map_or_else(
                        || "not set".to_owned(),
                        ap_gto_protocol::CalendarDate::format,
                    )
                }),
            ),
        ];
        let mount = mount_lines(&c, now);
        let site = self.site_lines(&c);
        let rates = rate_lines(c.readings.status.get());
        drop(c);
        html! {
            fieldset { legend { "Link" } (dl(&link)) }
            fieldset { legend { "Verdict" } (dl(&verdict_lines)) }
            fieldset { legend { "Mount" } (dl(&mount)) }
            fieldset { legend { "Site and clock" } (dl(&site)) }
            fieldset { legend { "PEM and rates" } (dl(&rates)) }
        }
    }

    /// The controller's site beside the configured one, and its clock beside
    /// the host's.
    fn site_lines(&self, c: &Controller) -> Vec<(&'static str, String)> {
        let r = &c.readings;
        let site = self.config.site;
        let controller_site = match (r.latitude.get(), r.longitude.get()) {
            (Some(lat), Some(lon)) => format!("{:.5}°, {:.5}°", lat.degrees(), lon.east_degrees()),
            _ => "not read".to_owned(),
        };
        let controller_clock = match (r.date.get(), r.local_time.get(), r.utc_offset.get()) {
            (Some(date), Some(time), Some(offset)) => {
                let utc = date.date().and_then(|d| {
                    let (y, m, day) = d.ymd();
                    let midnight = civil::Date::new(
                        i16::try_from(y).ok()?,
                        i8::try_from(m).ok()?,
                        i8::try_from(day).ok()?,
                    )
                    .ok()?
                    .to_datetime(civil::Time::midnight());
                    Offset::UTC
                        .to_timestamp(midnight)
                        .ok()?
                        .checked_add(SignedDuration::from_millis(
                            i64::from(time.centiseconds()).saturating_mul(10),
                        ))
                        .ok()?
                        .checked_sub(SignedDuration::from_secs(i64::from(offset.iso_seconds())))
                        .ok()
                });
                format!(
                    "{} {} at UTC{}, giving {}",
                    date.date().map_or_else(
                        || "no date".to_owned(),
                        ap_gto_protocol::CalendarDate::format
                    ),
                    time.format(Precision::Long),
                    offset.format(),
                    utc.map_or_else(
                        || "no UTC".to_owned(),
                        |u| format!("{} UTC", u.strftime("%Y-%m-%d %H:%M:%S%.f"))
                    )
                )
            }
            _ => "not read".to_owned(),
        };
        let host = ZonedDateTime::now();
        vec![
            ("Controller's site", controller_site),
            (
                "Configured site",
                format!(
                    "{:.5}°, {:.5}°, {} m",
                    site.latitude_degrees, site.longitude_degrees, site.elevation_metres
                ),
            ),
            ("Controller's clock", controller_clock),
            (
                "Host's clock",
                format!(
                    "{} at UTC{}, giving {} UTC",
                    host.strftime("%Y-%m-%d %H:%M:%S"),
                    host.strftime("%:z"),
                    host.timestamp().strftime("%Y-%m-%d %H:%M:%S")
                ),
            ),
        ]
    }

    fn outcome_view(&self) -> Markup {
        match self.last_outcome.get() {
            None => html! { p { "None since the service started." } },
            Some(outcome) => {
                let at = outcome
                    .at
                    .to_zoned_datetime(TimeZone::system())
                    .strftime("%Y-%m-%d %H:%M:%S %:z")
                    .to_string();
                let how = match &outcome.result {
                    Ok(()) => "completed".to_owned(),
                    Err(why) => format!("did not complete: {why}"),
                };
                html! { p.outcome { (outcome.what) ", at " (at) ", " (how) "." } }
            }
        }
    }
}

/// The commands' forms, the initialization's with `chosen` selected (none
/// when it is empty, the placeholder showing), and
/// `errors` beside their controls.
fn commands_view(chosen: &str, errors: &[FieldError]) -> Markup {
    let error_for = |name: &str| {
        errors
            .iter()
            .find(|e| e.path == name)
            .map(|e| e.msg.as_str())
    };
    html! {
        fieldset {
            legend { "Stop" }
            div.hint {
                "Halts what the driver can halt on a mount that is not parked: the driver's slew "
                "or park, every guide pulse, any motion (:Q#) and tracking (:RT9#), each "
                "confirmed. A parked mount is sent nothing."
            }
            form method="post" action={ "?" (CONTROLLER) } {
                input type="hidden" name=(COMMAND) value=(STOP);
                div.actions {
                    button.primary type="submit" { "Stop" }
                    a href={ "?" (CONTROLLER) } { "Refresh" }
                }
            }
        }
        fieldset {
            legend { "Initialize" }
            div.hint {
                "For a controller judged uninitialized: writes the clock and the site, restores "
                "the pointing from the stored park or calibrates at a named pose, turns PEM "
                "playback on where configured, and parks the mount where it stands. Refused for "
                "an initialized controller."
            }
            form method="post" action={ "?" (CONTROLLER) } {
                input type="hidden" name=(COMMAND) value=(INITIALIZE);
                (field(error_for(SOURCE), &html! {
                    label for=(SOURCE) { "Source" }
                    select id=(SOURCE) name=(SOURCE) {
                        option value="" { "Choose the pose the mount is at" }
                        @for (value, label) in SOURCES {
                            option value=(value) selected[value == chosen] { (label) }
                        }
                    }
                }))
                (checkbox(POWER_CYCLED, "The controller has been power-cycled since it was last initialized", error_for(POWER_CYCLED)))
                (checkbox(AT_POSE, "The mount is physically at this pose (for the stored park: where it was last parked, unmoved since)", error_for(AT_POSE)))
                div.actions { button.primary type="submit" { "Initialize" } }
            }
        }
        fieldset {
            legend { "Declare initialized" }
            div.hint {
                "For a controller wrongly judged uninitialized, which another program "
                "initialized: clears the verdict on your word and writes nothing to the "
                "controller. Refused while the controller reads the power-up signature."
            }
            form method="post" action={ "?" (CONTROLLER) } {
                input type="hidden" name=(COMMAND) value=(DECLARE_INITIALIZED);
                (checkbox(CONFIRMED, "The controller has been initialized and knows where it points", error_for(CONFIRMED)))
                div.actions { button.primary type="submit" { "Declare initialized" } }
            }
        }
        fieldset {
            legend { "Disarm or arm the watchdog" }
            div.hint {
                "The operator's disarm is kept in the state record and voids the park record. "
                "While the watchdog's commands are not on record the driver does not feed the "
                "watchdog, so the disarm and the arm change nothing on the controller."
            }
            form method="post" action={ "?" (CONTROLLER) } {
                input type="hidden" name=(COMMAND) value=(DISARM_WATCHDOG);
                div.actions { button type="submit" { "Disarm the watchdog" } }
            }
            form method="post" action={ "?" (CONTROLLER) } {
                input type="hidden" name=(COMMAND) value=(ARM_WATCHDOG);
                (checkbox(ACTION_IN_PLACE, "The controller's Safety Park action is In Place", error_for(ACTION_IN_PLACE)))
                div.actions { button type="submit" { "Arm the watchdog" } }
            }
        }
    }
}

/// The initialization's sources, as the page offers them.
const SOURCES: [(&str, &str); 6] = [
    ("stored_park", "The stored park (its last :KA#)"),
    ("park_1", "Park 1"),
    ("park_2", "Park 2"),
    ("park_3", "Park 3"),
    ("park_4", "Park 4"),
    ("park_5", "Park 5"),
];

/// An initialization's source from its name on the form.
fn source_from_name(name: &str) -> Option<InitSource> {
    if name == "stored_park" {
        return Some(InitSource::StoredPark);
    }
    serde_json::from_value::<ParkPosition>(Value::String(name.to_owned()))
        .ok()
        .map(InitSource::Pose)
}

/// A reading with its age, or "not read".
fn stamped<T>(
    value: Option<&T>,
    read_at: Option<Instant>,
    now: Instant,
    show: impl Fn(&T) -> String,
) -> String {
    match (value, read_at) {
        (Some(v), Some(at)) => format!(
            "{}, read {:.1} s ago",
            show(v),
            now.saturating_duration_since(at).as_secs_f64()
        ),
        (Some(v), None) => show(v),
        _ => "not read".to_owned(),
    }
}

/// The mount's state and pointing, from the last status and reads.
fn mount_lines(c: &Controller, now: Instant) -> Vec<(&'static str, String)> {
    let r = &c.readings;
    let Some(status) = r.status.get() else {
        return vec![("Status", "not read".to_owned())];
    };
    let yes_no = |b: bool| if b { "yes" } else { "no" }.to_owned();
    let hour_angle = match (r.sidereal_time.get(), r.right_ascension.get()) {
        (Some(lst), Some(ra)) => {
            let ha = (lst.hours() - ra.hours() + 12.0).rem_euclid(24.0) - 12.0;
            format!("{ha:+.4} h")
        }
        _ => "not read".to_owned(),
    };
    vec![
        (
            "Status (:GOS#) read",
            r.status.read_at().map_or_else(
                || "at the handshake".to_owned(),
                |at| {
                    format!(
                        "{:.1} s ago",
                        now.saturating_duration_since(at).as_secs_f64()
                    )
                },
            ),
        ),
        ("Parked", yes_no(status.park_state() == ParkState::Parked)),
        ("Tracking", tracking_text(status)),
        ("Slewing", yes_no(status.is_slewing())),
        ("An axis moving", yes_no(status.is_moving())),
        (
            "Right ascension",
            r.right_ascension
                .get()
                .map_or_else(|| "not read".to_owned(), |v| v.format(Precision::High)),
        ),
        (
            "Declination",
            r.declination
                .get()
                .map_or_else(|| "not read".to_owned(), |v| v.value.format(v.precision)),
        ),
        ("Hour angle", hour_angle),
        (
            "Altitude",
            r.altitude
                .get()
                .map_or_else(|| "not read".to_owned(), |v| v.format(Precision::High)),
        ),
        (
            "Azimuth",
            r.azimuth
                .get()
                .map_or_else(|| "not read".to_owned(), |v| v.format(Precision::High)),
        ),
        (
            "Pier side (:pS#)",
            r.pier_side.get().map_or_else(
                || "not read".to_owned(),
                |s| match s {
                    PierSide::East => "East".to_owned(),
                    PierSide::West => "West".to_owned(),
                },
            ),
        ),
        (
            "Fault",
            status
                .fault()
                .map_or_else(|| "none".to_owned(), |f| format!("{f:?}")),
        ),
    ]
}

fn tracking_text(status: &StatusString) -> String {
    match status.ra_tracking {
        RaTracking::Stopped => "no".to_owned(),
        RaTracking::Lunar => "yes, lunar".to_owned(),
        RaTracking::Solar => "yes, solar".to_owned(),
        RaTracking::Sidereal => "yes, sidereal".to_owned(),
        RaTracking::King => "yes, King".to_owned(),
        RaTracking::Custom => "yes, a custom rate".to_owned(),
        RaTracking::Unrecognised(b) => {
            format!("yes, a rate the driver does not name ({})", char::from(b))
        }
    }
}

/// PEM, the guide rate, the custom rates and the meridian delay.
fn rate_lines(status: Option<&StatusString>) -> Vec<(&'static str, String)> {
    let Some(s) = status else {
        return vec![("PEM", "not read".to_owned())];
    };
    let pem = match s.pem {
        PemState::Off => "off".to_owned(),
        PemState::Playback => "playback".to_owned(),
        PemState::Recording => "recording".to_owned(),
        PemState::Encoder => "encoder".to_owned(),
        PemState::Unrecognised(b) => format!("not a state the driver reads ({})", char::from(b)),
    };
    let guide = match s.guide_rate {
        GuideRate::Quarter => "0.25× sidereal".to_owned(),
        GuideRate::Half => "0.5× sidereal".to_owned(),
        GuideRate::One => "1.0× sidereal".to_owned(),
        GuideRate::Unrecognised(b) => format!("not a rate the driver reads ({})", char::from(b)),
    };
    vec![
        ("PEM", pem),
        ("Guide rate", guide),
        ("Custom rates", "not read".to_owned()),
        ("Meridian delay", "not read".to_owned()),
    ]
}

/// `ParkMatchesPowerUpPose`'s answer as the page's lines.
fn park_record_lines(v: &Value) -> Vec<(&'static str, String)> {
    let text = |key: &str| match &v[key] {
        Value::String(s) => s.clone(),
        Value::Null => "none".to_owned(),
        other => other.to_string(),
    };
    let mut lines = vec![
        ("Record", text("record")),
        ("Recorded pose", text("recorded_pose")),
        ("Confirmed at", text("confirmed_at")),
        ("Configured pose", text("park_pose")),
        ("resume_after_power_cut", text("resume_after_power_cut")),
        ("A power cut now resumes", text("matches")),
    ];
    if v.get("void_reason").is_some() {
        lines.push(("Why it does not hold", text("void_reason")));
    }
    lines
}

/// `WatchdogState`'s answer as the page's lines.
fn watchdog_lines(v: &Value) -> Vec<(&'static str, String)> {
    let why = v["not_armed_because"]
        .as_array()
        .map_or_else(String::new, |reasons| {
            reasons
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ")
        });
    vec![
        ("Armed", v["armed"].to_string()),
        (
            "Disarmed by the operator",
            v["disarmed_by_operator"].to_string(),
        ),
        (
            "Interval",
            v["interval"].as_str().unwrap_or_default().to_owned(),
        ),
        ("Not armed because", why),
    ]
}

fn dl(lines: &[(&str, String)]) -> Markup {
    html! {
        dl {
            @for (term, value) in lines {
                dt { (term) }
                dd { (value) }
            }
        }
    }
}

fn field(error: Option<&str>, control: &Markup) -> Markup {
    html! {
        div.field.invalid[error.is_some()] {
            (control)
            @if let Some(e) = error { div.error { (e) } }
        }
    }
}

fn checkbox(name: &str, label: &str, error: Option<&str>) -> Markup {
    field(
        error,
        &html! {
            div.checkbox {
                input type="checkbox" id=(name) name=(name);
                label for=(name) { (label) }
            }
        },
    )
}

/// The mount's own part of its setup pages: the Controller section on the
/// mount's page, which links to the controller page.
pub struct ControllerPages;

impl DriverPages for ControllerPages {
    fn owned_keys(&self) -> Vec<String> {
        Vec::new()
    }

    fn sections<'a>(
        &'a self,
        scope: PageScope<'a>,
        _saving: bool,
    ) -> BoxFuture<'a, Vec<Box<dyn CustomSection>>> {
        let sections: Vec<Box<dyn CustomSection>> = match scope {
            PageScope::Device {
                device_type: DEVICE_TYPE,
                device_number: 0,
            } => vec![Box::new(ControllerLink)],
            _ => Vec::new(),
        };
        Box::pin(async move { sections })
    }
}

/// The Controller section: what the controller page offers, and the link.
struct ControllerLink;

impl CustomSection for ControllerLink {
    fn render(&self, _view: SectionView<'_>) -> Markup {
        html! {
            fieldset.controller {
                legend { "Controller" }
                div.hint {
                    "What the controller reads, a Stop, the initialization of a controller "
                    "judged uninitialized, the declaration of one another program initialized, "
                    "and the servo's watchdog."
                }
                p { a href={ "?" (CONTROLLER) } { "Open the controller page" } }
            }
        }
    }

    fn has_controls(&self) -> bool {
        false
    }

    fn apply(&self, _form: &FormValues, _config: &mut Value) -> Vec<FieldError> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_page_results_show_a_result_once_and_only_for_its_number() {
        let mut results = PageResults::default();
        let n = results.record(Ran::Declared);
        assert_eq!(results.take(n.wrapping_add(1)), None);
        assert_eq!(results.take(n), Some(Ran::Declared));
        assert_eq!(results.take(n), None);
    }

    #[test]
    fn test_source_from_name_reads_the_offered_sources_and_no_other() {
        assert_eq!(
            source_from_name("stored_park"),
            Some(InitSource::StoredPark)
        );
        assert_eq!(
            source_from_name("park_2"),
            Some(InitSource::Pose(ParkPosition::Park2))
        );
        assert_eq!(source_from_name("park_6"), None);
        assert_eq!(source_from_name(""), None, "the placeholder is no source");
        assert!(SOURCES.iter().all(|(v, _)| source_from_name(v).is_some()));
    }

    #[test]
    fn test_is_controller_page_reads_the_query_key() {
        assert!(is_controller_page(&[(
            "controller".to_owned(),
            String::new()
        )]));
        assert!(!is_controller_page(&[(
            "recover".to_owned(),
            String::new()
        )]));
    }
}

/// The page's commands served against the simulator in process, for what
/// the scenarios cannot seed: a claim of the driver's beside a status.
#[cfg(all(test, feature = "mock"))]
mod served {
    use serde_json::json;

    use super::super::test_rig::rig;
    use super::*;
    use crate::simulator::state::{MountSeed, StatePatch};

    fn seeded(mount: MountSeed) -> StatePatch {
        StatePatch {
            mount: Some(mount),
            ..StatePatch::default()
        }
    }

    /// A park's claim still held once the controller reads parked, as
    /// between a park's `:KA#` and the end of its claim: a quit would end
    /// the park the driver just made.
    #[tokio::test]
    async fn test_page_stop_sends_a_parked_mount_nothing_whatever_the_driver_claims() {
        let rig = rig(json!({}), &seeded(MountSeed::Parked)).await;
        let claim = rig.device.motion.slot.claim_park(ParkPosition::Park3);
        assert!(claim.is_some());
        let mark = rig.mark();
        let ran = rig.device.page_stop().await.unwrap();
        assert_eq!(
            ran,
            Ran::Stopped {
                quit: false,
                tracking_off: false
            }
        );
        rig.sent_only_reads_since(mark);
        assert!(rig.device.motion.slot.is_claimed(), "the claim is kept");
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_page_stop_stops_tracking_without_a_quit_when_nothing_moves() {
        let rig = rig(json!({}), &seeded(MountSeed::Tracking)).await;
        let mark = rig.mark();
        let ran = rig.device.page_stop().await.unwrap();
        assert_eq!(
            ran,
            Ran::Stopped {
                quit: false,
                tracking_off: true
            }
        );
        assert!(
            !rig.frames_since(mark).iter().any(|f| f == ":Q#"),
            "{:?}",
            rig.frames_since(mark)
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn test_initialization_from_the_page_path_records_its_outcome() {
        let rig = rig(json!({}), &seeded(MountSeed::Parked)).await;
        rig.device
            .initialize(InitRequest {
                source: InitSource::Pose(ParkPosition::Park3),
                power_cycled: true,
                at_pose: true,
            })
            .await
            .unwrap_err();
        let outcome = rig.device.last_outcome.get().unwrap();
        assert_eq!(outcome.what, "the initialization from park_3");
        assert!(
            outcome
                .result
                .unwrap_err()
                .contains("the controller is initialized"),
            "the refusal is kept"
        );
        rig.shutdown().await;
    }
}
