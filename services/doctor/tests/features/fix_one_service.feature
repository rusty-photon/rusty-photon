Feature: Repair limited to named services — doctor --fix --service
  With --service, --fix writes only the named services' config files and
  certificate pairs, plus the CA and the observatory credential when they
  are absent. Every other service's file stays byte-identical, while the
  report still covers the whole install: findings on the others are
  reported with their fix plans and count toward the exit code. A named
  client follows what its target's file says now, so it can be wired
  without the target changing. A name no service has, or a service with no
  config file, refuses the whole run before anything is written.

  Scenario: --service wires the named service and leaves the other as it was
    Given a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    And a config file "dsd-fp2.json" containing:
      """
      { "server": { "port": 11119 } }
      """
    When I run doctor with --fix --service "ppba-driver" and --json
    Then the config file "ppba-driver.json" points its tls block at the pki pair for "ppba-driver"
    And the auth hash at "/server/auth/password_hash" in "ppba-driver.json" verifies against the credential file
    And the config file "dsd-fp2.json" is unchanged from what was staged
    And the pki file "dsd-fp2.pem" does not exist
    And the report contains a "warn" check named "tls.absent" for service "dsd-fp2"
    And the report contains a "warn" check named "auth.absent" for service "dsd-fp2"

  Scenario: --service repeats to name more than one service
    Given a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    And a config file "dsd-fp2.json" containing:
      """
      { "server": { "port": 11119 } }
      """
    And a config file "qhy-focuser.json" containing:
      """
      { "server": { "port": 11113 } }
      """
    When I run doctor with --fix --service "ppba-driver" --service "dsd-fp2" and --json
    Then the config file "ppba-driver.json" points its tls block at the pki pair for "ppba-driver"
    And the config file "dsd-fp2.json" points its tls block at the pki pair for "dsd-fp2"
    And the config file "qhy-focuser.json" is unchanged from what was staged

  Scenario: A check's own fix is applied to the named service only
    Given a config file "sentinel.json" containing:
      """
      { "server": { "port": 11114 }, "services": {} }
      """
    And a config file "ui-htmx.json" containing:
      """
      { "server": { "port": 11120 }, "drivers": {} }
      """
    When I run doctor with --fix --service "sentinel" and --json
    Then the config file "sentinel.json" has no value at "/services"
    And the config file "ui-htmx.json" is unchanged from what was staged

  Scenario: A named client is wired to a provisioned target whose file does not change
    Given a config file "zwo-camera.json" containing:
      """
      { "server": { "port": 11122 } }
      """
    And doctor has already run with --fix --service "zwo-camera"
    And a config file "pier-cam.json" containing:
      """
      { "server": { "port": 11173 }, "camera": { "alpaca_url": "http://localhost:11122" } }
      """
    When I run doctor with --fix --service "pier-cam" and --json
    Then the config file "pier-cam.json" has the string "https://localhost:11122" at "/camera/alpaca_url"
    And the config file "pier-cam.json" has "/ca_cert" pointing at the pki file "ca.pem"
    And the client password at "/camera/auth/password" in "pier-cam.json" verifies against the auth hash in "zwo-camera.json"
    And the config file "zwo-camera.json" is unchanged from what was staged
    And the pki file "credential" is unchanged

  Scenario: Wiring a target reports its unnamed client as broken without writing it
    Given a config file "rp.json" containing:
      """
      { "server": { "port": 11115 } }
      """
    And a config file "ui-htmx.json" containing:
      """
      { "server": { "port": 11120 }, "rp": { "base_url": "http://127.0.0.1:11115" } }
      """
    When I run doctor with --fix --service "rp" and --json
    Then the report contains a "fail" check named "joins.client-transport" for service "ui-htmx"
    And doctor exits with code 1
    And the config file "ui-htmx.json" is unchanged from what was staged

  Scenario: On an ACME install only the named service moves to the wildcard pair
    Given an acme.json for the domain "rig.example.com"
    And an ACME wildcard certificate pair expiring in 300 days
    And a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    And a config file "dsd-fp2.json" containing:
      """
      { "server": { "port": 11119 } }
      """
    When I run doctor with --fix --service "ppba-driver" and --json
    Then the config file "ppba-driver.json" has "/server/tls/cert" pointing at the pki file "acme-cert.pem"
    And the config file "dsd-fp2.json" is unchanged from what was staged
    And the pki file "ca.pem" does not exist

  Scenario: A second run for the same service applies nothing
    Given a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    And a config file "dsd-fp2.json" containing:
      """
      { "server": { "port": 11119 } }
      """
    And doctor has already run with --fix --service "ppba-driver"
    When I run doctor with --fix --service "ppba-driver" and --json
    Then the report records no applied fixes
    And the config file "ppba-driver.json" is unchanged from what was staged
    And the config file "dsd-fp2.json" is unchanged from what was staged
    And the pki file "credential" is unchanged

  Scenario: An unknown service name refuses the run before anything is written
    Given a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    When I run doctor with --fix --service "ppba-driver" --service "ppba-drivr" and --json
    Then doctor exits with code 2
    And stderr contains "no service is named ppba-drivr"
    And the config file "ppba-driver.json" is unchanged from what was staged
    And no pki directory exists

  Scenario: A service with no config file refuses the run before anything is written
    Given a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    When I run doctor with --fix --service "ppba-driver" --service "dsd-fp2" and --json
    Then doctor exits with code 2
    And stderr contains "dsd-fp2 has no config file"
    And the config file "ppba-driver.json" is unchanged from what was staged
    And the config file "dsd-fp2.json" does not exist
    And no pki directory exists

  Scenario: --service without --fix is a usage error
    Given a config file "ppba-driver.json" containing:
      """
      { "server": { "port": 11112 } }
      """
    When I run doctor with --service "ppba-driver" but without --fix
    Then doctor exits with code 2
    And stderr contains "--fix"
    And no pki directory exists
