ALTER TABLE pull_requests ADD COLUMN status text NOT NULL DEFAULT 'open'
    CHECK (status IN ('open', 'merged', 'superseded'));
UPDATE pull_requests SET status = 'merged' WHERE merged_head IS NOT NULL;

CREATE TABLE conflict_proposals (
    id text PRIMARY KEY CHECK (id ~ '^[0-9a-f]{32}$'),
    owner text NOT NULL,
    name text NOT NULL,
    target text NOT NULL,
    path text NOT NULL,
    proposer text NOT NULL,
    content text NOT NULL,
    rationale text NOT NULL DEFAULT '',
    created_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    updated_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    UNIQUE (owner, name, target, path)
);

CREATE TABLE conflict_resolutions (
    id text PRIMARY KEY CHECK (id ~ '^[0-9a-f]{32}$'),
    owner text NOT NULL,
    name text NOT NULL,
    target text NOT NULL,
    old_head text NOT NULL,
    new_head text NOT NULL,
    candidates jsonb NOT NULL,
    superseded_prs jsonb NOT NULL,
    rule_present boolean NOT NULL,
    actor text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT statement_timestamp()
);

CREATE INDEX conflict_resolutions_repo ON conflict_resolutions (owner, name, created_at DESC);
