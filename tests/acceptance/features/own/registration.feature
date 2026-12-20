# Written by hand: what SLUICE-REGISTER and SLUICE-ARCH-RESERVE-FIRST say and none of their
# generated scenarios shows. The generated ones are in ../loam.
Feature: Registrations that meet, and a core that starts again

  Requirements: SLUICE-REGISTER, SLUICE-ARCH-RESERVE-FIRST

  Scenario: Registrations at the same moment never overrun the team's monthly budget
    Given a team whose monthly budget covers three attempts
    When plow registers eight attempts of the team at the same moment
    Then three are registered, and the others are answered 422 with the code `budget_exceeded`

  Scenario: The same registration sent eight times at the same moment reserves once
    Given a team whose monthly budget covers three attempts
    When plow sends the same registration eight times at the same moment
    Then one is answered 201 and the others 200
    And the team can still give two attempts their budget

  Scenario: A core that starts again finds the budget as it left it
    Given a team whose monthly budget covers three attempts
    And one attempt of the team is registered
    When the core is killed and started on the same budget store
    Then the attempt is as it was
    And the team can still give two attempts their budget
