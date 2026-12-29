//! The connect routine every equipment kind shares.
//!
//! It locates a roster entry's device in its server's
//! `configureddevices` list, checks the entry's pinned `UniqueID`,
//! switches the device on, and logs what was bound (rp.md § Device
//! Identity Pin, § Device Session Recovery). The reconnect supervisor
//! also re-checks a pinned entry's live session against the listing on
//! every pass ([`check_pin`]).
//!
//! The identity checked is the one the listing gives for the very entry
//! whose device URL rp binds, read in the same response, so the pin costs
//! no extra request. The check runs before `Connected = true`, so a
//! refused device is never switched on. The listing read and the
//! `Connected = true` request are still two requests, though: a server
//! that renumbers its devices between them makes rp switch on and bind
//! whatever device is then at that number. Alpaca has no identity-checked
//! connect to close that window; the next pass's [`check_pin`] catches it.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use ascom_alpaca::api::{
    Camera, CoverCalibrator, Device, Dome, FilterWheel, Focuser, ObservingConditions, Rotator,
    SafetyMonitor, Switch, Telescope, TypedDevice,
};
use rp_auth::config::ClientAuthConfig;
use tracing::{debug, info};

use ascom_alpaca::Client;

use super::alpaca::{
    build_alpaca_client, connect_refused, retry_connect_attempt, AttemptOutcome, ConnectBudget,
    GET_DEVICES_TIMEOUT,
};
use crate::config::{self, UniqueIdPin};

/// What a roster entry says about the device it addresses.
pub(super) struct RosterAddress<'a> {
    /// The kind as log lines and errors name it (`"camera"`,
    /// `"filter wheel"`, …).
    pub kind: &'static str,
    /// The roster id; `None` for the singular mount, which has none.
    pub id: Option<&'a str>,
    pub alpaca_url: &'a str,
    /// The device's position among the server's devices of this kind.
    pub device_number: u32,
    pub unique_id: Option<&'a UniqueIdPin>,
    pub auth: Option<&'a ClientAuthConfig>,
}

impl RosterAddress<'_> {
    /// The retry helper's log label: `"camera main-cam"`, or the bare
    /// kind for the id-less mount.
    fn label(&self) -> String {
        self.id
            .map_or_else(|| self.kind.to_string(), |id| format!("{} {id}", self.kind))
    }

    /// Why the device at this entry's number was not bound, as the
    /// operator reads it.
    fn refusal(&self, refusal: &Refusal) -> EstablishError {
        let kind = self.kind;
        let number = self.device_number;
        let pin = self.unique_id.map_or("", UniqueIdPin::as_str);
        match refusal {
            Refusal::NotListed => EstablishError::Failed(format!(
                "{kind} at index {number} not found on Alpaca server"
            )),
            Refusal::Placeholder { found } => EstablishError::Failed(format!(
                "{kind} at device_number {number} is {:?}, a placeholder (UniqueID {:?}) \
                 its driver serves until it restarts or reloads, not a device: its \
                 Description says why, and the next pass checks the pinned unique_id \
                 {pin:?} again",
                found.name, found.unique_id
            )),
            Refusal::Unverifiable { found_name } => EstablishError::IdentityRefused(format!(
                "{kind} at device_number {number} ({found_name:?}) reports an empty UniqueID, \
                 so the pinned unique_id {pin:?} cannot be verified; refusing to connect it"
            )),
            Refusal::Mismatch { found, expected_at } => {
                let found_name = &found.name;
                let found_id = &found.unique_id;
                let elsewhere = expected_at.map_or_else(
                    || format!("no {kind} on this server reports {pin:?}"),
                    |at| {
                        format!(
                            "{pin:?} is listed at device_number {at} on this server; \
                             set this entry's device_number to {at} if the device moved"
                        )
                    },
                );
                EstablishError::IdentityRefused(format!(
                    "{kind} at device_number {number} is {found_name:?} with UniqueID \
                     {found_id:?}, not the pinned unique_id {pin:?}; refusing to connect it: \
                     {elsewhere}"
                ))
            }
        }
    }
}

/// A roster entry kind: how its config addresses the device, and which
/// entries of a server's listing are of its kind.
pub(super) trait RosterEntry: Sync {
    /// The Alpaca device trait object the kind binds (`dyn Camera`, …).
    type Device: Device + ?Sized;

    /// What the entry says about the device it addresses.
    fn address(&self) -> RosterAddress<'_>;

    /// This kind's device, if `device` is one.
    fn of_kind(device: TypedDevice) -> Option<Arc<Self::Device>>;
}

/// [`RosterEntry`] for the kinds whose entries carry an `id`. Every
/// address is built here from the same field names, so no kind can bind
/// without forwarding its `unique_id`.
macro_rules! roster_entry {
    ($($config:ty => $variant:ident as $device:ty, $kind:literal;)+) => {
        $(
            impl RosterEntry for $config {
                type Device = $device;

                fn address(&self) -> RosterAddress<'_> {
                    RosterAddress {
                        kind: $kind,
                        id: Some(&self.id),
                        alpaca_url: &self.alpaca_url,
                        device_number: self.device_number,
                        unique_id: self.unique_id.as_ref(),
                        auth: self.auth.as_ref(),
                    }
                }

                fn of_kind(device: TypedDevice) -> Option<Arc<$device>> {
                    match device {
                        TypedDevice::$variant(device) => Some(device),
                        _ => None,
                    }
                }
            }
        )+
    };
}

