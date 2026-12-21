Feature: ui-htmx's setup page
  The BFF's own configuration is edited on its own /setup, the shared setup
  crate's server page over the BFF's config: the listening server, where rp
  is, where pier-cam's page is, which the navigation links, and the survey
  camera the targets inbox takes its survey image with
  (docs/services/ui-htmx.md, "Setup page"). The BFF has no in-process
  reload, so a save takes effect at the next start, and the page says how to
  restart. The page reads no rp: these scenarios point the BFF's rp block at
  an address nothing answers on.

  Scenario: The page shows where rp is
    Given ui-htmx is started on a temp config file for its setup page
    When I open the server setup page
    Then the response status is 200
    And the page shows an input named "rp.base_url" with value "http://127.0.0.1:1"

  Scenario: A changed rp address is saved and waits for the restart
    Given ui-htmx is started on a temp config file for its setup page
    When I submit the server setup page setting "rp.base_url" to "http://rig.local:11115"
    Then the page reports the configuration was saved and "rp.base_url" waits for the restart
    And the configuration file holds "http://rig.local:11115" at "/rp/base_url"

  Scenario: An rp address carrying credentials is refused, the file untouched
    Given ui-htmx is started on a temp config file for its setup page
    When I submit the server setup page setting "rp.base_url" to "http://obs:secret@127.0.0.1:11115"
    Then the page answers 422 with the error "must not carry credentials" on "rp.base_url"
    And the configuration file holds "http://127.0.0.1:1" at "/rp/base_url"

  # The navigation's link to pier-cam's page is optional: a file that names
  # no page holds no pier_cam block, and the page shows the field empty. A
  # save that names one starts the block, which the saved page names.
  Scenario: The address of pier-cam's page is saved and waits for the restart
    Given ui-htmx is started on a temp config file for its setup page
    When I open the server setup page
    Then the page shows an input named "pier_cam.url" with value ""
    When I submit the server setup page setting "pier_cam.url" to "https://rig.local:11134/"
    Then the page reports the configuration was saved and "pier_cam" waits for the restart
    And the configuration file holds "https://rig.local:11134/" at "/pier_cam/url"

  # A file may spell the unset block null, as it may the other optional
  # blocks: the BFF starts over it, naming no page, and the page saves an
  # address over it.
  Scenario: A configuration whose pier_cam block is null starts, and the page saves an address over it
    Given ui-htmx is started for its setup page on a configuration whose pier_cam block is null
    When I open the server setup page
    Then the response status is 200
    And the page shows an input named "pier_cam.url" with value ""
    When I submit the server setup page setting "pier_cam.url" to "https://rig.local:11134/"
    Then the page reports the configuration was saved and "pier_cam" waits for the restart
    And the configuration file holds "https://rig.local:11134/" at "/pier_cam/url"

  # The address is checked as the configuration is read, before the form
  # knows which field it was, so the refusal is named above the form, in a
  # message that names the field. A credential in it would reach every page
  # the navigation is drawn on.
  Scenario Outline: An address for pier-cam's page the configuration refuses is named above the form, the file untouched
    Given ui-htmx is started on a temp config file for its setup page
    When I submit the server setup page setting "pier_cam.url" to "<address>"
    Then the page reports the submitted values were rejected naming "<message>"
    And the configuration file has nothing at "/pier_cam"

    Examples:
      | address                           | message                                         |
      | ftp://rig.local:11134             | pier_cam.url must be an http:// or https:// URL |
      | http://obs:secret@rig.local:11134 | pier_cam.url must not carry credentials         |

  # The survey camera is optional too: a file that names none holds no
  # survey_camera block, and the page shows its address empty and its other
  # fields at their defaults. A save that names an address starts the block.
  Scenario: The survey camera's address is saved and waits for the restart
    Given ui-htmx is started on a temp config file for its setup page
    When I open the server setup page
    Then the page shows an input named "survey_camera.url" with value ""
    And the page shows an input named "survey_camera.device_number" with value "0"
    And the page shows an input named "survey_camera.timeout" with value "30s"
    When I submit the server setup page setting "survey_camera.url" to "http://127.0.0.1:11116"
    Then the page reports the configuration was saved and "survey_camera" waits for the restart
    And the configuration file holds "http://127.0.0.1:11116" at "/survey_camera/url"

  # Each of the block's keys is checked as the configuration is read, so a
  # refusal is named above the form, in a message that names the key.
  Scenario Outline: A survey camera setting the configuration refuses is named above the form, the file untouched
    Given ui-htmx is started on a temp config file for its setup page
    When I submit the server setup page setting "<field>" to "<value>"
    Then the page reports the submitted values were rejected naming "<message>"
    And the configuration file has nothing at "/survey_camera"

    Examples:
      | field                 | value                             | message                                              |
      | survey_camera.url     | ftp://rig.local:11116             | survey_camera.url must be an http:// or https:// URL |
      | survey_camera.url     | http://obs:secret@rig.local:11116 | survey_camera.url must not carry credentials         |
      | survey_camera.timeout | 5m                                | survey_camera.timeout must be from 1s to 120s        |

  # The credential the BFF presents to the survey camera is edited in the
  # file as rp's is, and bound to the camera's address the same way.
  Scenario: The credential the BFF presents to the survey camera stays in the file, its password off the page
    Given ui-htmx is started for its setup page presenting the survey camera the username "observatory" with the password "hunter2"
    When I open the server setup page
    Then the page names "survey_camera.auth" as edited in the configuration file
    And the setup page does not contain "hunter2"

  Scenario: Moving the survey camera elsewhere asks before removing the credential the BFF presented to it
    Given ui-htmx is started for its setup page presenting the survey camera the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "survey_camera.url" to "http://elsewhere.example:11116"
    Then the page asks to confirm removing "survey_camera.auth"
    When I save the confirmation
    Then the page reports the configuration was saved and "survey_camera" waits for the restart
    And the configuration file holds "http://elsewhere.example:11116" at "/survey_camera/url"
    And the page says "Removed from the file: survey_camera.auth, since survey_camera.url changed"
    And the configuration file has nothing at "/survey_camera/auth"

  # The credential the BFF presents to rp is an optional block the page does
  # not render: it is edited in the file, as the drivers' own rp credential
  # blocks are, and its password never reaches the page.
  Scenario: The credential the BFF presents to rp stays in the file, its password off the page
    Given ui-htmx is started for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I open the server setup page
    Then the page names "rp.auth" as edited in the configuration file
    And the setup page does not contain "hunter2"

  # The credential is bound to rp's address and to the CA that verifies rp
  # there: a page anyone reaching the BFF can save must not send rp's
  # password to a server typed on it. A save that would asks first. Behind
  # the BFF's own login it keeps the credential when its password is typed
  # again; a page behind no login offers no password box, since it must not
  # answer whether a guess matches the stored password.
  Scenario: Moving rp elsewhere asks before removing the credential the BFF presented to it
    Given ui-htmx is started for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "rp.base_url" to "http://elsewhere.example:11115"
    Then the page asks to confirm removing "rp.auth"
    And the configuration file holds "http://127.0.0.1:1" at "/rp/base_url"
    When I save the confirmation
    Then the page reports the configuration was saved and "rp.base_url" waits for the restart
    And the page says "Removed from the file: rp.auth, since rp.base_url changed"
    And the configuration file has nothing at "/rp/auth"

  Scenario: Trusting another CA for rp asks before removing the credential the BFF presented to it
    Given ui-htmx is started for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "rp.ca_cert_path" to "/etc/rusty-photon/ca.pem"
    Then the page asks to confirm removing "rp.auth"
    When I save the confirmation
    Then the page reports the configuration was saved and "rp.ca_cert_path" waits for the restart
    And the page says "Removed from the file: rp.auth, since rp.ca_cert_path changed"
    And the configuration file has nothing at "/rp/auth"

  Scenario: rp's password typed on the confirmation keeps the credential for the new address
    Given ui-htmx is started behind its own login for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "rp.base_url" to "http://rig.example:11115"
    And I save the confirmation typing "hunter2" as the password that keeps "rp.auth"
    Then the page reports the configuration was saved and "rp.base_url" waits for the restart
    And the configuration file holds "http://rig.example:11115" at "/rp/base_url"
    And the configuration file holds "hunter2" at "/rp/auth/password"

  Scenario: A wrong password on the confirmation is refused, the file untouched
    Given ui-htmx is started behind its own login for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "rp.base_url" to "http://elsewhere.example:11115"
    And I save the confirmation typing "not-it" as the password that keeps "rp.auth"
    Then the page answers 422 with the error "does not match the stored password" on "keep-credential:rp.auth"
    And the configuration file holds "http://127.0.0.1:1" at "/rp/base_url"
    And the configuration file holds "hunter2" at "/rp/auth/password"

  Scenario: Behind no login, the confirmation offers no password box
    Given ui-htmx is started for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "rp.base_url" to "http://elsewhere.example:11115"
    Then the page asks to confirm removing "rp.auth"
    And the page shows no input named "keep-credential:rp.auth"
    And the page says "This page asks for no login"

  # Installs an earlier doctor wired carry the sentinel block, and an
  # upgrade runs no doctor: the BFF starts over it, and a save drops it.
  Scenario: A configuration still carrying the retired sentinel block starts, and a save drops the block
    Given ui-htmx is started for its setup page on a configuration still carrying the retired sentinel block
    When I open the server setup page
    Then the response status is 200
    And the page shows no input named "sentinel.base_url"
    When I submit the server setup page setting "rp.base_url" to "http://rig.local:11115"
    Then the page reports the configuration was saved and "rp.base_url" waits for the restart
    And the configuration file has nothing at "/sentinel"

  Scenario: A save that leaves rp's address and CA keeps the credential
    Given ui-htmx is started for its setup page presenting rp the username "observatory" with the password "hunter2"
    When I submit the server setup page setting "server.bind_address" to "0.0.0.0"
    Then the page reports the configuration was saved and "server.bind_address" waits for the restart
    And the configuration file holds "observatory" at "/rp/auth/username"
    And the configuration file holds "hunter2" at "/rp/auth/password"

  Scenario: A save posted from another site is refused
    Given ui-htmx is started on a temp config file for its setup page
    When I submit the server setup page from the origin "https://elsewhere.example" setting "rp.base_url" to "http://rig.local:11115"
    Then the response status is 403
    And the configuration file holds "http://127.0.0.1:1" at "/rp/base_url"
