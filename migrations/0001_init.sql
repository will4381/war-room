-- One workspace: the SQLite database of one Durable Object. See docs/worker.md.
--
-- `data` is the record exactly as `war-core` serialises it. The other columns are derived from it for keys,
-- constraints and indexes, so they can never disagree with it. They come first because SQLite reads a row
-- from the left and `data` can be long.
--
-- Never edit a migration that has been deployed. Add the next number and list it in crates/worker/src/db.rs.

CREATE TABLE schema_version (
  version    INTEGER PRIMARY KEY,
  applied_at INTEGER NOT NULL
) STRICT;

CREATE TABLE workspace (
  id   TEXT PRIMARY KEY NOT NULL,
  data TEXT NOT NULL
) STRICT;

CREATE TABLE members (
  id   TEXT PRIMARY KEY NOT NULL,
  data TEXT NOT NULL
) STRICT;

-- `id` is the fingerprint of the key.
CREATE TABLE identities (
  id        TEXT PRIMARY KEY NOT NULL,
  member_id TEXT NOT NULL AS (data ->> '$.member_id') STORED REFERENCES members (id),
  data      TEXT NOT NULL
) STRICT;

CREATE TABLE invites (
  id         TEXT PRIMARY KEY NOT NULL,
  unused     INTEGER NOT NULL AS (data ->> '$.consumed_at' IS NULL AND data ->> '$.revoked_at' IS NULL) STORED,
  expires_at INTEGER NOT NULL AS (data ->> '$.signed.invitation.expires_at') STORED,
  data       TEXT NOT NULL
) STRICT;
CREATE INDEX invites_unused ON invites (expires_at) WHERE unused;

CREATE TABLE projects (
  id   TEXT PRIMARY KEY NOT NULL,
  data TEXT NOT NULL
) STRICT;

CREATE TABLE tasks (
  id                 TEXT PRIMARY KEY NOT NULL,
  number             INTEGER NOT NULL AS (data ->> '$.number') STORED UNIQUE,
  project_id         TEXT AS (data ->> '$.project_id') STORED REFERENCES projects (id),
  status             TEXT NOT NULL AS (data ->> '$.status') STORED,
  closed             INTEGER NOT NULL AS (data ->> '$.status' IN ('done', 'cancelled')) STORED,
  creator_member_id  TEXT NOT NULL AS (data ->> '$.creator.member_id') STORED,
  assignee_member_id TEXT AS (data ->> '$.assignee.member_id') STORED,
  claim_member_id    TEXT AS (data ->> '$.claim.holder.member_id') STORED,
  claim_expires_at   INTEGER AS (data ->> '$.claim.expires_at') STORED,
  blocking_questions INTEGER NOT NULL AS (data ->> '$.blocking_questions') STORED,
  updated_at         INTEGER NOT NULL AS (data ->> '$.updated_at') STORED,
  data               TEXT NOT NULL
) STRICT;
CREATE INDEX tasks_by_closed ON tasks (closed, number);
CREATE INDEX tasks_by_project ON tasks (project_id, number);
CREATE INDEX tasks_by_creator ON tasks (creator_member_id, number);
CREATE INDEX tasks_by_assignee ON tasks (assignee_member_id, number);
CREATE INDEX tasks_by_claim ON tasks (claim_member_id) WHERE claim_member_id IS NOT NULL;
CREATE INDEX tasks_recently_closed ON tasks (updated_at, id) WHERE closed;

CREATE TABLE submissions (
  id         TEXT PRIMARY KEY NOT NULL,
  task_id    TEXT NOT NULL AS (data ->> '$.task_id') STORED REFERENCES tasks (id),
  version    INTEGER NOT NULL AS (data ->> '$.version') STORED,
  created_at INTEGER NOT NULL AS (data ->> '$.created_at') STORED,
  data       TEXT NOT NULL,
  body       TEXT NOT NULL,
  UNIQUE (task_id, version)
) STRICT;
CREATE INDEX submissions_by_task ON submissions (task_id, created_at, id);

