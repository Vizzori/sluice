# Working on sluice

For anyone, human or coding agent, who changes this repository. Read
[docs/CODE-STYLE.md](docs/CODE-STYLE.md) before a first change to `crates/sluice/src/`: it has the
rules, the reason for each, and what holds it.

sluice is the narrow model gateway of the family. Provider keys never leave its core, every call
is paid for before it is sent, and when sluice cannot check or cannot reserve, it refuses. That
last clause decides most doubtful cases in the code too: **when a check cannot reach a verdict,
the answer is the refusal.**

## The gate

Nothing is done until this is green:

```sh
bash scripts/gate.sh
```

It runs `fmt`, `clippy`, `unit` and `acceptance`, and stops at the first red step; give it one of
those names to run that step alone. `unit` includes `crates/sluice/tests/architecture.rs`, which
counts the limits and checks the layers. The suite needs Linux and Postgres (`README.md`), so on
Windows the gate runs in a container.

Until the last slice of FEAT-0 lands, `acceptance` is red for the parts that are still stubs.
Then the question is whether it is red for that reason alone: every failure is a `501` from a
stub, and nothing that passed before fails now.

Report a red as it is. Never skip, delete or weaken a test, raise a limit, lower the coverage
threshold or add an exception to reach green. If a test contradicts its requirement, show both.

## Limits

| Limit | Held by |
|---|---|
| 400 lines per file in `crates/sluice/src/`, unit tests not counted | `tests/architecture.rs` |
| 5 files per package (directory) there, `mod.rs` not counted | `tests/architecture.rs` |
| 4 parameters per function, the receiver included, in the suite too | clippy |
| A checked identifier has its own type, with the check as its only constructor | the compiler |

There is no list of exceptions. A limit says when to split, never where.

## Layout and direction

```
main.rs    the command line and the exit code
ops, parts the operator commands; the processes, each wired from its configuration
admin      the admin plane: route, request, calls, view
prices     the pinned price table
config, net, store    configuration; listeners, TLS and refusals; the budget store
kernel     the log, checked identifiers, times as text
```

A package uses only what stands below it here, never its neighbour in the same row. `LAYERS` in
`crates/sluice/tests/architecture.rs` is the authority; a new package gets its row there. No two
modules use each other, and nothing is re-exported: a `mod.rs` is a list of modules.

All SQL is in `store/`. Only `main.rs` reads the command line and decides the exit code, only
`ops.rs` prints, and only `kernel::log` writes to stderr.

## What is frozen

- `tests/acceptance/features/loam/` is what `loam gherkin` generates. Never edit it; a wrong
  scenario is fixed in the family docs. sluice's own scenarios are in `features/own/`.
- The contract, FEAT-0's `openapi.yaml` in the family docs: paths, fields and the `code` of every
  refusal. A message may be reworded, a code may not.
- What [docs/design/test-seams.md](docs/design/test-seams.md) describes: configuration keys, the
  operator commands and their output. A change there changes that page with it.
- A migration that has run somewhere. Add the next one.

## Tests

A change of behaviour comes with a test that fails before it and passes after. A move or a split
changes no behaviour: if you find a defect on the way, finish the move and fix the defect apart,
with its own test.
