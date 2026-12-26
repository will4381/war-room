-- Secondary records are replaced individually. Their public wire form is
-- identical to the value in each event, so snapshots can stream one row at a
-- time. The record key includes its kind within the corresponding domain.
CREATE TABLE operators (
  id TEXT PRIMARY KEY,
  data TEXT NOT NULL CHECK (json_valid(data))
) STRICT;
CREATE TABLE strategy (
  id TEXT PRIMARY KEY,
  data TEXT NOT NULL CHECK (json_valid(data))
) STRICT;
CREATE TABLE intelligence (
  id TEXT PRIMARY KEY,
  data TEXT NOT NULL CHECK (json_valid(data))
) STRICT;

-- NOT a replicated record. Only the decision rules can read a sealed
-- contribution. On reveal the final record and the deletions commit together.
CREATE TABLE sealed_contributions (
  group_id TEXT NOT NULL,
  principal_id TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (group_id, principal_id)
) STRICT;

-- Lease heartbeats still have sequence numbers and deduplicated operation IDs.
-- Exclude them from the recent human history even after an unattended night.
CREATE INDEX activity_timeline ON activity (seq)
  WHERE data ->> '$.kind' <> 'runtime_tick';
