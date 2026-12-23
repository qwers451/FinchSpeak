CREATE TABLE double_provider (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  endpoint TEXT NOT NULL,
  model TEXT NOT NULL,
  secret BLOB NOT NULL,
  daily_limit INTEGER NOT NULL CHECK (daily_limit BETWEEN 1 AND 100000)
);
CREATE TABLE double_usage (
  day INTEGER PRIMARY KEY,
  calls INTEGER NOT NULL
);