roster_entry! {
    config::CameraConfig => Camera as dyn Camera, "camera";
    config::FilterWheelConfig => FilterWheel as dyn FilterWheel, "filter wheel";
    config::CoverCalibratorConfig => CoverCalibrator as dyn CoverCalibrator, "cover calibrator";
    config::FocuserConfig => Focuser as dyn Focuser, "focuser";
    config::SafetyMonitorConfig => SafetyMonitor as dyn SafetyMonitor, "safety monitor";
    config::SwitchConfig => Switch as dyn Switch, "switch";
    config::RotatorConfig => Rotator as dyn Rotator, "rotator";
    config::ObservingConditionsConfig => ObservingConditions as dyn ObservingConditions, "observing conditions";
    config::DomeConfig => Dome as dyn Dome, "dome";
}

/// The singular mount has no `id`; otherwise the same as every kind.
impl RosterEntry for config::MountConfig {
    type Device = dyn Telescope;

    fn address(&self) -> RosterAddress<'_> {
        RosterAddress {
            kind: "mount",
            id: None,
            alpaca_url: &self.alpaca_url,
            device_number: self.device_number,
            unique_id: self.unique_id.as_ref(),
            auth: self.auth.as_ref(),
        }
    }

    fn of_kind(device: TypedDevice) -> Option<Arc<dyn Telescope>> {
        match device {
            TypedDevice::Telescope(device) => Some(device),
            _ => None,
        }
    }
}

/// Why an establish routine produced no session.
#[derive(Debug, PartialEq, Eq)]
pub enum EstablishError {
    /// The device at the entry's number is not the one its pin names, or
    /// cannot be checked against it. Any handle the entry still holds
    /// addresses that other device.
    IdentityRefused(String),
    /// Anything else: the client could not be built, the server could
    /// not be read or does not list the device, or `Connected = true`
    /// failed.
    Failed(String),
}

impl EstablishError {
    /// Whether the pin refused the device at the entry's number.
    #[must_use]
    pub const fn is_identity_refusal(&self) -> bool {
        matches!(self, Self::IdentityRefused(_))
    }
}

impl std::fmt::Display for EstablishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IdentityRefused(message) | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for EstablishError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// One device's identity as its server lists it in `configureddevices`.
///
/// Its `UniqueID` is stripped of any whitespace the driver padded it
/// with. A pin cannot carry padding (config load rejects it), so the
/// identity rp compares, logs and reports is one an operator can paste
/// back as a pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedIdentity {
    /// The listed `DeviceName`.
    pub name: String,
    /// The listed `UniqueID`, stripped of padding.
    pub unique_id: String,
}

impl ListedIdentity {
    /// An identity as a server lists it.
    #[must_use]
    pub fn new(name: &str, unique_id: &str) -> Self {
        Self {
            name: name.to_owned(),
            unique_id: unique_id.trim().to_owned(),
        }
    }

    /// The identity a client handle carries from the listing it was
    /// built from.
    #[must_use]
    pub fn of<D: Device + ?Sized>(device: &D) -> Self {
        Self::new(device.static_name(), device.unique_id())
    }
}

/// An entry of a server's listing that [`select`] can pick: an identity,
/// with or without the client handle built for it.
trait Listed {
    fn identity(&self) -> &ListedIdentity;
}

impl Listed for ListedIdentity {
    fn identity(&self) -> &ListedIdentity {
        self
    }
}

/// A listed device of one kind: the client handle `get_devices` built
/// for it, beside the identity it was listed under.
struct ListedDevice<D: ?Sized> {
    device: Arc<D>,
    identity: ListedIdentity,
}

impl<D: ?Sized> Listed for ListedDevice<D> {
    fn identity(&self) -> &ListedIdentity {
        &self.identity
    }
}

/// Why the device at a roster entry's `device_number` was not bound.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// The server lists no device of the kind at that position.
    NotListed,
    /// The device there lists an empty `UniqueID`, so a pin cannot be
    /// checked against it.
    Unverifiable { found_name: String },
    /// The device there lists a different `UniqueID`. `expected_at` is
    /// the position the pinned one is listed at instead, if any.
    Mismatch {
        found: ListedIdentity,
        expected_at: Option<usize>,
    },
    /// The device there is a driver's placeholder: its `UniqueID` has the
    /// device-claims placeholder form, and it holds the number for a
    /// device its driver cannot serve until it restarts or reloads. That is
    /// no device at all rather than another one, so it is not an identity
    /// refusal.
    Placeholder { found: ListedIdentity },
}

/// Pick the entry at `device_number` among `listed` — the server's
/// devices of one kind, in its listing order — and hold it to `pin`.
///
/// Without a pin, any listed device binds, whatever its `UniqueID`.
/// With one, only a device listing exactly that `UniqueID` binds, and
/// never a placeholder, which is refused as one before its `UniqueID` is
/// compared. The pin never moves the entry to another position, it only
/// names where the pinned device is listed.
fn select<'a, T: Listed>(
    listed: &'a [T],
    device_number: u32,
    pin: Option<&str>,
) -> Result<&'a T, Refusal> {
    let found = usize::try_from(device_number)
        .ok()
        .and_then(|index| listed.get(index))
        .ok_or(Refusal::NotListed)?;
    let Some(pin) = pin else {
        return Ok(found);
    };
    let identity = found.identity();
    if rusty_photon_doctor_checks::claims::is_placeholder_unique_id(&identity.unique_id) {
        return Err(Refusal::Placeholder {
            found: identity.clone(),
        });
    }
    if identity.unique_id.is_empty() {
        return Err(Refusal::Unverifiable {
            found_name: identity.name.clone(),
        });
    }
    if identity.unique_id == pin {
        return Ok(found);
    }
    Err(Refusal::Mismatch {
        found: identity.clone(),
        expected_at: listed
            .iter()
            .position(|other| other.identity().unique_id == pin),
    })
}

