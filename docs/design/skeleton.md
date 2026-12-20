# sluice: the testable skeleton

The acceptance tests and the quality gate were written before any implementation. This page is
the least design the tests need: sluice's parts, the seams the tests reach them through, and where
each in-scope FEAT-0 scenario is tested. The requirements themselves live in the family docs
(`Vizzori/docs`, FEAT-0, `specs/sluice/`), never here.

## Parts

As FEAT-0's `delta.likec4` draws them. One binary, `sluice`, runs each part as its own process:

| Part | Command | Listens | Who connects |
|---|---|---|---|
| Attempt edge | `sluice attempt-edge --config …` | TLS (no client certificate) | attempt VMs, with the attempt ticket in the key header |
| Trusted edge | `sluice trusted-edge --config …` | mTLS | plow's core, plumb's review service, the trusted repository |
| Key broker | `sluice broker --config …` | mTLS | the two edges |
| Core | `sluice core --config …` | admin listener (mTLS, plow's admin certificate) and internal listener (mTLS, the edges and the broker) | — |
| Budget store | Postgres | — | the core only, as sluice's own database role |
| Mock provider | `sluice mock-provider --config …` | HTTP | the core, in tests and on the rig; refused in production |

Edges the tests rely on: VM → attempt edge → (broker for the key) → core → provider; trusted
caller → trusted edge → (broker for a caller key) → core → provider; plow → core's admin
listener; core → budget store. A request reaches a provider only through the core.

## Test seams

The suite is black-box: it starts the built binary and talks to it through FEAT-0's
`openapi.yaml`. Where a scenario observes something the contract does not carry, it uses one of
these seams, all specified in [test-seams.md](test-seams.md):

1. **Configuration and command line.** Each part reads a TOML file; the suite writes one per part
   with its listeners, certificates, store URL and deployment values (OQ-33).
2. **Test certificates.** The suite makes a private root for sluice's parts and the admin client,
   a foreign root sluice must refuse, and every leaf certificate (24 to 72 hours).
3. **The store switch.** A TCP switch between the core and Postgres makes the budget store
   unreachable on demand. Postgres is real: a container, one database per scenario, owned by
   the `sluice` role; a `plow` role exists on the same server.
4. **The mock provider's control API** (`/_mock/…`): script an answer (hold it open, break it,
   report another model or extra usage), and read what the provider received and sent.
5. **Operator commands**: `sluice ops admin-log`, `sluice ops request-log` and
   `sluice ops retention`, which print the admin and request logs as JSON lines and run the
   retention job.
6. **Alerts** are JSON lines with `"level": "alert"` in the core's log.
7. **Source addresses.** Attempt VMs are clients bound to `127.0.0.2` and `127.0.0.3`.
8. **Process control.** The suite kills (SIGKILL) and restarts single parts where a scenario is
   about a crash, and ends every scenario with an orderly stop (SIGTERM).

## Scope

All FEAT-0 sluice requirements except three that FEAT-2 (in flight, not approved) replaces:

| Deferred | Why |
|---|---|
| SLUICE-TEAMS | FEAT-2 MODIFIES it: a team gets a parent pool, lanes, groups, owners, a company currency, and `putTeam` gains 404 `pool_unknown`. `putTeam` is still used as a fixture, with FEAT-0's `Team` schema. |
| SLUICE-ARCH-KEYS-IN-CORE | FEAT-2 MODIFIES it: the person edge and the ledger join the parts the core trusts. |
| SLUICE-ARCH-BROKER | FEAT-2 MODIFIES it: the broker also exchanges OIDC ID tokens for person keys. |

The reservation tests follow FEAT-0 exactly: one team, no budget tree.

## Reports and sluice's own scenarios

A run writes two reports: JUnit for CI, and beside it Cucumber JSON, which
`loam verify FEAT-0 --results` reads.

`tests/acceptance/features/loam/` is what loam generates, and is never edited. Beside it,
`features/own/` holds sluice's own scenarios, for what a requirement says and none of its
generated scenarios shows: who may open the admin and the internal listener, what the admin log
keeps of refused calls and of tickets, that it takes no change, that every admin call is
refused while the store is down, that a certificate which expired opens nothing, that a call
whose body never ends is refused, that an identifier sluice cannot keep stands for no other, that
registrations made at the same moment never overrun the team whatever the database's defaults
are, that a ticket never outlives its registration, that a core started again finds the budget
as it left it, and that a stub says it is one.

While parts are stubs, the scenarios they make fail are listed in
`tests/acceptance/expected-failures.txt`. All of them run and the reports show each failure; the
run is green only when exactly the listed ones fail, each with a stub's `501`. The change that
makes a scenario pass takes its line away.

## Known gaps

What sluice does not do yet and no scenario shows, with the slice that brings it:

| Gap | When |
|---|---|
| A body over the limit may end in a broken connection instead of the `400` | with the edges |
| The stubs ask for no client certificate | with the edges and the broker, which replace them |
| The number of open connections has no limit | with the edges |
| The connection to Postgres has no TLS | before a deployment where the store is on another host |
| The store's own limits on a lock wait and on an idle transaction are not set; a call gives up after 5 seconds, the database does not | with the paid request |
| A provider's address may be `http://` outside tests too | with the paid request |

