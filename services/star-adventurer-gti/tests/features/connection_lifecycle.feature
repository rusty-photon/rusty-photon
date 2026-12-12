Feature: Connection lifecycle
  The driver opens its transport at service startup and runs the
  initialisation handshake there, before the HTTP listener binds.
  `Connected = true` then acquires a session on the already-open
  transport, a refcount bump that puts no handshake on the wire;
  concurrent clients share the one transport. The port stays open across
  every disconnect and closes at service shutdown.

  A start that fails, as against a mount whose power is off, a device
  that is not a Sky-Watcher motor controller, or a mount that will not
  take the startup halt, does not end the service. It serves the mount as
  not connected, and each `Connected = true` runs the start again: while
  the mount stays away the connect answers `NOT_CONNECTED` naming the
  transport endpoint, and once the mount is powered it connects. The
  start a connect runs is the startup's own, the handshake and the halt;
  nothing in it moves the mount.

  Disconnect still aborts motion in progress and stops tracking, because
  that is the state the mount should be left in with nobody attached.
  Startup is that same no-client state reached from the other end, so the
  driver halts the mount on the way up for the reason it halts it on the
  way down.

  A reload (a setup-page save that changes a field) rebuilds the driver,
  not the mount. To a client it looks like a disconnect, and it keeps what a
  disconnect keeps: AtPark, because the encoders have not moved, and a
  SlewSettleTime the client set. Everything else starts afresh. A process
  restart keeps nothing.

  Scenario: Device starts disconnected
    Given a running star-adventurer service
    Then the device should be disconnected

  Scenario: A service started with the mount unpowered serves it as not connected
    Given a running star-adventurer service whose mount is unpowered
    Then the device should be disconnected

  Scenario Outline: A mount unpowered at start answers a request to <request> as not connected
    Given a running star-adventurer service whose mount is unpowered
    When I try to <request>
    Then the operation should fail with not-connected

    Examples:
      | request             |
      | read RightAscension |
      | abort the slew      |
      | park the mount      |
      | enable tracking     |

  Scenario: Connecting to an unpowered mount fails as not connected naming the port
    Given a running star-adventurer service whose mount is unpowered
    When I try to connect the device
    Then the operation should fail with not-connected
    And the error message should mention "/dev/mock"
    And the device should be disconnected

  Scenario: A mount powered after the service started connects on a client's connect
    Given a running star-adventurer service whose mount is unpowered
    When the mount is powered
    And I connect the device
    Then the device should be connected

  Scenario: The connect that starts a mount powered late sends only the handshake and the halt
    The connect runs the start the service could not: the handshake, then
    the :L1, :L2, :K1 halt before the transport is published. Every frame
    the mount receives is an inquiry, an axis initialisation or a stop;
    none of them starts motion.
    Given a running star-adventurer service whose mount is unpowered
    When the mount is powered
    And I connect the device
    Then the mount should have received startup commands in order:
      | command |
      | :e1     |
      | :f1     |
      | :f2     |
      | :F1     |
      | :F2     |
      | :a1     |
      | :a2     |
      | :b1     |
      | :g1     |
      | :g2     |
      | :j1     |
      | :j2     |
      | :L1     |
      | :L2     |
      | :K1     |
    And every command the mount has received should be one of:
      | prefix | meaning                          |
      | :e     | motor-board version inquiry      |
      | :f     | axis status inquiry              |
      | :F     | axis initialisation              |
      | :a     | counts-per-revolution inquiry    |
      | :b     | timer-frequency inquiry          |
      | :g     | high-speed-ratio inquiry         |
      | :j     | axis position inquiry            |
      | :L     | instant stop                     |
      | :K     | decelerating stop                |

  Scenario: Device connects successfully after handshake
    Given a running star-adventurer service
    When I connect the device
    Then the device should be connected

  Scenario: Startup runs the initialisation handshake in order
    The handshake belongs to service startup, not to Connected = true: the
    port opens eagerly at start and a later connect is a refcount bump on
    the already-open transport. The :e1 motor-board-version inquiry runs
    first so the driver can refuse to send mount-specific init commands to
    a device that isn't a Sky-Watcher motor controller.
    Given a running star-adventurer service
    Then the mount should have received startup commands in order:
      | command |
      | :e1     |
      | :F1     |
      | :F2     |
      | :a1     |
      | :a2     |
      | :b1     |
      | :g1     |
      | :g2     |
      | :j1     |
      | :j2     |

  Scenario: Startup halts the mount
    A driver does not get to assume the device it has just opened is idle.
    A reload builds a new transport and a restart keeps nothing at all, so
    a halt the previous lifecycle could not land is not remembered by
    anything in this one — but the mount is still doing whatever it was
    doing. The startup handshake is therefore followed by the same
    :L1, :L2, :K1 sequence a last-client disconnect issues. That the halt
    also precedes the *publish* — so no client can command the mount ahead
    of it — is not observable from here, since reading this log needs the
    listener the halt runs before; it is pinned in the shared crate by
    `a_cold_start_whose_safety_stop_misses_the_wire_does_not_serve`.
    Given a running star-adventurer service
    Then the mount should have received startup commands in order:
      | command |
      | :j2     |
      | :L1     |
      | :L2     |
      | :K1     |

  Scenario: A reload halts the mount again on its fresh conduit
    A reload tears the transport down and builds a new one, so the mount
    sees a second startup over the same link: the :F1 initialisation runs
    again, and the :L1, :L2, :K1 halt runs again behind it. That second
    halt is the one that matters — a shutdown whose link was already dead
    cannot land its own, and nothing in the new lifecycle remembers that
    it did not.
    Given a running star-adventurer service
    When the mount's setup page saves the description "Reloaded Mount"
    Then the reloaded service serves mount description "Reloaded Mount"
    And the mount should have been initialised and halted a second time

  Scenario: A parked mount is still parked after a reload
    The reload changes nothing the mount can see, so once a client
    connects again the mount still reads parked, and the parked interlock
    still refuses to start tracking.
    Given a running star-adventurer service
    And the device is parked
    When the mount's setup page saves the description "Reloaded Mount"
    And the reloaded service serves mount description "Reloaded Mount"
    And I connect the device
    Then AtPark should be true
    When I try to enable tracking
    Then the operation should fail with invalid-while-parked

  Scenario: A SlewSettleTime a client set survives a reload that changes the configured settle
    The client's value keeps winning over mount.settle_after_slew, even
    when the reload is the one that changed that field.
    Given a running star-adventurer service
    When I connect the device
    And I set SlewSettleTime to 7 seconds
    And the mount's setup page saves the description "Reloaded Mount" and a post-slew settle of 4 seconds
    And the reloaded service serves mount description "Reloaded Mount"
    And I connect the device
    Then SlewSettleTime should be 7 seconds

  Scenario: A park the reload interrupts is not reported parked
    The park is still sleeping out its 3 second settle when the reload
    lands, so it has not finished. The reload voids it, as a disconnect
    would, and the safety stop halts the mount where it stands; nothing
    left over from the old driver may mark the mount parked afterwards.
    The window outlasts the settle the voided park was waiting on.
    Given a star-adventurer service configured with a 3 second post-slew settle
    When I connect the device
    And I start parking the mount
    Then Slewing should be true
    When the mount's setup page saves the description "Reloaded Mount"
    And the reloaded service serves mount description "Reloaded Mount"
    And I connect the device
    Then AtPark should stay false for 5 seconds

  Scenario: Startup populates the parameter cache from handshake replies
    The cache is seeded by the startup handshake, not by a connect: the
    :a1 / :a2 / :b1 inquiries run once at start and a later
    Connected = true reuses what they cached.
    Given a mount that reports CPR 3628800 on the RA axis and 2903040 on the Dec axis
    And a mount that reports timer frequency 16000000
    And a running star-adventurer service
    Then the parameter cache should report CPR 3628800 on the RA axis
    And the parameter cache should report CPR 2903040 on the Dec axis
    And the parameter cache should report timer frequency 16000000

  Scenario: Disconnect after connect releases the transport
    Given a running star-adventurer service
    When I connect the device
    And I disconnect the device
    Then the device should be disconnected

  Scenario: Concurrent connects share one transport
    Given a running star-adventurer service
    When two clients connect the device
    Then the underlying transport should have been opened exactly once

  # Multi-client disconnect ref-counting is tested at
  # `crates/rusty-photon-shared-transport/tests/idempotent.rs::
  # close_returns_immediately_when_not_last_session` because BDD against
  # a single-process binary cannot drive two distinct ASCOM client
  # sessions through one device instance. Keeping the description here
  # so a reader has a pointer to the assertion.
  Scenario: The last disconnect leaves the device disconnected
    Given a running star-adventurer service
    When I connect the device
    And I disconnect the device
    Then the device should be disconnected

  Scenario: Disconnect aborts motion in progress
    Given a running star-adventurer service
    When I connect the device
    And the mount is slewing
    And I disconnect the device
    Then the mount should have received command :L1
    And the mount should have received command :L2
