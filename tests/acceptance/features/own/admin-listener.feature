# Written by hand: what SLUICE-ARCH-ADMIN-LISTENER and SLUICE-TICKETS say and none of their
# generated scenarios shows. The generated ones are in ../loam.
Feature: The admin listener and the admin log, beyond their scenarios

  Requirements: SLUICE-ARCH-ADMIN-LISTENER, SLUICE-TICKETS

  Scenario Outline: Only plow's admin client certificate opens the admin listener
    When a client with <certificate> connects to the admin listener
    Then the connection is refused before any request is read

    Examples:
      | certificate                    |
      | no certificate                 |
      | a certificate of another root  |
      | the certificate of plow's core |
      | the certificate of an edge     |

  Scenario: A client certificate that expired opens nothing, whatever it opened before
    Given an admin client whose certificate is about to expire has sent a call
    When its certificate has expired and it connects again, with the TLS session it kept
    Then the connection is refused before any request is read

  Scenario: A call whose body never ends is refused
    When plow's admin client sends half of a registration and then nothing more
    Then the core answers 400 with the code `request_refused`, and the refusal is on record

  Scenario: A refused admin call is on record too
    Given a registration sluice refused because it does not hold the team
    When an operator reads the admin log
    Then the log holds the refused call with its caller, its time and the answer

  Scenario: A ticket is kept only as its hash
    Given a ticket plow got for a registered attempt
    When the budget store, the admin log and the logs of every part are searched for the ticket
    Then the ticket is found nowhere, and the admin log holds its hash

  Scenario: The admin log takes no change
    Given plow puts the team `team-a` with a new monthly budget
    When sluice's own database role tries to change, delete and empty the admin log
    Then the database refuses each, and the admin log is as it was

  Scenario: Every admin call is refused while the budget store is down, and passes once it is back
    Given an attempt plow registered before the budget store went down
    When plow sends every admin call
    Then sluice answers each 503 with the code `store_unavailable`
    And once the budget store is back nothing has changed, and each call passes
