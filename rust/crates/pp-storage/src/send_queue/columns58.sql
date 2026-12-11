ALTER TABLE printer_send_queue ADD COLUMN estimated_duration_seconds INTEGER CHECK (estimated_duration_seconds IS NULL OR estimated_duration_seconds BETWEEN 1 AND 9007199254740991)
ALTER TABLE printer_send_queue ADD COLUMN estimated_grams REAL CHECK (estimated_grams IS NULL OR estimated_grams > 0)
ALTER TABLE printer_send_queue ADD COLUMN filament_color_id TEXT CHECK (filament_color_id IS NULL OR length(filament_color_id) BETWEEN 1 AND 200)
ALTER TABLE print_link_grams ADD COLUMN estimated_duration_seconds INTEGER CHECK (estimated_duration_seconds IS NULL OR estimated_duration_seconds BETWEEN 1 AND 9007199254740991)
