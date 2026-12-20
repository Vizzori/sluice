# Written by hand: what SLUICE-TICKETS says and none of its generated scenarios shows. The
# generated ones are in ../loam.
Feature: Tickets and the registrations they belong to

  Requirements: SLUICE-TICKETS

  Scenario: A ticket never outlives its attempt's registration
    Given an attempt registered for one minute
    When plow asks for a ticket that lives fifteen minutes
    Then the ticket lapses at the moment the registration does
