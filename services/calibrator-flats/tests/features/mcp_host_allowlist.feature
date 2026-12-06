Feature: The MCP endpoint's Host allowlist
  calibrator-flats's `/mcp` answers 403 Forbidden to a request whose Host header names
  an authority the provider is not reachable as, the standard defence
  against DNS rebinding a browser onto a locally bound server. Every name rp
  can be configured to dial the provider by is on the allowlist: loopback,
  the machine's hostname and LAN addresses, and the authority of
  `server.advertised_url`, which is how rp reaches the provider by the public
  name an ACME install gives it. The provider answers tools/list with no rp
  running, so the probe is one session-less 2026-07-28 request.

  Scenario: an MCP request addressed to loopback is served
    Given the provider is started on plain HTTP bound to all interfaces
    When an MCP request is sent to the provider with the Host header "127.0.0.1"
    Then the provider's MCP response status is 200

  Scenario: an MCP request addressed to the advertised public name is served
    Given the provider is started on plain HTTP bound to all interfaces advertising "https://calibrator-flats.rig.example.org:11170"
    When an MCP request is sent to the provider with the Host header "calibrator-flats.rig.example.org:11170"
    Then the provider's MCP response status is 200

  Scenario: an MCP request addressed to a public name the provider does not advertise is rejected
    Given the provider is started on plain HTTP bound to all interfaces
    When an MCP request is sent to the provider with the Host header "calibrator-flats.rig.example.org:11170"
    Then the provider's MCP response status is 403
