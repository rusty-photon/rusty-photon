//! Train lease tool category: `acquire_train_lease`,
//! `renew_train_lease`, `release_train_lease` and `list_train_leases`
//! (rp.md § Train Lease).
//!
//! The acquire reserves at once in the lease book, then takes the slot
//! of every camera and device the lease reserves, in id order. Each wait
//! races the call's cancellation and the lease's own end (a release, the
//! unsafe transition), and every slot goes into the lease as soon as it
//! is taken, so the lease's keeper gives back whatever the acquire got
//! whichever way it ends.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{tool, tool_router, RoleServer};
use schemars::JsonSchema;
use serde::Deserialize;
use tracing::debug;

use super::super::handler::McpHandler;
use super::super::inflight::Cancel;
use super::super::{tool_error, tool_success};
use crate::equipment::trains::TrainDeviceKind;
use crate::equipment::SlotGuard;
use crate::train_lease::{self, Lease, LeaseEnd, LeaseListing, LeasePlan, Terms, CAMERA};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AcquireTrainLeaseParams {
    /// A fresh id of the caller's choosing, 1 to 128 printable ASCII
    /// characters without spaces (a UUID will do). Pass it on every call
    /// the workflow makes on the lease's trains, the provider tools
    /// included, and to `renew_train_lease` and `release_train_lease`.
    pub lease_id: String,
    /// The optical trains the workflow works with, one or more: the
    /// lease holds them all or none.
    pub train_ids: Vec<String>,
    /// Claim the mount too, so no other caller slews, syncs, tracks,
    /// unparks, centres, guides or dithers. Omitted means `false`.
    #[serde(default)]
    pub claim_mount: bool,
    /// The idle window, as a humantime string (e.g. `"15m"`): the lease
    /// ends that long after its last call when it is not renewed.
    /// Omitted means `60s`; at most `1h`.
    #[serde(default, with = "humantime_serde")]
    #[schemars(with = "Option<String>")]
    pub idle: Option<Duration>,
    /// A label for refusals and the listing, such as `guide-darks`.
    /// Omitted reads `unnamed`.
    #[serde(default)]
    pub holder: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenewTrainLeaseParams {
    /// The id the lease was acquired under.
    pub lease_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReleaseTrainLeaseParams {
    /// The id the lease was acquired, or is being acquired, under: its
    /// holder's release.
    #[serde(default)]
    pub lease_id: Option<String>,
    /// The lease's handle, as `list_train_leases` shows it: an
    /// operator's force release.
    #[serde(default)]
    pub handle: Option<String>,
}

#[tool_router(router = tool_router_train_lease, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Take a workflow's train lease on the optical trains it works with, under a lease_id you name: every device of those trains, the cameras behind a device it holds, and the mount when claim_mount is set, granted whole or refused at once. Pass lease_id on every call the workflow makes on them; a call without it on what the lease holds is refused, naming the lease's handle and holder. Securing calls (park, abort_slew, stop_guiding, pause_guiding, close_cover, calibrator_off, start_warmup) pass every lease. Ends at release_train_lease, after its idle window (default 60s, at most 1h) with no call under it, at the unsafe transition, or at rp shutdown. An acquire that shares a device or the mount claim with another lease is refused at once, naming it. See docs/services/rp.md § Train Lease"
    )]
    pub(crate) async fn acquire_train_lease(
        &self,
        Parameters(params): Parameters<AcquireTrainLeaseParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let cancel = Cancel::from_context(&ctx);
        self.acquire_train_lease_inner(params, &cancel).await
    }

    /// Body of the `acquire_train_lease` MCP tool, split out so unit
    /// tests can pass a never-cancelled handle without constructing a
    /// real rmcp `RequestContext`.
    pub(crate) async fn acquire_train_lease_inner(
        &self,
        params: AcquireTrainLeaseParams,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        if let Err(e) = train_lease::check_lease_id(&params.lease_id) {
            return Ok(tool_error!("acquire_train_lease: {}", e));
        }
        let idle = params.idle.unwrap_or(train_lease::DEFAULT_IDLE);
        if let Err(e) = train_lease::check_idle(idle) {
            return Ok(tool_error!("acquire_train_lease: {}", e));
        }
        let mount = params.claim_mount && self.equipment.mount.is_some();
        let plan = match LeasePlan::for_trains(&self.trains, &params.train_ids, mount) {
            Ok(plan) => plan,
            Err(e) => return Ok(tool_error!("acquire_train_lease: {}", e)),
        };
        let holder = params
            .holder
            .filter(|holder| !holder.trim().is_empty())
            .unwrap_or_else(|| train_lease::UNNAMED_HOLDER.to_string());
        let terms = Terms { holder, idle };
        let acquiring = match self
            .leases
            .reserve(&params.lease_id, plan, terms, &self.trains)
        {
            Ok(acquiring) => acquiring,
            Err(e) => return Ok(tool_error!("acquire_train_lease: {}", e)),
        };
        if let Err(e) = self.take_lease_slots(acquiring.lease(), cancel).await {
            acquiring.lease().end(LeaseEnd::AcquireFailed);
            return Ok(tool_error!("acquire_train_lease: {}", e));
        }
        if let Err(end) = acquiring.lease().grant() {
            return Ok(tool_error!(
                "acquire_train_lease: lease '{}' ended before it was granted: {}",
                acquiring.lease().id,
                end.why()
            ));
        }
        // Granted: the acquire has returned, and the keeper may give
        // back whatever the lease holds once it ends.
        let lease = Arc::clone(acquiring.lease());
        drop(acquiring);
        Ok(tool_success!({
            "lease_id": lease.id,
            "handle": lease.handle,
            "trains": lease.plan.train_ids,
            "devices": lease.plan.devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            "cameras": lease.plan.cameras,
            "mount": lease.plan.mount,
            "idle": humantime::format_duration(lease.idle).to_string(),
            "holder": lease.holder,
        }))
    }

    #[tool(
        description = "Start a held train lease's idle window again without a call under it, for a workflow that waits between steps. A lease that is not held is refused with \"lease '<lease_id>' is not held: <why>\". See docs/services/rp.md § Train Lease"
    )]
    pub(crate) async fn renew_train_lease(
        &self,
        Parameters(params): Parameters<RenewTrainLeaseParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        match self.leases.renew(&params.lease_id) {
            Ok(idle) => Ok(tool_success!({
                "lease_id": params.lease_id,
                "idle": humantime::format_duration(idle).to_string(),
            })),
            Err(e) => Ok(tool_error!("renew_train_lease: {}", e)),
        }
    }

    #[tool(
        description = "End a train lease, or the acquire still waiting for it: by its lease_id, as its holder does, or by its handle, an operator's force release, after which the holder's next call is refused naming it. Name exactly one. Otherwise never an error: released is false for an id or a handle that holds nothing, and an id rp has not seen is remembered for an hour so a later acquire under it is refused. See docs/services/rp.md § Train Lease"
    )]
    pub(crate) async fn release_train_lease(
        &self,
        Parameters(params): Parameters<ReleaseTrainLeaseParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let released = match (params.lease_id, params.handle) {
            (Some(lease_id), None) => {
                if train_lease::check_lease_id(&lease_id).is_ok() {
                    self.leases.release(&lease_id)
                } else {
                    debug!(lease_id = ?lease_id, "release of an id no acquire could have named");
                    false
                }
            }
            (None, Some(handle)) => self.leases.force_release(&handle),
            (Some(_), Some(_)) | (None, None) => {
                return Ok(tool_error!(
                    "release_train_lease: name exactly one of lease_id and handle"
                ));
            }
        };
        Ok(tool_success!({ "released": released }))
    }

    #[tool(
        description = "List every live train lease by its handle, never by its id: its trains, whether it claims the mount, its holder's label, when it was granted (null while its acquire waits), when its last call ended (null before any), and whether a call under it is in flight. See docs/services/rp.md § Train Lease"
    )]
    pub(crate) async fn list_train_leases(&self) -> Result<CallToolResult, rmcp::ErrorData> {
        let leases: Vec<serde_json::Value> = self.leases.list().iter().map(listing_json).collect();
        Ok(tool_success!({ "leases": leases }))
    }
}

