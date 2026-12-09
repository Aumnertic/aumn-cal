CREATE TABLE web_sessions (
  token_hash     TEXT PRIMARY KEY,
  email          TEXT NOT NULL,
  sub            TEXT NOT NULL,
  created_at_ms  INTEGER NOT NULL,
  expires_at_ms  INTEGER NOT NULL,
  last_seen_ms   INTEGER NOT NULL
);

CREATE INDEX idx_web_sessions_expires ON web_sessions(expires_at_ms);
