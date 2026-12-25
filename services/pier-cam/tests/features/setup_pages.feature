Feature: pier-cam's setup page
  pier-cam configures itself on one page, /setup on its own listener,
  behind the same TLS and Basic Auth as its page and API: the shared setup
  crate's server page over pier-cam's configuration
  (docs/services/pier-cam.md, "The setup page"). pier-cam has no
  in-process reload, so a save takes effect at the next start, and the
  page names the fields waiting for it. A save never reaches the
  camera or its power box, and switches nothing: these scenarios name both
  at an address nothing answers on.

  Scenario: The page shows the configuration pier-cam runs with
    Given pier-cam is started for its setup page
    When I open the server setup page
    Then the response status is 200
    And the page shows an input named "site.latitude_degrees" with value "47.6062"
    And the page shows an input named "power.output" with value ""
    And the page shows an input named "camera.alpaca_url" with value "http://127.0.0.1:1"
    And the page shows an input named "camera.device_number" with value "0"
    And the page shows an input named "capture.interval" with value "1m"
    And the page shows an input named "video.qp" with value "34"

  Scenario: A camera address is saved and waits for the restart
    Given pier-cam is started for its setup page
    When I submit the server setup page setting "camera.alpaca_url" to "http://127.0.0.1:11122"
    Then the page reports the configuration was saved and "camera.alpaca_url" waits for the restart
    And the configuration file holds "http://127.0.0.1:11122" at "/camera/alpaca_url"
    When I open the server setup page
    Then the page names "camera.alpaca_url" as waiting for the restart

  # The form holds a number to the bounds its field's schema states, and
  # names the field it refuses.
  Scenario: A number outside its field's bounds is refused beside the field, the file untouched
    Given pier-cam is started for its setup page
    When I submit the server setup page setting "video.qp" to "9"
    Then the page answers 422 with the error "must be a whole number between 10 and 51" on "video.qp"
    And the configuration file has nothing at "/video"

  Scenario: A data directory pier-cam could not write to is refused beside the field
    Given pier-cam is started for its setup page
    When I submit the server setup page setting "data_dir" to a directory under a file
    Then the page answers 422 with the error "cannot be created" on "data_dir"

  Scenario: A refused save leaves no data directory behind
    Given pier-cam is started for its setup page
    When I submit the server setup page setting "video.qp" to "9" and "data_dir" to a directory that does not exist yet
    Then the page answers 422 with the error "must be a whole number between 10 and 51" on "video.qp"
    And the submitted data directory does not exist

  # A value the configuration refuses as it is read is refused before the
  # form knows which field it was, so it is named above the form, in a
  # message that names the field.
  Scenario Outline: A value the configuration refuses as it is read is named above the form
    Given pier-cam is started for its setup page
    When I submit the server setup page setting "<field>" to "<value>"
    Then the page reports the submitted values were rejected naming "<message>"
    And the configuration file has nothing at "/capture"

    Examples:
      | field                | value          | message                                                    |
      | capture.interval     | 2 parsecs      | capture.interval is not a duration                         |
      | camera.alpaca_url    | ftp://camera:1 | camera.alpaca_url must be an http:// or https:// URL       |
      | capture.exposure_max | 1m             | capture.exposure_max must be shorter than capture.interval |

  Scenario: An output is saved with its power box's address, and refused without it
    Given pier-cam is started for its setup page
    When I submit the server setup page setting "power.output" to "Pier Camera"
    Then the page reports the submitted values were rejected naming "power.alpaca_url must be set with power.output"
    And the configuration file has nothing at "/power"

  # The client credentials and the listener's TLS are edited in the file,
  # where doctor writes them, and a stored password never reaches the page.
  Scenario: The credentials and the listener's TLS stay in the file, their passwords off the page
    Given pier-cam is started for its setup page naming a camera and a power box whose servers take the username "observatory" and the password "hunter2"
    When I open the server setup page
    Then the page names "power.auth" as edited in the configuration file
    And the page names "camera.auth" as edited in the configuration file
    And the page names "server.tls" as edited in the configuration file
    And the setup page does not contain "hunter2"

  # A client's credential is bound to its server's address and to the CA
  # that verifies the server there: a page anyone reaching pier-cam can
  # save must not send a server's password to an address typed on it.
  Scenario: Moving the camera elsewhere asks before removing its credential, and keeps the power box's
    Given pier-cam is started for its setup page naming a camera and a power box whose servers take the username "observatory" and the password "hunter2"
    When I submit the server setup page setting "camera.alpaca_url" to "http://elsewhere.example:11122"
    Then the page asks to confirm removing "camera.auth"
    And the configuration file holds "observatory" at "/camera/auth/username"
    When I save the confirmation
    Then the page reports the configuration was saved and "camera.alpaca_url" waits for the restart
    And the page says "Removed from the file: camera.auth, since camera.alpaca_url changed"
    And the configuration file has nothing at "/camera/auth"
    And the configuration file holds "hunter2" at "/power/auth/password"

  Scenario: Moving the power box elsewhere asks before removing its credential, and keeps the camera's
    Given pier-cam is started for its setup page naming a camera and a power box whose servers take the username "observatory" and the password "hunter2"
    When I submit the server setup page setting "power.alpaca_url" to "http://elsewhere.example:11127"
    Then the page asks to confirm removing "power.auth"
    When I save the confirmation
    Then the page reports the configuration was saved and "power.alpaca_url" waits for the restart
    And the configuration file has nothing at "/power/auth"
    And the configuration file holds "hunter2" at "/camera/auth/password"

  Scenario: Trusting another CA asks before removing both credentials
    Given pier-cam is started for its setup page naming a camera and a power box whose servers take the username "observatory" and the password "hunter2"
    When I submit the server setup page setting "ca_cert" to the suite's CA certificate
    Then the page asks to confirm removing "power.auth"
    And the page asks to confirm removing "camera.auth"
    When I save the confirmation
    Then the page reports the configuration was saved and "ca_cert" waits for the restart
    And the configuration file has nothing at "/power/auth"
    And the configuration file has nothing at "/camera/auth"

  Scenario: A save that leaves the addresses and the CA keeps both credentials
    Given pier-cam is started for its setup page naming a camera and a power box whose servers take the username "observatory" and the password "hunter2"
    When I submit the server setup page setting "video.fps" to "25"
    Then the page reports the configuration was saved and "video.fps" waits for the restart
    And the configuration file holds "hunter2" at "/power/auth/password"
    And the configuration file holds "hunter2" at "/camera/auth/password"

  Scenario: The port the command line pins is shown pinned and never persisted
    Given pier-cam is started for its setup page with its port pinned by the command line
    When I open the server setup page
    Then the input named "server.port" shows the pinned port and is disabled
    When I submit the server setup page setting "server.port" to "11999"
    Then the page reports the configuration was saved and nothing changed
    And the configuration file holds 0 at "/server/port"

  Scenario: Behind pier-cam's own login the page asks for the credential
    Given pier-cam is started behind its own login for its setup page
    When I open the server setup page without a credential
    Then the response status is 401
    When I open the server setup page with the credential
    Then the response status is 200
    And the page does not contain the stored password hash

  Scenario: A save posted from another site is refused
    Given pier-cam is started for its setup page
    When I submit the server setup page from the origin "https://elsewhere.example" setting "camera.alpaca_url" to "http://127.0.0.1:11122"
    Then the response status is 403
    And the configuration file holds "http://127.0.0.1:1" at "/camera/alpaca_url"
