CREATE TABLE IF NOT EXISTS kit_catalogs (
    tenant_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    catalog_json TEXT NOT NULL CHECK (json_valid(catalog_json) AND json_type(catalog_json) = 'object'),
    updated_at TEXT NOT NULL
);