CREATE TRIGGER submissions_are_immutable BEFORE UPDATE ON submissions
BEGIN
  SELECT RAISE(ABORT, 'submissions are immutable');
END;

CREATE TABLE reviews (
  id                  TEXT PRIMARY KEY NOT NULL,
  task_id             TEXT NOT NULL AS (data ->> '$.task_id') STORED REFERENCES tasks (id),
  submission_id       TEXT NOT NULL AS (data ->> '$.submission_id') STORED REFERENCES submissions (id),
  status              TEXT NOT NULL AS (data ->> '$.status') STORED,
  author_member_id    TEXT NOT NULL AS (data ->> '$.author.member_id') STORED,
  requester_member_id TEXT NOT NULL AS (data ->> '$.requested_by.member_id') STORED,
  reviewer_member_id  TEXT AS (data ->> '$.reviewer.member_id') STORED,
  claim_member_id     TEXT AS (data ->> '$.claim.holder.member_id') STORED,
  created_at          INTEGER NOT NULL AS (data ->> '$.created_at') STORED,
  data                TEXT NOT NULL
) STRICT;
CREATE INDEX reviews_by_task ON reviews (task_id, created_at, id);
CREATE INDEX reviews_pending ON reviews (reviewer_member_id, task_id) WHERE status = 'pending';
CREATE INDEX reviews_of_author ON reviews (author_member_id, id, task_id) WHERE status = 'completed';
CREATE INDEX reviews_of_requester ON reviews (requester_member_id, id, task_id) WHERE status = 'completed';
CREATE INDEX reviews_by_claim ON reviews (claim_member_id) WHERE claim_member_id IS NOT NULL;

CREATE TABLE questions (
  id               TEXT PRIMARY KEY NOT NULL,
  task_id          TEXT NOT NULL AS (data ->> '$.task_id') STORED REFERENCES tasks (id),
  status           TEXT NOT NULL AS (data ->> '$.status') STORED,
  asker_member_id  TEXT NOT NULL AS (data ->> '$.asker.member_id') STORED,
  target_member_id TEXT AS (data ->> '$.target.member_id') STORED,
  created_at       INTEGER NOT NULL AS (data ->> '$.created_at') STORED,
  data             TEXT NOT NULL
) STRICT;
CREATE INDEX questions_by_task ON questions (task_id, created_at, id);
CREATE INDEX questions_open ON questions (target_member_id, task_id) WHERE status = 'open';
CREATE INDEX questions_answered ON questions (asker_member_id, id, task_id) WHERE status = 'answered';

CREATE TABLE comments (
  id         TEXT PRIMARY KEY NOT NULL,
  task_id    TEXT NOT NULL AS (data ->> '$.task_id') STORED REFERENCES tasks (id),
  created_at INTEGER NOT NULL AS (data ->> '$.created_at') STORED,
  data       TEXT NOT NULL
) STRICT;
CREATE INDEX comments_by_task ON comments (task_id, created_at, id);

-- What a principal (a person, or one agent) has acknowledged. The inbox itself is derived.
CREATE TABLE inbox_state (
  principal_id TEXT NOT NULL,
  item_id      TEXT NOT NULL,
  acked_at     INTEGER NOT NULL,
  PRIMARY KEY (principal_id, item_id)
) STRICT;

-- One row for each committed command, kept for ever: `op_id` is the deduplication of retries.
-- `changes` is the event for catching up. NULL: too old or too large, use a snapshot.
CREATE TABLE activity (
  seq        INTEGER PRIMARY KEY,
  op_id      TEXT NOT NULL UNIQUE,
  project_id TEXT AS (data ->> '$.project_id') STORED,
  task_id    TEXT AS (data ->> '$.task_id') STORED,
  data       TEXT NOT NULL,
  changes    TEXT
) STRICT;
CREATE INDEX activity_by_project ON activity (project_id, seq) WHERE project_id IS NOT NULL;
CREATE INDEX activity_by_task ON activity (task_id, seq) WHERE task_id IS NOT NULL;