/// Read the server's listing and keep the devices of `C`'s kind, in
/// listing order: the one read that both establishing a session and
/// re-checking its pin make.
async fn list_of_kind<C: RosterEntry>(
    client: &Client,
) -> Result<Vec<ListedDevice<C::Device>>, String> {
    let devices = match tokio::time::timeout(GET_DEVICES_TIMEOUT, client.get_devices()).await {
        Ok(Ok(devices)) => devices,
        Ok(Err(e)) => return Err(format!("get_devices: {e}")),
        Err(_) => {
            return Err(format!(
                "get_devices: timeout after {GET_DEVICES_TIMEOUT:?}"
            ))
        }
    };
    Ok(devices
        .filter_map(C::of_kind)
        .map(|device| {
            let identity = ListedIdentity::of(device.as_ref());
            ListedDevice { device, identity }
        })
        .collect())
}

/// A device's ASCOM `Name` read as the session's cached fact: what each
/// frame records as the device's name (rp.md § Rig state). `None` when
/// the read failed, and for a blank name, which names nothing.
pub(super) fn reported_name(id: &str, read: ascom_alpaca::ASCOMResult<String>) -> Option<String> {
    match read {
        Ok(name) if !name.trim().is_empty() => Some(name),
        Ok(_) => {
            debug!(
                id,
                "device reports a blank Name; frames will record no name for it"
            );
            None
        }
        Err(e) => {
            debug!(id, error = %e, "Name unavailable at session-establish time; frames will record no name for the device");
            None
        }
    }
}

/// Locate the roster entry's device on its Alpaca server, hold it to the
/// entry's identity pin, and switch it on: the shared routine behind
/// every kind's startup connect and the reconnect supervisor's
/// re-establish.
///
/// `budget` is how many attempts the routine makes ([`ConnectBudget`]).
/// A device that is not listed, that lists another `UniqueID` than the
/// pin, or that is a driver's placeholder refusing `Connected = true`
/// ([`connect_refused`]), is a permanent outcome for this routine: no
/// in-routine retries, and the supervisor re-checks it on its next pass. A blank
/// listed `UniqueID` is ridden out by the in-routine retries instead (a
/// driver still filling in its listing can answer one for a moment), and
/// refused as unverifiable only when every attempt still lists it blank:
/// a pin that cannot be checked never binds. Nothing here actuates: the
/// listing is a read, and `Connected = true` is non-actuating by driver
/// contract (rp.md § Device Session Recovery).
pub(super) async fn establish_listed<C: RosterEntry>(
    config: &C,
    ca_cert_path: Option<&Path>,
    budget: ConnectBudget,
) -> Result<Arc<C::Device>, EstablishError> {
    let address = config.address();
    let client = build_alpaca_client(address.alpaca_url, address.auth, ca_cert_path)
        .map_err(|e| EstablishError::Failed(format!("failed to create Alpaca client: {e}")))?;
    let pin = address.unique_id.map(UniqueIdPin::as_str);

    let label = address.label();
    let blank_listings = AtomicU32::new(0);
    let established = retry_connect_attempt(&label, budget, |_attempt| async {
        let listed = match list_of_kind::<C>(&client).await {
            Ok(listed) => listed,
            Err(e) => return AttemptOutcome::Transient(e),
        };
        let (device, identity) = match select(&listed, address.device_number, pin) {
            Ok(entry) => (Arc::clone(&entry.device), entry.identity.clone()),
            Err(refusal @ Refusal::Unverifiable { .. }) => {
                blank_listings.fetch_add(1, Ordering::SeqCst);
                return AttemptOutcome::Transient(address.refusal(&refusal).to_string());
            }
            Err(refusal) => return AttemptOutcome::Permanent(address.refusal(&refusal)),
        };

        match device.set_connected(true).await {
            Ok(()) => AttemptOutcome::Ok((device, identity)),
            Err(e) => connect_refused(&label, &identity.unique_id, &e),
        }
    })
    .await;
    let (device, identity) = match established {
        Ok(bound) => bound,
        // Every attempt read the listing and found the pinned entry's
        // UniqueID blank: the pin cannot be checked, so it is an identity
        // refusal, not a plain failure.
        Err(EstablishError::Failed(message))
            if blank_listings.load(Ordering::SeqCst) == budget.attempts() =>
        {
            return Err(EstablishError::IdentityRefused(message));
        }
        Err(e) => return Err(e),
    };

    // Once per established session, and the line that shows which
    // physical device an entry is on, so it is worth default verbosity.
    let roster_id = address.id.unwrap_or("mount");
    let pinned = pin.is_some();
    info!(
        kind = address.kind,
        id = roster_id,
        alpaca_url = address.alpaca_url,
        device_number = address.device_number,
        device_name = %identity.name,
        unique_id = %identity.unique_id,
        pinned,
        "bound the roster entry to the device its Alpaca server lists at that number"
    );
    Ok(device)
}

/// What a reconnect pass found when it re-checked a live session's pin.
#[derive(Debug, PartialEq, Eq)]
pub enum PinCheck {
    /// The entry has no pin, or the device at its number still reports
    /// it.
    Holds,
    /// Another device, with another `UniqueID`, is listed at the entry's
    /// number: the live session's handle addresses a device the pin does
    /// not name.
    Refused(String),
    /// The listing could not be read, lists no device at the entry's
    /// number, lists one with a blank `UniqueID`, or lists a driver's
    /// placeholder there. The session was
    /// checked when it was established, and none of these is evidence of
    /// another device: a driver that is re-enumerating can answer a
    /// short or half-filled listing for a moment.
    Unchecked(String),
}

