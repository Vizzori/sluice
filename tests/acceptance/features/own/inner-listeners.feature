# Written by hand: only sluice's own parts reach the core's inner listener. The scenarios that will
# say so (SLUICE-ARCH-KEYS-IN-CORE, SLUICE-ARCH-BROKER) are deferred to FEAT-2; FEAT-0 needs the
# behaviour already.
Feature: Only sluice's own parts reach its inner listeners

  Requirements: SLUICE-ARCH-KEYS-IN-CORE

  Scenario Outline: Nobody else opens the core's internal listener
    When a client with <certificate> connects to the core's internal listener
    Then the connection is refused before any request is read

    Examples:
      | certificate                        |
      | no certificate                     |
      | a certificate of another root      |
      | plow's admin client certificate    |
      | the certificate of plow's core     |
