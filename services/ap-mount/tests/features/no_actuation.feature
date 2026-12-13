@serial
Feature: No actuation on a start, a connect, a reconnect or a reload
  A start, a client's connect, a reconnect and a reload read the
  controller. A connect after a start that failed, the controller
  unreachable at the service's start, runs that start, and sends what a
  start sends. Beyond the reads (the handshake's and the poll's, the buffer
  clear and, on a connection that answers short, one :U#) the command log
  holds only the cell's frames: the watchdog's commands where the feed is
  armed, the guard's :RT9# for a tracking mount already past a limit, and
  the stop the cell names. On a GTO controller a stop can start the mount,
  since a quit ends a park and the mount tracks again, so each cell names
  its stops one by one.

  Each frame is checked against ap-gto-protocol's classification, never a
  list in the step: a command the driver gains is held to the contract by
  its class. In every cell no command that may end a park reaches a parked
  mount, and nothing writes the site, the time, a tracking rate or a
  park-off. Backlash, the guide rate and the meridian delay have no command
  in the set at all.

  The watchdog's commands are not captured, so watchdog.enabled true fails
  the load and no cell holds them yet. The uninitialized states rest on
  rig2's captured power-up replies (VCP4-P02-22).

  Scenario Outline: An event in the state <state> sends only the frames of its cell
    Given the configuration sets "transport.polling_interval" to "500ms"
    And the controller is "<state>"
    When the event "<event>" happens
    Then the frames from the event to two polling intervals after it are the cell's "<cell>"
    And no frame since the note ends the park of a parked mount
    And no frame since the note writes the site, the time, a tracking rate or a park-off

    Examples: Start
      | state                      | event  | cell                                 |
      | parked                     | start  | reads, watchdog                      |
      | unparked and tracking      | start  | reads, watchdog, guard               |
      | unparked and still         | start  | reads, watchdog                      |
      | slewing                    | start  | reads, watchdog                      |
      | moving                     | start  | reads, :Q#, watchdog                 |
      | uninitialized and tracking | start  | reads, :RT9#                         |
      | uninitialized and still    | start  | reads                                |
      | uninitialized and moving   | start  | reads, :Q#, then :RT9# if it tracks  |
      | uninitialized and parked   | start  | reads                                |

    Examples: Connect
      | state                      | event   | cell    |
      | parked                     | connect | nothing |
      | unparked and tracking      | connect | nothing |
      | unparked and still         | connect | nothing |
      | slewing                    | connect | nothing |
      | moving                     | connect | nothing |
      | uninitialized and tracking | connect | nothing |
      | uninitialized and still    | connect | nothing |
      | uninitialized and moving   | connect | nothing |
      | uninitialized and parked   | connect | nothing |

    Examples: Connect after a failed start
      | state                      | event                        | cell                                 |
      | parked                     | connect after a failed start | reads, watchdog                      |
      | unparked and tracking      | connect after a failed start | reads, watchdog, guard               |
      | unparked and still         | connect after a failed start | reads, watchdog                      |
      | slewing                    | connect after a failed start | reads, watchdog                      |
      | moving                     | connect after a failed start | reads, :Q#, watchdog                 |
      | uninitialized and tracking | connect after a failed start | reads, :RT9#                         |
      | uninitialized and still    | connect after a failed start | reads                                |
      | uninitialized and moving   | connect after a failed start | reads, :Q#, then :RT9# if it tracks  |
      | uninitialized and parked   | connect after a failed start | reads                                |

    Examples: Reconnect
      | state                      | event     | cell                       |
      | parked                     | reconnect | reads, watchdog            |
      | unparked and tracking      | reconnect | reads, watchdog, guard     |
      | unparked and still         | reconnect | reads, watchdog            |
      | slewing                    | reconnect | reads, watchdog            |
      | moving                     | reconnect | reads, watchdog            |
      | uninitialized and tracking | reconnect | reads, :RT9#               |
      | uninitialized and still    | reconnect | reads                      |
      | uninitialized and moving   | reconnect | reads, :RT9# if it tracks  |
      | uninitialized and parked   | reconnect | reads                      |

    Examples: Reload
      | state                      | event  | cell                                 |
      | parked                     | reload | reads, watchdog                      |
      | unparked and tracking      | reload | reads, watchdog, guard               |
      | unparked and still         | reload | reads, watchdog                      |
      | slewing                    | reload | reads, watchdog                      |
      | moving                     | reload | reads, :Q#, watchdog                 |
      | uninitialized and tracking | reload | reads, :RT9#                         |
      | uninitialized and still    | reload | reads                                |
      | uninitialized and moving   | reload | reads, :Q#, then :RT9# if it tracks  |
      | uninitialized and parked   | reload | reads                                |

  Scenario: A client's departure sends nothing to a tracking mount
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client disconnects
    And 2 polling intervals pass
    Then the controller received nothing but reads since the note
    And the controller is now "unparked and tracking"

  Scenario: A link that comes back with no park of the driver's in flight sends no park
    Given the controller is "unparked and still"
    And a running ap-mount service
    And the command log is noted
    When the link drops and comes back
    And 2 polling intervals pass
    Then the controller did not receive ":KA#" since the note
    And the controller did not receive ":Q#" since the note
