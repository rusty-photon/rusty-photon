@serial
Feature: TLS and HTTP Basic Auth
  With `server.tls` and `server.auth` configured the service serves HTTPS and
  requires HTTP Basic Auth on every route: `/health`, the setup page, the
  page and the API alike, since one server block guards them all. Absent
  both blocks it serves plain unauthenticated HTTP. The deep TLS/auth
  behavior suites for the shared server stack live in ppba-driver (Alpaca
  drivers) and ui-htmx (BFF); these scenarios prove the service threads the
  shared server config into its own serve path.

  Scenario: TLS with auth rejects missing credentials with 401 and accepts valid ones
    Given generated TLS certificates for the service
    And the service is configured with TLS and auth enabled
    When the service is started with TLS and auth
    Then the service rejects requests without credentials with 401
    And the service responds 200 to requests with valid credentials

  Scenario: The setup page requires the service's Basic Auth
    Given generated TLS certificates for the service
    And the service is configured with TLS and auth enabled
    When the service is started with TLS and auth
    Then GET "/setup" without credentials answers 401
    And GET "/setup" with valid credentials answers 200

  @wip
  Scenario Outline: The page and the API require the service's Basic Auth
    Given generated TLS certificates for the service
    And the service is configured with TLS and auth enabled
    When the service is started with TLS and auth
    Then GET "<route>" without credentials answers 401
    And GET "<route>" with valid credentials answers 200

    Examples:
      | route       |
      | /           |
      | /api/status |
      | /api/nights |