/// One lease as `list_train_leases` shows it.
fn listing_json(lease: &LeaseListing) -> serde_json::Value {
    let rfc3339 =
        |at: chrono::DateTime<chrono::Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    serde_json::json!({
        "handle": lease.handle,
        "trains": lease.trains,
        "mount": lease.mount,
        "holder": lease.holder,
        "granted_at": lease.granted_at.map(rfc3339),
        "last_call_at": lease.last_call_at.map(rfc3339),
        "in_flight": lease.in_flight,
    })
}

impl McpHandler {
    /// The acquire's slot waits (rp.md § Train Lease, "The acquire
    /// reserves at once"): the capture slot of every camera the lease
    /// reserves and the slot of every focuser, filter wheel and rotator
    /// it holds, in id order. A cover calibrator has no slot.
    async fn take_lease_slots(&self, lease: &Arc<Lease>, cancel: &Cancel) -> Result<(), String> {
        let plan = &lease.plan;
        let mut ids: Vec<(&'static str, &str)> = plan
            .cameras
            .iter()
            .map(|id| (CAMERA, id.as_str()))
            .chain(
                plan.devices
                    .iter()
                    .filter(|d| {
                        !matches!(
                            d.kind,
                            TrainDeviceKind::Camera | TrainDeviceKind::CoverCalibrator
                        )
                    })
                    .map(|d| (d.kind.name(), d.id.as_str())),
            )
            .collect();
        ids.sort_by(|a, b| a.1.cmp(b.1));
        for (kind, id) in ids {
            let slot = self.lease_slot(lease, cancel, kind, id).await?;
            lease.hold(slot);
        }
        Ok(())
    }

    /// Wait for the slot of one camera or device a lease takes.
    async fn lease_slot(
        &self,
        lease: &Lease,
        cancel: &Cancel,
        kind: &'static str,
        id: &str,
    ) -> Result<SlotGuard, String> {
        if kind == CAMERA {
            let camera = self
                .equipment
                .find_camera(id)
                .ok_or_else(|| format!("camera not found: {id}"))?;
            return lease_wait(lease, cancel, camera.capture_slot()).await;
        }
        let slot = match kind {
            "focuser" => self.equipment.find_focuser(id).map(|entry| &entry.slot),
            "filter wheel" => self
                .equipment
                .find_filter_wheel(id)
                .map(|entry| &entry.slot),
            _ => self.equipment.find_rotator(id).map(|entry| &entry.slot),
        }
        .ok_or_else(|| format!("{kind} not found: {id}"))?;
        lease_wait(lease, cancel, slot.take(kind, id)).await
    }
}

/// One of the acquire's waits, raced against the call's cancellation and
/// the lease's own end.
async fn lease_wait<T>(
    lease: &Lease,
    cancel: &Cancel,
    wait: impl Future<Output = T>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(cancel.error()),
        () = lease.ending().cancelled() => Err(format!(
            "lease '{}' ended before it was granted: {}",
            lease.id,
            lease.end_reason().map_or_else(|| "it ended".to_string(), |end| end.why())
        )),
        value = wait => Ok(value),
    }
}
