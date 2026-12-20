# Written by hand, for as long as a part of sluice is a stub: no requirement says it, but a stub
# must not pass for a working gateway. It goes with the last stub.
Feature: A stub does not pass for a working part

  Scenario: A part that is still a stub says so when it starts
    When every part of sluice has started
    Then the log of each part that answers every request 501 warns of it