/// Re-check a pinned entry's live session against its server's
/// listing: the reconnect supervisor's healthy path, which otherwise
/// reads only `Connected`. A driver that restarts with its devices
/// reordered, followed by another client switching on the device now at
/// the entry's number, leaves `Connected` reading true through rp's
/// handle; only the listing shows the device changed.
///
/// An unpinned entry is not checked and costs no request. A read,
/// never a command.
pub(super) async fn check_pin<C: RosterEntry>(config: &C, ca_cert_path: Option<&Path>) -> PinCheck {
    let address = config.address();
    let Some(pin) = address.unique_id.map(UniqueIdPin::as_str) else {
        return PinCheck::Holds;
    };
    let client = match build_alpaca_client(address.alpaca_url, address.auth, ca_cert_path) {
        Ok(client) => client,
        Err(e) => return PinCheck::Unchecked(format!("failed to create Alpaca client: {e}")),
    };
    let listed = match list_of_kind::<C>(&client).await {
        Ok(listed) => listed,
        Err(e) => return PinCheck::Unchecked(e),
    };
    match select(&listed, address.device_number, Some(pin)) {
        Ok(_) => PinCheck::Holds,
        Err(refusal @ Refusal::Mismatch { .. }) => {
            PinCheck::Refused(address.refusal(&refusal).to_string())
        }
        Err(refusal) => PinCheck::Unchecked(address.refusal(&refusal).to_string()),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::routing::{get, put};
    use axum::{Json, Router};

    use super::*;
    use crate::equipment::alpaca::CONNECT_ATTEMPTS;
    use crate::equipment::test_support::spawn_stub;

    fn listed(entries: &[(&str, &str)]) -> Vec<ListedIdentity> {
        entries
            .iter()
            .map(|(name, unique_id)| ListedIdentity::new(name, unique_id))
            .collect()
    }

    /// The `rig2` pair after its power cycle: the guide camera now
    /// listed first.
    fn swapped_pair() -> Vec<ListedIdentity> {
        listed(&[
            ("QHY5III678M", "QHY5III678M-guide"),
            ("QHY600M", "QHY600M-imaging"),
        ])
    }

    // ----- reported_name ----------------------------------------------

    #[test]
    fn a_reported_name_is_kept_as_the_device_reports_it() {
        assert_eq!(
            reported_name("main-focuser", Ok("ZWO EAF".to_string())).unwrap(),
            "ZWO EAF"
        );
    }

    #[test]
    fn a_blank_or_unreadable_name_is_no_name() {
        for read in [
            Ok(String::new()),
            Ok("  ".to_string()),
            Err(ascom_alpaca::ASCOMError::NOT_IMPLEMENTED),
        ] {
            assert_eq!(
                reported_name("main-focuser", read.clone()),
                None,
                "{read:?}"
            );
        }
    }

    // ----- select: the decision, without HTTP ------------------------

    #[test]
    fn select_without_a_pin_binds_whatever_is_listed_there() {
        let pair = swapped_pair();
        assert_eq!(select(&pair, 0, None).unwrap().name, "QHY5III678M");
    }

    #[test]
    fn select_binds_a_pin_the_listed_device_reports() {
        let pair = swapped_pair();
        assert_eq!(
            select(&pair, 1, Some("QHY600M-imaging")).unwrap().name,
            "QHY600M"
        );
    }

    #[test]
    fn select_refuses_a_pin_the_listed_device_does_not_report_and_names_where_it_is() {
        let refusal = select(&swapped_pair(), 0, Some("QHY600M-imaging")).unwrap_err();
        assert_eq!(
            refusal,
            Refusal::Mismatch {
                found: ListedIdentity {
                    name: "QHY5III678M".to_string(),
                    unique_id: "QHY5III678M-guide".to_string(),
                },
                expected_at: Some(1),
            }
        );
    }

    #[test]
    fn select_refuses_a_pin_no_listed_device_reports() {
        let refusal = select(&swapped_pair(), 0, Some("QHY268M-gone")).unwrap_err();
        assert!(
            matches!(
                refusal,
                Refusal::Mismatch {
                    expected_at: None,
                    ..
                }
            ),
            "{refusal:?}"
        );
    }

    #[test]
    fn select_refuses_a_pin_against_an_empty_unique_id() {
        let devices = listed(&[("Anonymous", "")]);
        assert_eq!(
            select(&devices, 0, Some("QHY600M-imaging")).unwrap_err(),
            Refusal::Unverifiable {
                found_name: "Anonymous".to_string()
            }
        );
    }

    #[test]
    fn select_refuses_a_pin_against_a_blank_unique_id() {
        let devices = listed(&[("Anonymous", "  ")]);
        let refusal = select(&devices, 0, Some("QHY600M-imaging")).unwrap_err();
        assert!(
            matches!(refusal, Refusal::Unverifiable { .. }),
            "{refusal:?}"
        );
    }

    #[test]
    fn select_without_a_pin_binds_an_empty_unique_id() {
        let devices = listed(&[("Anonymous", "")]);
        assert_eq!(select(&devices, 0, None).unwrap().name, "Anonymous");
    }

    #[test]
    fn select_reports_a_missing_position_as_not_listed_pinned_or_not() {
        assert_eq!(
            select(&swapped_pair(), 2, None).unwrap_err(),
            Refusal::NotListed
        );
        assert_eq!(
            select(&swapped_pair(), 2, Some("QHY600M-imaging")).unwrap_err(),
            Refusal::NotListed
        );
    }

    /// A `UniqueID` differing only in case is a different device.
    #[test]
    fn select_compares_the_pin_case_sensitively() {
        let refusal = select(&swapped_pair(), 1, Some("qhy600m-imaging")).unwrap_err();
        assert!(matches!(refusal, Refusal::Mismatch { .. }), "{refusal:?}");
    }

    /// A driver that pads its listed `UniqueID` can still be pinned, and
    /// the identity rp reports is the one a pin can carry.
    #[test]
    fn a_listed_unique_id_is_stripped_of_padding() {
        let identity = ListedIdentity::new("QHY600M", " QHY600M-imaging \t");
        assert_eq!(identity.unique_id, "QHY600M-imaging");
        let devices = vec![
            ListedIdentity::new("QHY5III678M", "QHY5III678M-guide"),
            identity,
        ];
        assert_eq!(
            select(&devices, 1, Some("QHY600M-imaging")).unwrap().name,
            "QHY600M"
        );
        let refusal = select(&devices, 0, Some("QHY600M-imaging")).unwrap_err();
        assert!(
            matches!(
                refusal,
                Refusal::Mismatch {
                    expected_at: Some(1),
                    ..
                }
            ),
            "{refusal:?}"
        );
    }

    #[test]
    fn select_refuses_a_placeholder_under_a_pin_as_one() {
        let devices = listed(&[(
            "SVBONY camera on p9 (placeholder)",
            "placeholder:svbony-camera:p9",
        )]);
        let refusal = select(&devices, 0, Some("SVBONY:SV605CC:noserial-0")).unwrap_err();
        assert!(
            matches!(refusal, Refusal::Placeholder { .. }),
            "{refusal:?}"
        );
        // Not even a pin naming the placeholder itself binds it.
        let refusal = select(&devices, 0, Some("placeholder:svbony-camera:p9")).unwrap_err();
        assert!(
            matches!(refusal, Refusal::Placeholder { .. }),
            "{refusal:?}"
        );
    }

    #[test]
    fn select_without_a_pin_leaves_a_placeholder_to_its_connect() {
        let devices = listed(&[("Main", "placeholder:svbony-camera:p9")]);
        assert_eq!(select(&devices, 0, None).unwrap().name, "Main");
    }

    // ----- refusal messages and their class --------------------------

    #[test]
    fn a_placeholder_under_a_pin_is_a_plain_failure_that_says_so() {
        let expected = pin("SVBONY:SV605CC:noserial-0");
        let refusal = select(
            &listed(&[("Main", "placeholder:svbony-camera:p9")]),
            0,
            Some(expected.as_str()),
        )
        .unwrap_err();
        assert_eq!(
            camera_address(Some(&expected)).refusal(&refusal),
            EstablishError::Failed(
                "camera at device_number 0 is \"Main\", a placeholder (UniqueID \
                 \"placeholder:svbony-camera:p9\") its driver serves until it restarts or \
                 reloads, not a device: its Description says why, and the next pass checks \
                 the pinned unique_id \"SVBONY:SV605CC:noserial-0\" again"
                    .to_string()
            )
        );
    }

    fn camera_address(pin: Option<&UniqueIdPin>) -> RosterAddress<'_> {
        RosterAddress {
            kind: "camera",
            id: Some("qhy600m"),
            alpaca_url: "http://127.0.0.1:1",
            device_number: 0,
            unique_id: pin,
            auth: None,
        }
    }

    fn pin(value: &str) -> UniqueIdPin {
        UniqueIdPin::try_new(value.to_string()).unwrap()
    }

    #[test]
    fn a_mismatch_names_both_identities_and_where_the_pinned_one_is_listed() {
        let expected = pin("QHY600M-imaging");
        let refusal = select(&swapped_pair(), 0, Some(expected.as_str())).unwrap_err();
        let error = camera_address(Some(&expected)).refusal(&refusal);
        assert_eq!(
            error,
            EstablishError::IdentityRefused(
                "camera at device_number 0 is \"QHY5III678M\" with UniqueID \
                 \"QHY5III678M-guide\", not the pinned unique_id \"QHY600M-imaging\"; \
                 refusing to connect it: \"QHY600M-imaging\" is listed at device_number 1 \
                 on this server; set this entry's device_number to 1 if the device moved"
                    .to_string()
            )
        );
    }

    #[test]
    fn a_mismatch_with_the_pin_listed_nowhere_says_so() {
        let expected = pin("QHY268M-gone");
        let refusal = select(&swapped_pair(), 0, Some(expected.as_str())).unwrap_err();
        let msg = camera_address(Some(&expected))
            .refusal(&refusal)
            .to_string();
        assert!(
            msg.ends_with("no camera on this server reports \"QHY268M-gone\""),
            "{msg}"
        );
    }

    #[test]
    fn an_unverifiable_pin_is_an_identity_refusal_that_says_why() {
        let expected = pin("QHY600M-imaging");
        let refusal =
            select(&listed(&[("Anonymous", "")]), 0, Some(expected.as_str())).unwrap_err();
        assert_eq!(
            camera_address(Some(&expected)).refusal(&refusal),
            EstablishError::IdentityRefused(
                "camera at device_number 0 (\"Anonymous\") reports an empty UniqueID, so the \
                 pinned unique_id \"QHY600M-imaging\" cannot be verified; refusing to connect it"
                    .to_string()
            )
        );
    }

    /// "Not listed" is no identity refusal, pinned or not: a missing
    /// position is a plain failure with the not-found wording.
    #[test]
    fn a_missing_position_is_a_plain_failure_with_the_not_found_wording() {
        assert_eq!(
            camera_address(None).refusal(&Refusal::NotListed),
            EstablishError::Failed("camera at index 0 not found on Alpaca server".to_string())
        );
    }

    #[test]
    fn the_label_names_the_kind_and_the_roster_id() {
        assert_eq!(camera_address(None).label(), "camera qhy600m");
        let mount = RosterAddress {
            kind: "mount",
            id: None,
            ..camera_address(None)
        };
        assert_eq!(mount.label(), "mount");
    }

    // ----- establish_listed and check_pin against a stub server ------

    fn ok_envelope() -> Json<serde_json::Value> {
        Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""}))
    }

    /// The `rig2` pair after its power cycle, served by one stub: the
    /// guide camera listed first, the imaging camera second, its
    /// `UniqueID` padded the way a careless driver might list it. Every
    /// `Connected = true` either camera receives is counted.
    async fn swapped_pair_server(
        connects: Arc<AtomicU32>,
    ) -> crate::equipment::test_support::AlpacaStub {
        let connect0 = Arc::clone(&connects);
        let connect1 = connects;
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {"DeviceName": "QHY5III678M", "DeviceType": "Camera",
                             "DeviceNumber": 0, "UniqueID": "QHY5III678M-guide"},
                            {"DeviceName": "QHY600M", "DeviceType": "Camera",
                             "DeviceNumber": 1, "UniqueID": " QHY600M-imaging "}
                        ],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/camera/0/connected",
                put(move || {
                    let connects = Arc::clone(&connect0);
                    async move {
                        connects.fetch_add(1, Ordering::SeqCst);
                        ok_envelope()
                    }
                }),
            )
            .route(
                "/api/v1/camera/1/connected",
                put(move || {
                    let connects = Arc::clone(&connect1);
                    async move {
                        connects.fetch_add(1, Ordering::SeqCst);
                        ok_envelope()
                    }
                }),
            );
        spawn_stub(app).await
    }

    fn camera_config(
        id: &str,
        url: &str,
        device_number: u32,
        pin: Option<&str>,
    ) -> config::CameraConfig {
        config::CameraConfig {
            id: id.to_string(),
            name: String::new(),
            alpaca_url: url.to_string(),
            device_type: String::new(),
            device_number,
            unique_id: pin.map(|p| UniqueIdPin::try_new(p.to_string()).unwrap()),
            cooler_targets_c: Vec::new(),
            cooler_max_delta_c: None,
            dark_exposures: crate::config::DarkExposures::default(),
            gain: None,
            offset: None,
            readout_time_estimate: None,
            wedge_check: true,
            readout_modes: Vec::new(),
            sensor_width_px: None,
            sensor_height_px: None,
            pixel_size_x_um: None,
            pixel_size_y_um: None,
            max_bin_x: None,
            max_bin_y: None,
            auth: None,
        }
    }

    /// The swap the pin guards against on `rig2`: the pinned imaging
    /// camera's number now lists the guide camera. The connect is refused
    /// as an identity refusal before `Connected = true` reaches either
    /// camera, and the error names where the pinned camera is listed now.
    #[tokio::test]
    async fn a_swapped_camera_is_refused_without_being_switched_on() {
        let connects = Arc::new(AtomicU32::new(0));
        let stub = swapped_pair_server(Arc::clone(&connects)).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));

        let err = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap_err();

        assert!(err.is_identity_refusal(), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("\"QHY5III678M-guide\""), "{msg}");
        assert!(
            msg.contains("set this entry's device_number to 1"),
            "the error must name where the pinned camera is listed: {msg}"
        );
        assert_eq!(
            connects.load(Ordering::SeqCst),
            0,
            "a refused device must never be switched on"
        );
    }

    /// A pinned entry whose number holds a placeholder is refused once, as
    /// a plain failure, before `Connected = true` reaches the placeholder.
    #[tokio::test]
    async fn a_pinned_entry_meets_a_placeholder_without_switching_it_on() {
        let connects = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&connects);
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {"DeviceName": "Main", "DeviceType": "Camera",
                             "DeviceNumber": 0, "UniqueID": "placeholder:svbony-camera:p9"}
                        ],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/camera/0/connected",
                put(move || {
                    let connects = Arc::clone(&counted);
                    async move {
                        connects.fetch_add(1, Ordering::SeqCst);
                        ok_envelope()
                    }
                }),
            );
        let stub = spawn_stub(app).await;
        let config = camera_config("main", &stub.url(), 0, Some("SVBONY:SV605CC:noserial-0"));

        let err = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap_err();

        assert!(!err.is_identity_refusal(), "{err:?}");
        assert!(err.to_string().contains("a placeholder"), "{err}");
        assert_eq!(
            connects.load(Ordering::SeqCst),
            0,
            "a placeholder must never be switched on under a pin"
        );
    }

    #[tokio::test]
    async fn a_pinned_camera_at_its_own_number_binds() {
        let connects = Arc::new(AtomicU32::new(0));
        let stub = swapped_pair_server(Arc::clone(&connects)).await;
        let config = camera_config("qhy600m", &stub.url(), 1, Some("QHY600M-imaging"));

        let camera = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap();

        assert_eq!(
            ListedIdentity::of(camera.as_ref()).unique_id,
            "QHY600M-imaging"
        );
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// Without a pin the entry binds whatever its number lists — the
    /// behaviour the pin exists to guard against, kept for unpinned
    /// entries.
    #[tokio::test]
    async fn an_unpinned_camera_binds_whatever_its_number_lists() {
        let connects = Arc::new(AtomicU32::new(0));
        let stub = swapped_pair_server(Arc::clone(&connects)).await;
        let config = camera_config("qhy600m", &stub.url(), 0, None);

        let camera = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap();

        assert_eq!(ListedIdentity::of(camera.as_ref()).name, "QHY5III678M");
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// A third-party server may list the kind in the lower-case path
    /// spelling (`"camera"`) rather than the `PascalCase` our servers and
    /// `OmniSim` write; the entry is of the kind all the same, and binds.
    #[tokio::test]
    async fn a_camera_listed_in_lower_case_binds() {
        let connects = Arc::new(AtomicU32::new(0));
        let connect0 = Arc::clone(&connects);
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {"DeviceName": "QHY600M", "DeviceType": "camera",
                             "DeviceNumber": 0, "UniqueID": "listed-in-lower-case"}
                        ],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/camera/0/connected",
                put(move || {
                    let connects = Arc::clone(&connect0);
                    async move {
                        connects.fetch_add(1, Ordering::SeqCst);
                        ok_envelope()
                    }
                }),
            );
        let stub = spawn_stub(app).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("listed-in-lower-case"));

        let camera = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap();

        assert_eq!(
            ListedIdentity::of(camera.as_ref()).unique_id,
            "listed-in-lower-case"
        );
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// A third-party server may leave `ErrorNumber` and `ErrorMessage` out
    /// of its responses (Starfront's site devices do, and list their kind
    /// in lower case besides); a response without them is a success, so
    /// the entry binds.
    #[tokio::test]
    async fn a_camera_whose_server_omits_the_error_fields_binds() {
        let connects = Arc::new(AtomicU32::new(0));
        let connect0 = Arc::clone(&connects);
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {"DeviceName": "Building", "DeviceType": "camera",
                             "DeviceNumber": 1, "UniqueID": "no-error-fields"}
                        ],
                        "ClientTransactionID": 1,
                        "ServerTransactionID": 1
                    }))
                }),
            )
            .route(
                "/api/v1/camera/1/connected",
                put(move || {
                    let connects = Arc::clone(&connect0);
                    async move {
                        connects.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "ClientTransactionID": 2,
                            "ServerTransactionID": 2
                        }))
                    }
                }),
            );
        let stub = spawn_stub(app).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("no-error-fields"));

        let camera = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap();

        assert_eq!(
            ListedIdentity::of(camera.as_ref()).unique_id,
            "no-error-fields"
        );
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// The equipment status names the device each live entry is bound
    /// to, and nothing for an entry that is not — here one refused by
    /// its pin.
    #[tokio::test]
    async fn the_status_names_the_device_each_entry_is_bound_to() {
        let stub = swapped_pair_server(Arc::new(AtomicU32::new(0))).await;
        let url = stub.url();
        let equipment = config::EquipmentConfig {
            cameras: vec![
                camera_config("guide", &url, 0, None),
                camera_config("imaging", &url, 0, Some("QHY600M-imaging")),
            ],
            ..Default::default()
        };
        let registry = crate::equipment::EquipmentRegistry::new(&equipment, None).await;

        let status = serde_json::to_value(registry.status()).unwrap();
        assert_eq!(
            status["cameras"],
            serde_json::json!([
                {"id": "guide", "connected": true, "held_out": false,
                 "device_name": "QHY5III678M", "unique_id": "QHY5III678M-guide"},
                {"id": "imaging", "connected": false, "held_out": false,
                 "device_name": null, "unique_id": null}
            ])
        );
    }

    /// A dead session's stale handle still names the device it was
    /// built for, but rp is no longer bound to it, so it reports none.
    #[tokio::test]
    async fn a_dead_session_reports_no_bound_identity() {
        let stub = swapped_pair_server(Arc::new(AtomicU32::new(0))).await;
        let config = camera_config("qhy600m", &stub.url(), 1, None);
        let camera = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap();
        let session: crate::equipment::DeviceSession<dyn Camera> =
            crate::equipment::DeviceSession::connected(camera);
        assert_eq!(
            session.bound_identity().unwrap().unique_id,
            "QHY600M-imaging"
        );

        session.mark_disconnected();
        assert_eq!(session.bound_identity(), None);
    }

    /// A refusal is permanent for the routine: one listing read, no
    /// in-routine retries with backoff (the supervisor's next pass is
    /// the retry).
    #[tokio::test]
    async fn a_refusal_is_not_retried_within_the_routine() {
        let reads = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&reads);
        let app = Router::new().route(
            "/management/v1/configureddevices",
            get(move || {
                let reads = Arc::clone(&counted);
                async move {
                    reads.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "Value": [{"DeviceName": "QHY5III678M", "DeviceType": "Camera",
                                   "DeviceNumber": 0, "UniqueID": "QHY5III678M-guide"}],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }
            }),
        );
        let stub = spawn_stub(app).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));

        let err = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap_err();

        assert!(err.is_identity_refusal(), "{err:?}");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_pin_holds_while_the_pinned_device_is_at_its_number() {
        let stub = swapped_pair_server(Arc::new(AtomicU32::new(0))).await;
        let config = camera_config("qhy600m", &stub.url(), 1, Some("QHY600M-imaging"));
        assert_eq!(check_pin(&config, None).await, PinCheck::Holds);
    }

    #[tokio::test]
    async fn check_pin_refuses_once_another_device_is_at_its_number() {
        let stub = swapped_pair_server(Arc::new(AtomicU32::new(0))).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));
        let PinCheck::Refused(msg) = check_pin(&config, None).await else {
            panic!("a swapped device must refuse the pin");
        };
        assert!(msg.contains("set this entry's device_number to 1"), "{msg}");
    }

    /// A listing with no device at the entry's number is no evidence of
    /// another device there (a re-enumerating driver can list short for
    /// a moment), so the session is left alone, as at establish.
    #[tokio::test]
    async fn check_pin_leaves_a_number_the_listing_lacks_unchecked() {
        let stub = swapped_pair_server(Arc::new(AtomicU32::new(0))).await;
        let config = camera_config("qhy600m", &stub.url(), 5, Some("QHY600M-imaging"));
        let check = check_pin(&config, None).await;
        assert!(
            matches!(check, PinCheck::Unchecked(_)),
            "a short listing must not refuse the pin: {check:?}"
        );
    }

    /// One camera at number 0 whose listed `UniqueID` is blank for the
    /// first `blank_reads` listing reads and `QHY600M-imaging` after
    /// that — a driver still filling in its listing. Counts the listing
    /// reads and the `Connected = true` requests it serves.
    async fn filling_in_server(
        blank_reads: u32,
        reads: Arc<AtomicU32>,
        connects: Arc<AtomicU32>,
    ) -> crate::equipment::test_support::AlpacaStub {
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(move || {
                    let reads = Arc::clone(&reads);
                    async move {
                        let read = reads.fetch_add(1, Ordering::SeqCst);
                        let unique_id = if read < blank_reads {
                            ""
                        } else {
                            "QHY600M-imaging"
                        };
                        Json(serde_json::json!({
                            "Value": [{"DeviceName": "QHY600M", "DeviceType": "Camera",
                                       "DeviceNumber": 0, "UniqueID": unique_id}],
                            "ErrorNumber": 0,
                            "ErrorMessage": ""
                        }))
                    }
                }),
            )
            .route(
                "/api/v1/camera/0/connected",
                put(move || {
                    let connects = Arc::clone(&connects);
                    async move {
                        connects.fetch_add(1, Ordering::SeqCst);
                        ok_envelope()
                    }
                }),
            );
        spawn_stub(app).await
    }

    /// A listed device with a blank `UniqueID` cannot be checked against
    /// the pin, but it is no evidence of another device either, so a
    /// session verified at establish is kept.
    #[tokio::test]
    async fn check_pin_leaves_a_blank_listed_unique_id_unchecked() {
        let stub = filling_in_server(
            u32::MAX,
            Arc::new(AtomicU32::new(0)),
            Arc::new(AtomicU32::new(0)),
        )
        .await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));
        let check = check_pin(&config, None).await;
        assert!(
            matches!(check, PinCheck::Unchecked(_)),
            "a blank UniqueID must leave a live session's pin unchecked: {check:?}"
        );
    }

    /// A driver that lists the pinned device's `UniqueID` blank for a
    /// moment is ridden out by the in-routine retries: the next attempt
    /// finds it filled in and binds.
    #[tokio::test]
    async fn a_blank_listed_unique_id_is_ridden_out_by_the_retries() {
        let reads = Arc::new(AtomicU32::new(0));
        let connects = Arc::new(AtomicU32::new(0));
        let stub = filling_in_server(1, Arc::clone(&reads), Arc::clone(&connects)).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));

        let camera = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap();

        assert_eq!(
            ListedIdentity::of(camera.as_ref()).unique_id,
            "QHY600M-imaging"
        );
        assert_eq!(reads.load(Ordering::SeqCst), 2, "one blank read, one retry");
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// A `UniqueID` that every attempt still lists blank is an identity
    /// refusal: a pin that cannot be checked never binds, and the blank
    /// device is never switched on.
    #[tokio::test]
    async fn a_unique_id_listed_blank_on_every_attempt_is_an_identity_refusal() {
        let reads = Arc::new(AtomicU32::new(0));
        let connects = Arc::new(AtomicU32::new(0));
        let stub = filling_in_server(u32::MAX, Arc::clone(&reads), Arc::clone(&connects)).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));

        let err = establish_listed(&config, None, ConnectBudget::Full)
            .await
            .unwrap_err();

        assert!(err.is_identity_refusal(), "{err:?}");
        assert!(err.to_string().contains("empty UniqueID"), "{err}");
        assert_eq!(reads.load(Ordering::SeqCst), CONNECT_ATTEMPTS);
        assert_eq!(
            connects.load(Ordering::SeqCst),
            0,
            "a device whose pin cannot be checked must never be switched on"
        );
    }

    /// On a single attempt the one blank read is every attempt the
    /// routine makes, so it is refused as unverifiable after that read,
    /// as the full budget is after its last.
    #[tokio::test]
    async fn a_unique_id_listed_blank_on_a_single_attempt_is_an_identity_refusal() {
        let reads = Arc::new(AtomicU32::new(0));
        let connects = Arc::new(AtomicU32::new(0));
        let stub = filling_in_server(u32::MAX, Arc::clone(&reads), Arc::clone(&connects)).await;
        let config = camera_config("qhy600m", &stub.url(), 0, Some("QHY600M-imaging"));

        let err = establish_listed(&config, None, ConnectBudget::Single)
            .await
            .unwrap_err();

        assert!(err.is_identity_refusal(), "{err:?}");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(connects.load(Ordering::SeqCst), 0);
    }

    /// An unpinned entry is never checked: pointed at a server that
    /// cannot be reached, it still holds, because no request is made.
    #[tokio::test]
    async fn check_pin_makes_no_request_for_an_unpinned_entry() {
        let config = camera_config("qhy600m", "http://127.0.0.1:1", 0, None);
        assert_eq!(check_pin(&config, None).await, PinCheck::Holds);
    }

    /// A listing that cannot be read is no evidence of a swap.
    #[tokio::test]
    async fn check_pin_leaves_an_unreadable_listing_unchecked() {
        let config = camera_config("qhy600m", "http://127.0.0.1:1", 0, Some("QHY600M-imaging"));
        let check = check_pin(&config, None).await;
        assert!(
            matches!(check, PinCheck::Unchecked(_)),
            "an unreachable server must leave the pin unchecked: {check:?}"
        );
    }
}
