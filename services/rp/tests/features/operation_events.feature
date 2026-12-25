@serial
Feature: Operation event envelopes
  Every blocking MCP operation emits a uniform event envelope: a
  `*_started` event at entry and a matching `*_complete` or `*_failed`
  event at exit, all sharing one `operation_id` so a consumer can
  correlate the triple. Each emission carries its own `event_id` and a
  monotonic `event_seq`; the start carries `started_at` and the end adds
  `ended_at` plus `elapsed_ms`. The `slew_started`, `park_started`,
  `move_focuser_started`, `exposure_started` and `centering_started`
  events carry the `predicted_duration_ms` / `max_duration_ms` deadline
  fields when the deadline can be predicted (as do `guide_started` and
  `dither_started` when a settle timeout is resolved), and omit them on
  the fallback path (e.g. a
  pre-read failure, or no mount configured for park); an operation rp
  sizes no deadline for always omits them. The exposure deadline
  is sized from the exposure duration plus the camera's
  `readout_time_estimate` (a built-in default when unset) and a readout
  headroom; rp does not enforce it (the camera driver does), so it always
  rides `exposure_started`.

  The slew deadline is sized from how far the mount's axes turn: the
  larger of the right ascension and declination moves, at
  `mount.slew_rate_arcsec_per_sec` (2°/s by default), plus the settle,
  with three times that as `max_duration_ms` and 30 s as its floor. A
  slew that can change pier side, because the target's hour angle or
  the driver's `DestinationSideOfPier` puts it on the other side, is
  sized for the flip: the right ascension axis turns half a turn less
  the difference in hour angle, and the declination axis goes over the
  pole above the site's horizon. With the mount on pier East at
  declination 20°, 30 minutes west of the meridian, a slew one hour of
  right ascension east crosses the meridian: 180° − 15° = 165° of right
  ascension travel against 180° − 2 × 20° = 140° over the pole, so the
  predicted duration is 165° at 2°/s, 82.5 s, and the deadline 247.5 s.
  The same slew west stays on pier East and travels 15°, so its
  deadline is the 30 s floor.

  The envelope adds to the body every event carries: the `event_id`,
  `event`, `timestamp`, and `payload` keys mean the same on an
  operation's events as on a point event, so the started payload
  carries the operation inputs and the complete payload its outcome.

  A cover move (`open_cover`, `close_cover`) names the resolved
  `calibrator_id` on every event of its triple, whether the call
  addressed the calibrator or its train, and its complete payload
  carries the cover `status` the tool returns. A cover move is bounded
  by a fixed ceiling, not a sized deadline, so its started event
  carries no deadline fields.

  An `exposure_complete` names the train its camera ends (`null` for a
  camera outside every train) and the capture's `frame_type` (`null`
  for an untyped capture), so a subscriber tells a train's light frames
  from a focus sweep's, a centring solve's and the guide camera's. An
  `exposure_started` names them too, and the slug the frame is filed
  under: the store's slug of the target the capture names, whatever case
  it was named in, and `null` for an untyped capture, so a subscriber
  can tell what a train is imaging as its frame starts.

  Scenario: Slew emits a started and complete event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "slew" operation
    And rp is running with a mount and the operation-event plugin
    And an MCP client connected to rp
    And the mount is unparked
    And the mount tracking is set to true
    When the operator slews to ra 10.6847 dec 41.2689
    Then the webhook delivers the "slew_started" event
    And the webhook delivers the "slew_complete" event
    And the "slew_started" and "slew_complete" events share one operation_id
    And the "slew_started" and "slew_complete" events have distinct event_ids
    And the "slew_complete" event has a higher event_seq than the "slew_started" event
    And the "slew_started" event carries a started_at timestamp
    And the "slew_complete" event carries ended_at and elapsed_ms
    And the "slew_started" event carries the deadline fields
    And the "slew_started" event payload includes "ra"
    And the "slew_complete" event payload includes "actual_ra"

  Scenario: A short slew across the meridian carries a deadline sized for the flip it makes
    Given a running Alpaca simulator
    And a webhook subscriber for the "slew" operation
    And rp is running with a mount at the simulator's site and the operation-event plugin
    And an MCP client connected to rp
    And the simulated mount slews onto pier East, to a point 30 minutes past the meridian
    When the operator slews the mount 1 hour of right ascension east of where it points
    Then the webhook delivers the "slew_started" event
    And the webhook delivers the "slew_complete" event
    And the "slew_started" event should carry a predicted_duration_ms of 82500, give or take 100
    And the "slew_started" event should carry a max_duration_ms of 247500, give or take 100
    And the simulated mount should report pier West

  Scenario: A slew that stays on its side of the pier keeps the floor deadline
    Given a running Alpaca simulator
    And a webhook subscriber for the "slew" operation
    And rp is running with a mount at the simulator's site and the operation-event plugin
    And an MCP client connected to rp
    And the simulated mount slews onto pier East, to a point 30 minutes past the meridian
    When the operator slews the mount 1 hour of right ascension west of where it points
    Then the webhook delivers the "slew_started" event
    And the webhook delivers the "slew_complete" event
    And the "slew_started" event should carry a max_duration_ms of 30000
    And the simulated mount should report pier East

  Scenario: Slew failure emits a started and failed event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "slew" operation
    And rp is running with a mount and the operation-event plugin
    And an MCP client connected to rp
    And the mount is unparked
    And the mount tracking is set to false
    When the operator slews to ra 10.6847 dec 41.2689
    Then the webhook delivers the "slew_started" event
    And the webhook delivers the "slew_failed" event
    And the "slew_started" and "slew_failed" events share one operation_id
    And the "slew_failed" event carries ended_at and elapsed_ms
    And the "slew_failed" event payload includes "error"

  Scenario: Park emits a started and complete event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "park" operation
    And rp is running with a mount and the operation-event plugin
    And an MCP client connected to rp
    And the mount is unparked
    And the mount tracking is set to true
    When the operator parks the mount
    Then the webhook delivers the "park_started" event
    And the webhook delivers the "park_complete" event
    And the "park_started" and "park_complete" events share one operation_id
    And the "park_complete" event has a higher event_seq than the "park_started" event
    And the "park_started" event carries the deadline fields

  Scenario: Sync emits a complete event with no started event
    Given a running Alpaca simulator
    And a webhook subscriber for the "sync_mount" operation
    And rp is running with a mount and the operation-event plugin
    And an MCP client connected to rp
    And the mount tracking is set to true
    When the operator syncs the mount to ra 5.0 dec 10.0
    Then the webhook delivers the "sync_mount_complete" event
    And the webhook delivers no "sync_mount_started" event
    And the "sync_mount_complete" event carries ended_at and elapsed_ms
    And the "sync_mount_complete" event payload includes "ra"

  Scenario: Unpark emits a started and complete event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "unpark" operation
    And rp is running with a mount and the operation-event plugin
    And an MCP client connected to rp
    When the operator unparks the mount
    Then the webhook delivers the "unpark_started" event
    And the webhook delivers the "unpark_complete" event
    And the "unpark_started" and "unpark_complete" events share one operation_id

  Scenario: Capture emits a started and complete exposure event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "exposure" operation
    And rp is running with a camera and the operation-event plugin
    And an MCP client connected to rp
    When the operator captures a 200 ms frame on camera "main-cam"
    Then the webhook delivers the "exposure_started" event
    And the webhook delivers the "exposure_complete" event
    And the "exposure_started" and "exposure_complete" events share one operation_id
    And the "exposure_started" event carries the deadline fields
    And the "exposure_started" event payload includes "camera_id"
    And the "exposure_complete" event payload includes "document_id"
    And the "exposure_complete" event payload includes "file_path"
    # The camera ends no train and the capture names no frame_type.
    And the "exposure_complete" event payload at "/train_id" should be the JSON null
    And the "exposure_complete" event payload at "/frame_type" should be the JSON null
    And the "exposure_started" event payload at "/train_id" should be the JSON null
    And the "exposure_started" event payload at "/frame_type" should be the JSON null
    And the "exposure_started" event payload at "/target" should be the JSON null

  Scenario: exposure_complete names the train a camera ends and the capture's frame_type
    Given a running Alpaca simulator
    And a webhook subscriber for the "exposure" operation
    And rp is running with a camera in an imaging train and the operation-event plugin
    And an MCP client connected to rp
    When the operator captures a 200 ms "Dark" frame on camera "main-cam"
    Then the webhook delivers the "exposure_complete" event
    And the "exposure_complete" event payload at "/train_id" should be the JSON "main"
    And the "exposure_complete" event payload at "/frame_type" should be the JSON "Dark"

  Scenario: exposure_started names the train, the frame type and the store's slug of a light frame's target as it starts
    Given a running Alpaca simulator
    And a webhook subscriber for the "exposure" operation
    And rp is running with a camera in an imaging train and the operation-event plugin
    And an MCP client connected to rp
    And the MCP client has added a target named "M33" at ra_hours 1.4642 dec_degrees 30.6602
    When the operator captures a 200 ms "Light" frame of the target "M33" on camera "main-cam"
    Then the webhook delivers the "exposure_started" event
    And the "exposure_started" event payload at "/train_id" should be the JSON "main"
    And the "exposure_started" event payload at "/frame_type" should be the JSON "Light"
    And the "exposure_started" event payload at "/target" should be the JSON "m33"

  Scenario: Move-focuser emits a started and complete event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "move_focuser" operation
    And rp is running with a focuser and the operation-event plugin
    And an MCP client connected to rp
    When the operator moves the focuser to position 25500
    Then the webhook delivers the "move_focuser_started" event
    And the webhook delivers the "move_focuser_complete" event
    And the "move_focuser_started" and "move_focuser_complete" events share one operation_id
    And the "move_focuser_started" event carries the deadline fields
    And the "move_focuser_started" event payload includes "focuser_id"
    And the "move_focuser_started" event payload includes "backlash_compensated"
    And the "move_focuser_complete" event payload includes "position"

  Scenario: Close-cover emits a started and complete event naming the resolved calibrator
    Given a running Alpaca simulator
    And a webhook subscriber for the "close_cover" operation
    And rp is running with a camera and a cover calibrator on the simulator in an imaging train
    And an MCP client connected to rp
    When the MCP client calls "close_cover" with train "main"
    Then the webhook delivers the "close_cover_started" event
    And the webhook delivers the "close_cover_complete" event
    And the "close_cover_started" and "close_cover_complete" events share one operation_id
    And the "close_cover_complete" event has a higher event_seq than the "close_cover_started" event
    And the "close_cover_started" event carries a started_at timestamp
    And the "close_cover_complete" event carries ended_at and elapsed_ms
    And the "close_cover_started" event reserves the deadline fields as absent
    And the "close_cover_started" event payload field "calibrator_id" should be "flat-panel"
    And the "close_cover_complete" event payload field "calibrator_id" should be "flat-panel"
    And the "close_cover_complete" event payload field "status" should be "closed"

  Scenario: Open-cover emits a started and complete event under one operation_id
    Given a running Alpaca simulator
    And a webhook subscriber for the "open_cover" operation
    And rp is running with a cover calibrator on the simulator
    And an MCP client connected to rp
    When the MCP client calls "close_cover" with calibrator "flat-panel"
    And the MCP client calls "open_cover" with calibrator "flat-panel"
    Then the tool call should succeed
    And the webhook delivers the "open_cover_started" event
    And the webhook delivers the "open_cover_complete" event
    And the "open_cover_started" and "open_cover_complete" events share one operation_id
    And the "open_cover_complete" event has a higher event_seq than the "open_cover_started" event
    And the "open_cover_started" event reserves the deadline fields as absent
    And the "open_cover_started" event payload field "calibrator_id" should be "flat-panel"
    And the "open_cover_complete" event payload field "status" should be "open"
