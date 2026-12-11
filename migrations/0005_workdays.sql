-- Official day status from the State Council holiday notices (holidays and make-up workdays).
-- Only exceptions are stored: an absent date follows the normal weekday/weekend rule.
CREATE TABLE workdays (
  date           TEXT PRIMARY KEY,                       -- YYYY-MM-DD, civil date
  year           INTEGER NOT NULL,                       -- notice year the date belongs to
  off_day        INTEGER NOT NULL CHECK (off_day IN (0, 1)),
  name           TEXT NOT NULL,                          -- e.g. 春节
  updated_at_ms  INTEGER NOT NULL
);
CREATE INDEX idx_workdays_year ON workdays(year);
