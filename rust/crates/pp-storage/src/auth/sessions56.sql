ALTER TABLE sessions ADD COLUMN device_name TEXT;
ALTER TABLE sessions ADD COLUMN user_agent TEXT;
ALTER TABLE sessions ADD COLUMN created_at TEXT;
ALTER TABLE sessions ADD COLUMN last_seen_at TEXT;
ALTER TABLE sessions ADD COLUMN paired_at TEXT;
ALTER TABLE sessions ADD COLUMN pairing_metadata TEXT;
CREATE TRIGGER IF NOT EXISTS sessions_device_created AFTER INSERT ON sessions WHEN NEW.created_at IS NULL
BEGIN
    UPDATE sessions SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = NEW.id;
END;
