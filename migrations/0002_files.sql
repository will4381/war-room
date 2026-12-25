-- Unpublished parts belong only to the uploading key. The empty owner is reserved
-- for parts committed atomically with a comment. Binary data never enters activity.
CREATE TABLE file_parts (
  file_id TEXT NOT NULL,
  owner TEXT NOT NULL,
  part INTEGER NOT NULL CHECK (part >= 0 AND part < 32),
  bytes INTEGER NOT NULL CHECK (bytes BETWEEN 0 AND 524288),
  staged_at INTEGER NOT NULL,
  data TEXT NOT NULL,
  PRIMARY KEY (file_id, owner, part)
) STRICT;

CREATE INDEX file_quota ON file_parts (owner, part, bytes);
CREATE INDEX file_expiry ON file_parts (staged_at) WHERE owner <> '';
