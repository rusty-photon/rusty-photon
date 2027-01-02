@serial
Feature: Deep-sky workflow document
  The shipped deep_sky.json drives a full night cycle against rp's real
  planner: open the imaging train's cover, which rp's unsafe transition
  closes and opens none again, then start cooling the camera
  (start_cooldown — idempotent, so a resume adopts the rung the cooler
  already holds), then a dispatch loop that asks
  get_next_target after every frame — while the planner names no target
  it stops guiding, parks the mount and closes the imaging train's
  cover, once, and asks again every no_target_wait, and the first pass
  that names a target after that opens the cover again; on a target
  change it unparks the mount and starts
  tracking unless it knows the mount unparked, slews,
  optionally auto-focuses and then plate-solve-centers, focusing first
  so the solves see sharp stars, optionally starts guiding; on a filter change that keeps the target it focuses through
  the new filter; on a pass that keeps the target once refocus_every
  frames have been taken since the last focus, it focuses before the
  frame; when guiding, on a pass that keeps the target once dither_every
  frames or dither_interval of exposure have been taken since the last
  dither, it dithers before the frame, so that no dither runs ahead of
  another target's slew, a park or the session's end; after a
  meridian flip rp makes, it focuses the
  imaging train again before imaging resumes, since the flip turns the
  train over; then, while rp's cooldown still runs (get_cooling_status),
  it takes no frame and asks the planner again 10 seconds later, so the
  acquisition overlaps the cooldown and no light frame is taken on a
  sensor on its way to a rung; then it captures one frame per pass, at the binning and in
  the readout mode, gain and offset its goal names, and records it via
  record_exposure. With centering on, rp plate-solves every light frame once it is written,
  while the next one exposes, and a frame whose pointing has drifted
  past recenter_arcsec from the target makes the next pass that keeps
  the target re-centre it, in place of a dither; a frame that does not
  solve re-centres nothing. The run ends at
  the max_frames budget, at dawn, or when every target's integration
  goal is met, stopping guiding, optionally parking, and, in a finally
  that runs however the run ends, warming the camera back up
  (start_warmup) and closing the imaging train's cover. The document
  is train-addressed: it takes a single train_id (the imaging train)
  and rp resolves the camera, filter wheel, and focuser through the
  train. Every focus of the imaging train is focus-model's focus_train,
  proxied by rp: the real provider runs beside rp in every scenario,
  its sweep for the imaging train configured to read the simulator's
  frames as starless. rp's guide_focus_degraded names the guiding
  train, and the document answers it with focus_train on that train,
  which sweeps the train's own focuser through the guide camera. The
  refocus rules that read exposure_complete read the imaging train's
  light frames alone, and the HFR rule holds each against a baseline:
  the first light frame measured after the last focus, or after the
  pass turned to another target, filter, exposure duration, binning or
  readout mode. Because
  the planner evaluates real ephemeris at
  wall-clock now, every scenario computes its observing site to fit the
  clock: an equatorial site at the anti-solar longitude is always in
  deep astronomical night, and celestial-equator targets placed by hour
  angle sink in the west and rise in the east at a constant 0.25
  degrees per minute — which makes "this target drops below its floor,
  or rises above it, in N seconds" exact. The dawn scenario
  flips the trick: a site 45 degrees west of the sub-solar longitude
  has a risen, still-climbing morning sun at any moment, so the planner
  answers end_of_session. The simulated mount
  is taught the same site (rp refuses a mount whose reported site
  disagrees with config) and synced onto the first target so document
  slews stay sub-degree.

  Exposure counts include every capture rp makes on the document's
  behalf: each center_on_target iteration captures one solving frame,
  and each focus_train sweep captures one frame per grid position, on
  top of the light frames the capture loop takes.

  Scenario: A full night cycle runs start to finish and parks the mount
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub plate solver echoing the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration      | 500ms |
      | max_frames     | 3     |
      | focus          | false |
      | centering      | true  |
      | park_on_finish | true  |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    And the blackboard is deleted within 10 seconds
    And the SSE stream should show exactly 1 "unpark_complete" event
    And the SSE stream should show exactly 1 "slew_complete" event
    And the SSE stream should show exactly 1 "centering_complete" event
    # 3 light frames + 1 centering solve frame (converged on iteration 1).
    And the SSE stream should show exactly 4 "exposure_complete" events
    And the SSE stream should show exactly 1 "park_complete" event

  # The cooldown watches the cooler for 15 seconds before it adopts a
  # rung; the acquisition and a 1 s frame take a few.
  Scenario: The light frames of a run on a warm camera wait for the cooler
    Given a running Alpaca simulator
    And the camera has cooler targets "-10" and a cooldown that watches it for 15 seconds
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 1s    |
      | max_frames        | 2     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 180 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 1 "cooler_stabilized" events
    And the SSE stream should show exactly 2 "exposure_complete" events
    And at least 2 "exposure_complete" events should follow the first "cooler_stabilized" on the stream

  # The simulator holds -30 only at full cooler power, so no rung is
  # reachable and rp switches the cooler off.
  Scenario: A run whose camera reaches no rung takes its light frames uncooled
    Given a running Alpaca simulator
    And the camera has cooler targets "-30" and a cooldown that watches it for 15 seconds
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 1s    |
      | max_frames        | 2     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 180 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 1 "cooler_unreachable" events
    And the SSE stream should show exactly 2 "exposure_complete" events
    And at least 2 "exposure_complete" events should follow the first "cooler_unreachable" on the stream

  Scenario: A light frame that drifts past recenter_arcsec re-centres the target once, at the next pass
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub plate solver that solves the first light frame 200 arcseconds from the first target and the rest on it
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 500ms |
      | max_frames        | 4     |
      | focus             | false |
      | centering         | true  |
      | recenter_arcsec   | 120   |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    And the run should report "complete"
    # rp solves every light frame in the background.
    And the SSE stream should show exactly 4 "frame_solved" events
    # The acquisition's centring, and one re-centre after the first
    # frame's solve; the frames after it solve on the target. The
    # re-centre moves the mount without a slew.
    And the SSE stream should show exactly 2 "centering_complete" events
    And at least 1 "centering_complete" event should follow the first "frame_solved" on the stream
    And the SSE stream should show exactly 1 "slew_complete" event

  Scenario: Light frames that drift less than recenter_arcsec re-centre nothing
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub plate solver that solves every light frame 30 arcseconds from the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 500ms |
      | max_frames        | 3     |
      | focus             | false |
      | centering         | true  |
      | recenter_arcsec   | 120   |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 3 "frame_solved" events
    And no "frame_solved" event on the stream should carry an error
    # The acquisition's centring alone.
    And the SSE stream should show exactly 1 "centering_complete" event

  Scenario: Light frames that do not solve re-centre nothing
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub plate solver that solves no light frame
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 500ms |
      | max_frames        | 3     |
      | focus             | false |
      | centering         | true  |
      | recenter_arcsec   | 120   |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    And the run should report "complete"
    # A trailed frame says nothing about where the mount points now.
    And the SSE stream should show exactly 3 "frame_solved" events
    And every "frame_solved" event on the stream should carry an error
    And the SSE stream should show exactly 1 "centering_complete" event

  Scenario: A closed cover on the imaging train is opened before the mount unparks and closed when the run ends
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And the simulator's cover starts closed
    And rp is running with a camera, a mount, the simulator's cover in the imaging train, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 500ms |
      | max_frames        | 1     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | true  |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 1 "open_cover_complete" event
    And at least 1 "unpark_complete" event should follow the first "open_cover_complete" on the stream
    # The run's finally closes the cover after the shutdown's park.
    And the SSE stream should show exactly 1 "close_cover_complete" event
    And at least 1 "close_cover_complete" event should follow the first "park_complete" on the stream
    And the simulator's cover should be closed

  Scenario: The planner's exposure plan drives the capture duration
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target whose exposure plan is a single unfiltered 2-second frame
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | max_frames     | 2     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # `exposure_duration` is deliberately not supplied: its default is 300s, so
    # the session can only finish this fast if the planner-returned 2s
    # plan is what reaches the camera.
    Then the run ends within 90 seconds
    And the SSE stream should show exactly 2 "exposure_complete" events

  Scenario: A session ends when the target's integration goal is met
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target whose integration goal is 2 unfiltered 2-second frames
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | max_frames     | 0     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # max_frames is 0 (no budget), so the session can only end through
    # rp's derived progress: each capture carries the pass's target and
    # frame_type: Light, so the frame lands in the target's directory,
    # and once the scan finds the 2-frame goal met the planner
    # eliminates the exhausted target and answers end_of_session.
    Then the run ends within 90 seconds
    And the SSE stream should show exactly 2 "exposure_complete" events
    And the SSE stream should show exactly 1 "slew_complete" event

  Scenario: A 2x2 goal is captured at 2x2, and the session ends when it is met
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target whose integration goal is 2 unfiltered 2-second frames binned "2x2"
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | max_frames     | 0     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # rp counts a frame toward a goal by the binning its file name
    # carries, so only frames captured at 2x2 meet this goal: frames taken
    # at capture's 1x1 default would leave it unmet, and the planner would
    # recommend the target until the run's timeout.
    Then the run ends within 90 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 2 "exposure_complete" events

  Scenario: A session started after dawn ends immediately with no frames
    Given a running Alpaca simulator
    And an observing site where the morning sun has risen and one planner target sits below its floor
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration      | 2s    |
      | max_frames     | 2     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # The planner sees a bright rising Sun and no viable target, so its
    # first answer is end_of_session and the document ends the session
    # before unparking, slewing or capturing anything: only an
    # acquisition unparks the mount.
    Then the run ends within 30 seconds
    And the SSE stream should show exactly 0 "unpark_complete" events
    And the SSE stream should show exactly 0 "slew_complete" events
    And the SSE stream should show exactly 0 "exposure_complete" events

  # The simulated rig acquires a target in seconds, and the sinking
  # target's floor is timed in seconds, so rp's planner is told so: with no
  # acquisition margin it judges a new target by its next frame alone,
  # where its 5-minute default would never let the sinker be acquired.
  Scenario: A target sinking below its altitude floor switches the dispatch loop to the next target
    Given a running Alpaca simulator
    And rp's planner allows "0s" for a new target's acquisition
    And an observing site where it is astronomical night and the first of two planner targets sinks below its floor after 120 seconds
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration      | 2s    |
      | max_frames     | 0     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # The first slew acquires the sinking target; the second acquires
    # the backup once the planner drops the first below its floor.
    Then a second "slew_complete" event should be observed within 300 seconds
    And at least 1 "exposure_complete" event should precede the second "slew_complete" on the stream
    And at least 1 "exposure_complete" event should follow the second "slew_complete" on the stream

  # No acquisition margin, for the reason above.
  Scenario: A run whose only target sets stops guiding and waits parked, then unparks to acquire the target that rises
    Given a running Alpaca simulator
    And rp's planner allows "0s" for a new target's acquisition
    And an observing site where it is astronomical night, the only viable planner target sinks below its floor after 60 seconds and a second rises above its floor after 90 seconds
    And the simulated mount matches the site and points at the first target
    And a stub guider in state "idle"
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 2s    |
      | max_frames        | 0     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | false |
      | guide             | true  |
      | no_target_wait    | 10s   |
    And an SSE client is watching rp's event stream
    When a run is started
    # Between the two the planner answers all_below_min_altitude: the
    # run stops guiding and parks rather than track the setting target,
    # and asks again every 10 seconds. The target that rises is acquired
    # in full, from an unpark, since the mount has left the sky.
    Then a second "slew_complete" event should be observed within 240 seconds
    And at least 1 "exposure_complete" event should precede the second "slew_complete" on the stream
    And at least 1 "exposure_complete" event should follow the second "slew_complete" on the stream
    # The wait parks once, however many passes it spans; park_on_finish
    # is off, so no other park comes.
    And the SSE stream should show exactly 1 "park_complete" event
    And at least 1 "park_complete" event should follow the first "guide_stopped" on the stream
    And the SSE stream should show exactly 2 "unpark_complete" events
    And at least 1 "unpark_complete" event should follow the first "park_complete" on the stream
    And the SSE stream should show exactly 2 "guide_settled" events

  # No acquisition margin, for the reason above.
  Scenario: A run whose only target left is crossing the meridian waits where the mount is, and acquires it once it is clear
    Given a running Alpaca simulator
    And rp's planner allows "0s" for a new target's acquisition
    And an observing site where it is astronomical night, the first planner target sinks below its floor after 60 seconds and a second, just past the meridian, is clear of it after 90 seconds
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 2s    |
      | max_frames        | 0     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | false |
      | no_target_wait    | 10s   |
    And an SSE client is watching rp's event stream
    When a run is started
    # The second target stands nearer the meridian, so only the wait for
    # it to clear the meridian makes the first one the run's first.
    # Between the two the planner answers meridian_crossing: the wait
    # lasts minutes at the most, so the mount stays where it is.
    Then a second "slew_complete" event should be observed within 240 seconds
    And at least 1 "exposure_complete" event should precede the second "slew_complete" on the stream
    And at least 1 "exposure_complete" event should follow the second "slew_complete" on the stream
    And the SSE stream should show exactly 0 "park_complete" events
    And the SSE stream should show exactly 1 "unpark_complete" event

  # No acquisition margin, for the reason above.
  Scenario: A run whose only target sets closes the cover for the wait, and opens it again before it unparks for the target that rises
    Given a running Alpaca simulator
    And rp's planner allows "0s" for a new target's acquisition
    And an observing site where it is astronomical night, the only viable planner target sinks below its floor after 60 seconds and a second rises above its floor after 90 seconds
    And the simulated mount matches the site and points at the first target
    And the simulator's cover starts open
    And rp is running with a camera, a mount, the simulator's cover in the imaging train, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 2s    |
      | max_frames        | 0     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | false |
      | no_target_wait    | 10s   |
    And an SSE client is watching rp's event stream
    When a run is started
    # The start finds the cover open and opens nothing. Between the two
    # targets the planner answers all_below_min_altitude: the run parks,
    # then closes the cover, once however many passes the wait spans.
    # The pass that names the target that rises opens the cover before
    # its acquisition unparks the mount.
    Then a second "slew_complete" event should be observed within 240 seconds
    And the SSE stream should show exactly 1 "park_complete" event
    And the SSE stream should show exactly 1 "close_cover_complete" event
    And at least 1 "close_cover_complete" event should follow the first "park_complete" on the stream
    And the SSE stream should show exactly 1 "open_cover_complete" event
    And at least 1 "open_cover_complete" event should follow the first "close_cover_complete" on the stream
    And the SSE stream should show exactly 2 "unpark_complete" events
    And at least 1 "unpark_complete" event should follow the first "open_cover_complete" on the stream
    And the simulator's cover should be open

  Scenario: The imaging train is refocused once the configured number of frames has been taken
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, a focuser, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration         | 500ms |
      | max_frames        | 3     |
      | focus             | true  |
      | refocus_every     | 2     |
      | refocus_hfr_factor | 0    |
      | centering         | false |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 180 seconds
    # One sweep at acquisition, and the frame-count refocus between
    # the second light frame and the third — both focus-model's
    # focus_train on the imaging train, proxied by rp. The pass counts
    # the frames itself, so when rp's exposure_complete of each frame
    # arrives does not move the refocus. rp's focus bracket emits
    # focus_started before forwarding the call, so the count holds
    # whether or not the fit succeeds against the simulator's starless
    # frames (the document try-wraps focus_train and continues on a
    # failed sweep).
    And the SSE stream should show exactly 2 "focus_started" events

  Scenario: The imaging train's light frames are measured by rp for the HFR rules, and frames of one star field refocus nothing
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, a focuser, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration         | 2s    |
      | max_frames                | 3     |
      | focus                     | true  |
      | refocus_every             | 0     |
      | refocus_hfr_factor        | 1.2   |
      | refocus_temperature_delta | 0     |
      | centering                 | false |
      | park_on_finish            | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # Each light frame's capture answers at download and names the HFR
    # rules' measurement policy, so rp measures the frame as it writes
    # it and emits frame_measured; the sweep's frames name no policy and
    # are not measured. rp measures one frame per camera at a time and
    # skips a frame written while an earlier one is still being
    # measured, which a runner slower to measure a frame than to take
    # the next does to some of the three. rp frees the camera for the
    # next frame before it emits frame_measured, so the stream tells a
    # skipped frame from a lost measurement (rp.md, Measuring the
    # frame). rp measures the run's last frame after the run has ended.
    # Whether rp's measurement finds a star in a simulator
    # frame is a coin flip (testing.md section 5.13): a frame with none
    # records no baseline, and the frames with some, all of the
    # simulator's one star field at one focuser position, measure
    # alike. Either way nothing refocuses. A steady HFR held against its
    # baseline, a degraded one and a measurement that comes a frame late
    # are pinned by the engine exec tests against scripted measurements.
    Then the run ends within 180 seconds
    And the run should report "complete"
    And each of the 3 light frames should be measured unless it was written while an earlier one was being measured
    # The acquisition's sweep alone: rp's focus bracket emits
    # focus_started whether or not the fit succeeds.
    And the SSE stream should show exactly 1 "focus_started" event

  Scenario: A filter change within a target's plan refocuses the imaging train
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target whose integration goals are 2 "Red" then 2 "Green" 1-second frames
    And the simulated mount matches the site and points at the first target
    And rp is running with a camera, a mount, a focuser, a filter wheel, and session-runner running the "deep_sky" workflow with parameters:
      | max_frames                | 0     |
      | focus                     | true  |
      | refocus_every             | 0     |
      | refocus_hfr_factor        | 0     |
      | refocus_temperature_delta | 0     |
      | centering                 | false |
      | park_on_finish            | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # The session ends through rp's derived progress once both goals
    # are met. The first filter change comes with the target's
    # acquisition, whose focus is the only one it gets; the second,
    # Red to Green on the same target, is followed by a focus of its
    # own. The refocus rules are off, so nothing else focuses.
    Then the run ends within 240 seconds
    And the SSE stream should show exactly 2 "filter_switch" events
    And the SSE stream should show exactly 2 "focus_started" events
    And at least 1 "focus_started" event should follow the second "filter_switch" on the stream

  # The simulated rig acquires a target in seconds, so rp's planner is
  # told so: with its 5-minute default it would hand out neither this
  # target nor the next scenario's, 45 seconds ahead of their transit.
  Scenario: A meridian flip rp reports due is acknowledged between exposures, and rp flips the mount
    Given a running Alpaca simulator
    And rp's planner allows "0s" for a new target's acquisition
    And an observing site where it is astronomical night with one planner target 45 seconds east of the meridian
    And the simulated mount matches the site and points at the first target
    And rp's meridian flip watch reads every 1000 ms
    # The acquisition lands on pier West, the target crosses the
    # meridian a little later, and the frame budget outlasts the
    # crossing and the flip.
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 2s    |
      | max_frames        | 50    |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | false |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 240 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 1 "meridian_flip_complete" event
    And no "meridian_flip_started" operation should start while a frame is exposing
    And at least 1 "exposure_complete" event should follow the first "meridian_flip_complete" on the stream
    And the simulated mount should report pier East

  Scenario: A completed meridian flip focuses the imaging train before imaging resumes
    Given a running Alpaca simulator
    And rp's planner allows "0s" for a new target's acquisition
    And an observing site where it is astronomical night with one planner target 45 seconds east of the meridian
    And the simulated mount matches the site and points at the first target
    And rp's meridian flip watch reads every 1000 ms
    And rp is running with a camera, a mount, a focuser, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration         | 2s    |
      | max_frames                | 50    |
      | focus                     | true  |
      | refocus_every             | 0     |
      | refocus_hfr_factor        | 0     |
      | refocus_temperature_delta | 0     |
      | centering                 | false |
      | park_on_finish            | false |
    And an SSE client is watching rp's event stream
    When a run is started
    # A flip turns the optical train over, which can shift its focus.
    # The acquisition focuses once; the flip rule focuses again after
    # rp reports the flip complete. The refocus rules are off, so
    # nothing else focuses.
    Then the run ends within 240 seconds
    And the run should report "complete"
    And the SSE stream should show exactly 1 "meridian_flip_complete" event
    And the SSE stream should show exactly 2 "focus_started" events
    And at least 1 "focus_started" event should follow the first "meridian_flip_complete" on the stream

  Scenario: A safety interruption pauses the session and the resumed run re-acquires the target
    Given a running Alpaca simulator
    And a safety monitor guards the session
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub plate solver echoing the first target
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration      | 2s    |
      | max_frames     | 4     |
      | focus          | false |
      | centering      | true  |
      | park_on_finish | false |
    And an SSE client is watching rp's event stream
    When a run is started
    And the deep-sky session has captured at least 2 frames
    And the safety monitor reports unsafe
    Then the run reports "paused" within 5 seconds
    And the run is paused for "safety"
    And the blackboard is kept
    When the safety monitor reports safe again
    Then the run reports "running" within 5 seconds
    And the blackboard is deleted within 120 seconds
    # Two acquisitions (initial + the re-acquisition the document
    # performs on params._recovery when the engine resumes by itself
    # after the safety pause) — that is the resume contract this
    # scenario pins.
    And the SSE stream should show exactly 2 "centering_complete" events
    # 4 light frames + 2 centering solve frames, plus at most one frame
    # whose exposure completed just before the safety abort landed.
    And the SSE stream should show between 6 and 7 "exposure_complete" events
    And the SSE stream should show exactly 2 "safety_changed" events

  Scenario: A guided session starts guiding after acquisition, dithers on cadence, and stops before parking
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub guider in state "idle"
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration      | 500ms |
      | max_frames     | 3     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | true  |
      | guide          | true  |
      | dither_every   | 2     |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    # Guiding starts once (one target, one acquisition), the one dither
    # lands between the second frame and the third, and guiding stops at
    # shutdown before the park.
    And the SSE stream should show exactly 1 "guide_settled" event
    And the SSE stream should show exactly 1 "dither_settled" event
    And the SSE stream should show exactly 1 "guide_stopped" event
    And the SSE stream should show exactly 1 "park_complete" event
    And no "dither_settled" operation should start while a frame is exposing
    And the stub guider should have received exactly 1 "/guiding/start" request
    And the stub guider should have received exactly 1 "/dither" request
    And the stub guider should have received exactly 1 "/guiding/stop" request

  Scenario: A guided session dithers once its frames add up to the dither interval
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    And a stub guider in state "idle"
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration | 500ms |
      | max_frames        | 3     |
      | focus             | false |
      | centering         | false |
      | park_on_finish    | true  |
      | guide             | true  |
      | dither_interval   | 1s    |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 120 seconds
    # Two 500 ms frames reach the interval, so the dither comes ahead of
    # the third, which starts the next interval.
    And the SSE stream should show exactly 3 "exposure_complete" events
    And the SSE stream should show exactly 1 "dither_settled" event
    And no "dither_settled" operation should start while a frame is exposing
    And the stub guider should have received exactly 1 "/dither" request

  Scenario: A guided session does not dither before it leaves a target
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with two planner targets whose integration goals are 2 unfiltered 2-second frames each
    And the simulated mount matches the site and points at the first target
    And a stub guider in state "idle"
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | max_frames     | 0     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | true  |
      | guide          | true  |
      | dither_every   | 2     |
    And an SSE client is watching rp's event stream
    When a run is started
    # Each target's second frame brings a dither due and meets its goal.
    # The pass after the first target's slews to the second, and the pass
    # after the second's ends the session, so neither dithers.
    Then the run ends within 120 seconds
    And the SSE stream should show exactly 4 "exposure_complete" events
    And the SSE stream should show exactly 2 "slew_complete" events
    And the stub guider should have received exactly 2 "/guiding/start" requests
    And the stub guider should have received exactly 0 "/dither" requests

  Scenario: A degraded guide focus walks a guiding train that shares no focuser
    Given a running Alpaca simulator
    And an observing site where it is astronomical night with one planner target
    And the simulated mount matches the site and points at the first target
    # The stub guider is idle and serves no guide frames until the
    # document starts guiding, so rp's watch degrades (2.0 -> 3.0)
    # only during the run — the engine's intake sees the event.
    And a stub guider in state "idle"
    And the stub guider serves the HFD script "2.0,3.0"
    And the stub guider has a focus watch of window 3 and poll interval "250ms"
    And a guiding train "guide" on the simulator's focuser
    And rp is running with a camera, a mount, and session-runner running the "deep_sky" workflow with parameters:
      | exposure_duration      | 2s    |
      | max_frames     | 8     |
      | focus          | false |
      | centering      | false |
      | park_on_finish | false |
      | guide          | true  |
    And an SSE client is watching rp's event stream
    When a run is started
    Then the run ends within 240 seconds
    # guide_focus_degraded fires the document's focus_train on the
    # guiding train, whose plan is its own focuser's step through the
    # guide camera; rp's focus bracket emits focus_started before it
    # forwards the call, which proves the wiring. focus is off, so no
    # acquisition sweep runs. Sweep success is deliberately not
    # asserted, and the document try-wraps the call.
    And the SSE stream should show at least 1 "guide_focus_degraded" events
    And at least 1 "focus_started" event should follow the first "guide_focus_degraded" on the stream
    # The watch degrades once: its cooldown is 10 minutes.
    And the SSE stream should show exactly 1 "focus_started" events
