Feature: Activity stream
  /stream renders rp's real-time event stream as a narrative feed. The
  browser holds one SSE connection to the BFF's /stream/events proxy; the
  proxy holds one connection to rp's GET /api/events/subscribe, forwarding
  the browser's Last-Event-ID cursor to rp (a fresh page subscribes from 0,
  so rp's retained history replays into the feed) and translating each event
  envelope into named HTML fragments: an "event: feed" frame per envelope
  (its SSE id is the envelope's event_seq) plus the status-strip slot frames
  the event warrants. On rp connection loss the proxy pushes an "operation"
  slot fragment saying rp is unreachable and ends the stream, so the
  browser's EventSource reconnects with its cursor and the page self-heals.

  Scenario: The stream page declares the SSE wiring and the fold panel
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the stream page
    Then the page declares an SSE connection to "/stream/events"
    And the feed region prepends "feed" events
    And the fold panel polls "/stream/equipment" every 10 seconds

  Scenario: The front page is the activity stream
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the front page
    Then the page is the activity stream

  # rp's address in the BFF's config is loopback (127.0.0.1), which a browser
  # elsewhere would follow to itself: the link carries the host the browser
  # reached the BFF by, with rp's own port.
  Scenario: The navigation links rp's setup page at the host the browser used
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the stream page reached as "rig.local"
    Then the navigation links rp's setup page at "rig.local" on rp's port

  # pier-cam serves its own page, and the BFF never requests it: the browser
  # follows the link and answers pier-cam's own login there. Its address is a
  # loopback one here, so the link carries the host the browser reached the
  # BFF by, with pier-cam's port; its path ends in a slash, since the page's
  # own links are relative to it.
  Scenario: The navigation links pier-cam's page when the configuration names it
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp naming pier-cam's page at "http://127.0.0.1:11134"
    When I open the stream page reached as "rig.local"
    Then the navigation links pier-cam's page at "http://rig.local:11134/"

  Scenario: The navigation has no link to pier-cam's page when the configuration names none
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the stream page
    Then the navigation has no link to pier-cam's page

  # rp keeps no session, so the events a harness can provoke on an empty
  # roster are safety transitions: a stub safety monitor flipped unsafe and
  # back emits one safety_changed each.
  Scenario: Safety events arrive as rendered feed cards with the rp sequence as SSE id
    Given a running rp with a stub safety monitor and an empty roster
    And a BFF pointed at rp
    And a connected reader on the BFF event stream
    When the safety monitor reports unsafe on rp
    And the safety monitor reports safe again on rp
    Then a "feed" frame arrives whose card mentions "Safety: UNSAFE"
    And a "feed" frame arrives whose card mentions "Safety: SAFE"
    And every received "feed" frame carries a numeric SSE id

  Scenario: Reconnecting with a cursor replays only events after it
    Given a running rp with a stub safety monitor and an empty roster
    And a BFF pointed at rp
    And the safety monitor went unsafe and back to safe on rp
    And a connected reader on the BFF event stream
    And a "feed" frame arrives whose card mentions "Safety: SAFE"
    When I remember the highest received SSE id and reconnect with it as the cursor
    And the safety monitor reports unsafe on rp
    Then a "feed" frame arrives whose card mentions "Safety: UNSAFE"
    And every received "feed" frame carries an SSE id greater than the cursor

  Scenario: An unreachable rp yields the retry status frame and the stream ends
    Given a BFF pointed at an unreachable rp
    When I connect a reader to the BFF event stream
    Then an "operation" frame arrives mentioning "unreachable"
    And the event stream ends

