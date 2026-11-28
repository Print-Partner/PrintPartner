CREATE TABLE IF NOT EXISTS notification_webhooks (
  id TEXT PRIMARY KEY CHECK (length(id) >= 1),
  tenant_id TEXT NOT NULL,
  url TEXT NOT NULL CHECK (length(url) >= 1),
  events_json TEXT NOT NULL CHECK (json_valid(events_json) AND json_type(events_json) = 'array'),
  secret TEXT,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  created_at TEXT NOT NULL CHECK (length(created_at) >= 1),
  updated_at TEXT NOT NULL CHECK (length(updated_at) >= 1)
);
CREATE INDEX IF NOT EXISTS notification_webhooks_tenant
  ON notification_webhooks (tenant_id, id);
CREATE TABLE IF NOT EXISTS notification_deliveries (
  id INTEGER PRIMARY KEY,
  tenant_id TEXT NOT NULL,
  event_key TEXT NOT NULL CHECK (length(event_key) >= 1),
  event_type TEXT NOT NULL CHECK (length(event_type) >= 1),
  target_kind TEXT NOT NULL CHECK (target_kind IN ('webhook', 'discord', 'home_assistant')),
  target_id TEXT NOT NULL CHECK (length(target_id) >= 1),
  payload_json TEXT NOT NULL CHECK (json_valid(payload_json)),
  state TEXT NOT NULL CHECK (state IN ('pending', 'sending', 'delivered', 'failed', 'unknown', 'dismissed')),
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  last_status INTEGER CHECK (last_status IS NULL OR (last_status >= 100 AND last_status <= 599)),
  last_error TEXT,
  created_at TEXT NOT NULL CHECK (length(created_at) >= 1),
  updated_at TEXT NOT NULL CHECK (length(updated_at) >= 1),
  UNIQUE (tenant_id, event_key, target_kind, target_id)
);
CREATE INDEX IF NOT EXISTS notification_deliveries_state
  ON notification_deliveries (tenant_id, state, id);
