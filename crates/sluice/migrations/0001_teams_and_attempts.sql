-- The budget store: teams, attempt registrations with their tickets, and the admin log.
--
-- Every table belongs to sluice's own role, in sluice's own schema; nothing is granted to any
-- other role (SLUICE-ARCH-RESERVE-FIRST).
--
-- Every amount is in the currency of the price table (prices/prices.toml): the core refuses any
-- other. Changing that currency needs a migration of the amounts held here.

CREATE TABLE sluice.teams (
    team_id             text    PRIMARY KEY,
    budget              numeric NOT NULL CHECK (budget >= 0),
    models              text[]  NOT NULL CHECK (cardinality(models) > 0),
    concurrency_per_key bigint  NOT NULL CHECK (concurrency_per_key > 0),
    tokens_per_minute   bigint  NOT NULL CHECK (tokens_per_minute > 0),
    requests_per_minute bigint  NOT NULL CHECK (requests_per_minute > 0),
    max_tokens          bigint  NOT NULL CHECK (max_tokens > 0),
    attempt_budget      numeric NOT NULL CHECK (attempt_budget >= 0),
    provider_key_ref    text    NOT NULL
);

-- What each team has spent in each calendar month, settled requests only. `month` is the first
-- day of the month in the deployment's time zone, so a new month starts from no row: from zero.
CREATE TABLE sluice.team_months (
    team_id text    NOT NULL REFERENCES sluice.teams,
    month   date    NOT NULL,
    spent   numeric NOT NULL CHECK (spent >= 0),
    PRIMARY KEY (team_id, month)
);

-- One row per registered attempt. Its state is never stored: it follows from these times and the
-- clock, so an attempt lapses and gives its budget back without any job having to run.
--
-- An attempt that is neither revoked nor lapsed holds its budget, less what it has spent, in its
-- team's monthly budget.
CREATE TABLE sluice.attempts (
    attempt_id           text        PRIMARY KEY,
    team_id              text        NOT NULL REFERENCES sluice.teams,
    budget               numeric     NOT NULL CHECK (budget >= 0),
    reserved_for_seconds bigint      NOT NULL CHECK (reserved_for_seconds > 0),
    registered_at        timestamptz NOT NULL,
    lapses_at            timestamptz NOT NULL,
    revoked_at           timestamptz,
    -- The newest ticket, as its SHA-256 only. A newer one replaces it, which voids it.
    ticket_sha256        bytea       UNIQUE,
    ticket_edge          text,
    ticket_lapses_at     timestamptz,
    -- When the key the ticket buys is to stop (`keyExpiresAt`).
    ticket_key_lapses_at timestamptz,
    spent                numeric     NOT NULL DEFAULT 0 CHECK (spent >= 0),
    requests             bigint      NOT NULL DEFAULT 0,
    input_tokens         bigint      NOT NULL DEFAULT 0,
    output_tokens        bigint      NOT NULL DEFAULT 0,
    cache_read_tokens    bigint      NOT NULL DEFAULT 0,
    cache_write_tokens   bigint      NOT NULL DEFAULT 0
);

-- For the attempts of a team that still hold budget.
CREATE INDEX attempts_holding ON sluice.attempts (team_id, lapses_at) WHERE revoked_at IS NULL;

-- `json`, not `jsonb`, keeps what was asked even where jsonb could not hold it.
CREATE TABLE sluice.admin_log (
    id        bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    time      timestamptz NOT NULL DEFAULT clock_timestamp(),
    caller    text        NOT NULL,
    operation text        NOT NULL,
    target    text        NOT NULL,
    request   json,
    status    integer     NOT NULL,
    code      text,
    before    json,
    after     json
);

CREATE FUNCTION sluice.refuse_change() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is append-only', TG_TABLE_NAME;
END;
$$;

CREATE TRIGGER append_only BEFORE UPDATE OR DELETE OR TRUNCATE ON sluice.admin_log
    FOR EACH STATEMENT EXECUTE FUNCTION sluice.refuse_change();
