
-- Items are deduped by unique URL. Track when first/last seen.
CREATE TABLE IF NOT EXISTS items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  source_name TEXT NOT NULL,
  source_url  TEXT NOT NULL,
  title       TEXT NOT NULL,
  url         TEXT NOT NULL UNIQUE,
  published_at DATETIME,
  first_seen_at DATETIME NOT NULL DEFAULT (datetime('now')),
  last_seen_at  DATETIME NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_items_last_seen ON items(last_seen_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_title ON items(title);
