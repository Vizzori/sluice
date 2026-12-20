# Test seams

What the acceptance suite needs from sluice beyond FEAT-0's `openapi.yaml`. The implementation
must provide each of these exactly as written, or change this page and the suite together. None
is a requirement of the family docs; each exists so that a requirement can be observed from
outside the binary.

## Command line

```
sluice core          --config core.toml
sluice broker        --config broker.toml
sluice attempt-edge  --config attempt-edge.toml
sluice trusted-edge  --config trusted-edge.toml
sluice mock-provider --config mock.toml
sluice ops admin-log   --config core.toml   # JSON lines on stdout
sluice ops request-log --config core.toml   # JSON lines on stdout
sluice ops retention   --config core.toml   # runs the retention job once; exit 0
```

A part writes its log (JSON lines) to stderr. A part that cannot start exits non-zero and says
why, before it opens a listener. On SIGTERM or SIGINT a part stops taking connections, lets the
requests in flight end (for 20 seconds at most) and exits 0; the suite ends every scenario that
way, because a killed process writes no coverage counters.

## Configuration

TOML; paths may be absolute or relative to the file. Every table with `listen` is a listener;
`cert` and `key` make it TLS; `client_ca` makes it mutual TLS, and only certificates that root
issued are accepted, with a common name the listener knows: `clients` on the admin listener, the
configured edges and `sluice-broker` on the internal one, `callers` on the trusted edge. Anyone
else is refused in the TLS handshake.

A field the core does not know is an error, so that a misspelt limit never passes for one that is
set. A configuration without `mode` is a production one. `request_log_retention_days` has no
default.

`core.toml`:

```toml
mode = "test"                     # "production" refuses [mock] enabled = true
[admin]     listen, cert, key, client_ca, clients = ["plow-admin"]   # admin client CNs
[internal]  listen, cert, key, client_ca                             # edges and broker
[store]     url = "postgres://sluice:…@host:port/db"
[deployment]
max_body_bytes = 1048576          # OQ-33; product default 33554432
month_time_zone = "UTC"
caller_key_ttl_seconds = 900
sweep_after_seconds = 3           # OQ-33; product default 900
request_log_retention_days = 30
[mock]      enabled = true
[providers.<name>]      format = "anthropic" | "openai", base_url
[provider_keys.<ref>]   provider = "<name>", secret_file = "<path>"     # deployment secret
[attempt_edges.<name>]  client_cn = "attempt-edge:<name>"
[trusted_edge]          client_cn = "trusted-edge", callers = ["plow-core", "plumb-review", "trusted-repo"]
```

`attempt-edge.toml`: `name`, `max_body_bytes`, `[edge] listen cert key`, and `[broker]` and
`[core]` tables with `url ca cert key` (its client certificate). `trusted-edge.toml`: the same,
with `client_ca` on `[edge]`. `broker.toml`: `[broker] listen cert key client_ca`, `[core] url ca
cert key`. `mock.toml`: `[mock] listen`.

Certificates name their part in the common name: `attempt-edge:edge-1`, `trusted-edge`,
`sluice-broker`, `plow-admin`, `plow-core`, `plumb-review`, `trusted-repo`.

## Price table

`prices/prices.toml`, built into the core. Prices per million tokens, as decimal strings. The
suite reads the same file to work out what each request must cost. Models with
`mock_only = true` are served only while the mock provider is enabled.

## Mock provider

Serves `/v1/messages`, `/v1/messages/count_tokens`, `/v1/responses` and `/v1/chat/completions`
as a provider does, in JSON or SSE. Defaults: `count_tokens` answers `{"input_tokens": 1000}`;
every answer reports 1000 input and 50 output tokens (`prompt_tokens`/`completion_tokens` in
Chat Completions), echoes the request's model, and carries a provider request identifier in the
`request-id` header (Anthropic) or `x-request-id` (OpenAI), unique per answer. A stream has at
least three events. Its last event is `message_stop` in Messages, after the `message_delta` with
the usage; `response.completed` with the usage in Responses; and the usage chunk, followed by
`[DONE]`, in Chat Completions.

Control API, plain JSON:

| Call | Does |
|---|---|
| `POST /_mock/script` `{route, times, hold?, break?, status?, model?, usage?, usage_extra?, input_tokens?}` → `{"id"}` | queue an answer for the next `times` requests on `route` (`messages`, `responses`, `chat`, `count_tokens`) |
| `POST /_mock/release/{id}` | let every answer the script holds go on |
| `GET /_mock/requests` → `{"requests": [{seq, route, path, headers, body}]}` | what the provider received, in order; `body` base64 |
| `GET /_mock/answers` → `{"answers": [{seq, request_seq, status, headers, body, complete}]}` | what it sent; `complete` false for a broken answer |
| `POST /_mock/reset` | forget scripts and records |

`hold`: `before_first_byte` or `after_first_event`. `break`: `before_first_byte`,
`after_first_event`, `mid_text`, `after_last_usage` (the connection is cut there). `model`
replaces the model the answer reports; `usage` replaces its usage object; `usage_extra` adds
fields to it.

## Operator output

`sluice ops request-log`, one row per request:

```json
{"time": "RFC 3339", "key_id": "…", "key_kind": "attempt" | "caller", "attempt_id": "…" | null,
 "team_id": "…", "edge": "attempt" | "trusted", "provider": "<provider name>",
 "provider_request_id": "…", "model": "<the answer's model>",
 "tokens": {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0},
 "cost": {"amount": "0.00375", "currency": "USD"}}
```

`sluice ops admin-log`, one row per admin call, refused calls and reads included, oldest first:

```json
{"time": "RFC 3339", "caller": "plow-admin", "operation": "<operationId>", "target": "…",
 "request": { "…": "the body as it was sent" } | null, "status": 201, "code": "…" | null,
 "before": { "…" } | null, "after": { "…" } | null}
```

`code` is the refusal's code. `before` and `after` are the contract's `Team` or `AttemptSpend`;
after `createTicket`, `after` also has `ticketSha256`, the only trace of the ticket. A call the
store could not take is answered 503 and cannot be in the log; the core writes it to its own log
instead, as an `error` line with the caller, the operation and the target.

## Alerts

A JSON line in the core's log with `"level": "alert"` and the details, for example
`{"level": "alert", "alert": "unknown_usage_field", "field": "x_new_tokens", …}`.

## Budget store

sluice's tables belong to the `sluice` role and grant nothing to any other role. The suite
connects as `plow` (another product's role on the same server) and expects every read and every
change of those tables to be refused with `insufficient_privilege`.

The tables are in the schema `sluice`. The core creates and migrates them when it starts
(`crates/sluice/migrations/`), so its role must own the schema or be allowed to create it. Not
even that role can change or delete a row of `sluice.admin_log`.
