CREATE TABLE telegram_outbox (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    stream text NOT NULL CHECK (stream IN ('team', 'admin')),
    event_kind text NOT NULL,
    payload jsonb NOT NULL,
    dedupe_key text,
    created_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    failed_at timestamptz,
    last_error text
);

CREATE INDEX telegram_outbox_due ON telegram_outbox (next_attempt_at, id) WHERE failed_at IS NULL;
CREATE INDEX telegram_outbox_dedupe ON telegram_outbox (stream, dedupe_key, created_at) WHERE dedupe_key IS NOT NULL;
