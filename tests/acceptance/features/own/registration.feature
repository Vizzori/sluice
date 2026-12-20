# Written by hand: what SLUICE-REGISTER and SLUICE-ARCH-RESERVE-FIRST say and none of their
# generated scenarios shows. The generated ones are in ../loam.
Feature: Registrations that meet, and a core that starts again

  Requirements: SLUICE-REGISTER, SLUICE-ARCH-RESERVE-FIRST

  Scenario: Registrations at the same moment never overrun the team's monthly budget
    Given a team whose monthly budget covers three attempts
    When plow registers eight attempts of the team at the same moment
    Then three are registered, and the others are answered 422 with the code `budget_exceeded`

  Scenario: Nor do they when the database isolates transactions more than sluice asks
    Given the budget store's database gives every transaction `repeatable read` by default
    And a team whose monthly budget covers three attempts
    When plow registers eight attempts of the team at the same moment
    Then three are registered, and the others are answered 422 with the code `budget_exceeded`

  Scenario: The same registration sent eight times at the same moment reserves once
    Given a team whose monthly budget covers three attempts
    When plow sends the same registration eight times at the same moment
    Then one is answered 201 and the others 200
    And the team can still give two attempts their budget

  Scenario Outline: An identifier sluice cannot keep is refused, and stands for no other
    Given a team whose monthly budget covers three attempts
    And the attempt `<other>` of the team is registered
    When plow registers `<identifier>` too, and asks for its ticket and its spend
    Then the registration is answered 400 with the code `request_refused`
    And the ticket and the spend are answered 404 with the code `attempt_unknown`

    Examples:
      | identifier | other    |
      | a%00b      | a%2500b  |
      | a%0Ab      | a%250Ab  |
      | a%FFb      | a%25FFb  |

  Scenario: A core that starts again finds the budget as it left it
    Given a team whose monthly budget covers three attempts
    And one attempt of the team is registered
    When the core is killed and started on the same budget store
    Then the attempt is as it was
    And the team can still give two attempts their budget