## Scenario map

Level: **I** integration (the built binary, black-box, real Postgres, the mock provider), **D**
deployment check, **R** repository control and CI. Every scenario not listed as D or R is I.
Partial: what the scenario says cannot all be observed from outside; the note says what is.

| Requirement | Scenario | Level | Note |
|---|---|---|---|
| SLUICE-PASS-THROUGH | A nested field sluice does not know reaches the provider | I | request compared as JSON, answer byte for byte |
| | A stream comes back event by event | I | the mock holds the stream until the client has read its first event; SSE events compared one by one with what the mock sent |
| | The beta header reaches the provider | I | |
| | A provider failure is reported and nothing stays reserved | I | the mock process is killed with one request in flight, and another is sent after |
| SLUICE-REQUEST-CHECKS | A request outside the allowed shape never reaches the provider (6 rows) | I | body limit set to 1 MiB in the test deployment |
| | A model outside the team's models is not allowed | I | |
| | A missing output limit is set to the cap | I | "reserved from that cap" shown by comparing reservations |
| | An output limit above the cap is lowered | I | |
| SLUICE-TOKEN-COUNT | Counting costs nothing, even on a spent budget | I | |
| | A count is refused like a model request (6 rows) | I | |
| SLUICE-MODEL-LIST | The list is the team's | I | |
| | The list is refused when it cannot be trusted (4 rows) | I | |
| SLUICE-BUDGET-REFUSAL | A refused request never reaches the provider (7 rows) | I | |
| | A busy key succeeds when it retries | I | |
| | A spent budget stays spent | I | |
| | A raised team budget lets the team spend again | I | uses `putTeam` |
| SLUICE-REGISTER | A registration reserves the attempt's whole budget | I | team room probed through `registerAttempt` |
| | Registering the same attempt twice reserves once | I | |
| | A registration sluice cannot make (5 rows) | I | |
| | An unused registration lapses and gives its budget back | I | `reservedFor` of 2 s |
| SLUICE-ATTEMPT-KEY | A ticket buys a key the VM never sees | I, partial | the key is internal: the test checks the attempt pays, and that nothing the VM sent or got holds a key |
| | An edge that restarts gets the same key | I | the attempt edge process is restarted |
| | A key past its time to live stops | I | `keyExpiresAt` 4 s ahead |
| SLUICE-TICKETS | A ticket buys one key | I | |
| | A new ticket voids the one before | I | |
| | An expired ticket buys nothing, and the budget stays reserved | I | `expiresIn` of 1 s |
| | A ticket sluice cannot issue (8 rows) | I | |
| SLUICE-ATTEMPT-SPEND | Spend is final once the key is revoked and idle | I | |
| | Spend in flight is not final | I | |
| | Spend sluice cannot give (2 rows) | I | |
| SLUICE-REVOKE | A revoked key stops at once | I | the mock holds the stream open; only sluice can close it |
| | Revoking before the key exists | I | |
| | Revoking twice | I | |
| | A revocation sluice cannot make (2 rows) | I | |
| SLUICE-ARCH-KEY-AT-EDGE | The key never enters the VM | I, partial | the VM's disk and environment are not modelled; its network capture is (everything it sent and received) |
| | The ticket is replaced by the key | I, partial | what the core receives is not observable; the provider's request carries no ticket and the attempt pays |
| | A value that is no live ticket goes nowhere (4 rows) | I | "the core receives nothing" shown at the provider and in the spend |
| | A ticket works only from the address that used it first | I | |
| | A route outside the data plane goes nowhere | I | |
| SLUICE-ARCH-RESERVE-FIRST | The store is down and nothing is sent | I | |
| | The store is down and nothing is registered | I | |
| | Another product cannot touch the budget | I | as the `plow` role, against every table in the scenario's database |
| | Concurrent requests do not overrun a budget | I | |
| | The core is killed in the middle of a stream | I | sweep age 3 s in the test deployment |
| SLUICE-ARCH-TRUSTED-EDGE | A review prompt is paid by the team | I | |
| | A request that names no team is refused | I | |
| | The attempt network cannot reach the trusted edge | D | network policy of the deployment; one host cannot show it |
| | A caller without the certificate is turned away | I | no certificate, a certificate of a foreign root, and one of sluice's root that is no trusted caller's |
| SLUICE-ARCH-ADMIN-LISTENER | An admin path through an edge gets nowhere | I | |
| | Every team change is on record | I | |
| | Every registration is on record | I | |
| SLUICE-ARCH-METERING | The answer's model sets the price | I | |
| | Cached tokens are charged once | I | |
| | An unknown usage field charges the whole reservation | I | |
| | A price change waits for review | R | CODEOWNERS on `prices/`; the reference test lands with the real table |
| | Request log rows are kept for the configured retention period | I | |
| | A day of spend can be matched to the provider's bill | I | |
| SLUICE-ARCH-MOCK | Production refuses the mock | I | |
| | A broken stream is metered the same way every time | I | |
| | Conformance covers every format | I | |

Unit tests come with the implementation, for rules with no scenario of their own: the month
turning at midnight UTC, `usage.iterations`, long-context thresholds and cache-write durations in
the price table, and the per-format allowlists of OQ-13.
