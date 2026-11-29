CREATE TABLE IF NOT EXISTS path_hints (
    tenant_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    rules_json TEXT NOT NULL CHECK (json_valid(rules_json) AND json_type(rules_json) = 'object'),
    updated_at TEXT NOT NULL
);
