CREATE TABLE IF NOT EXISTS pairing_codes (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    code_digest TEXT NOT NULL CHECK (length(code_digest) = 64),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    consumed_at TEXT,
    device_id TEXT
);
CREATE TABLE IF NOT EXISTS pairing_attempts (
    id INTEGER PRIMARY KEY,
    source TEXT NOT NULL,
    attempted_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS pairing_attempts_time ON pairing_attempts (attempted_at);
