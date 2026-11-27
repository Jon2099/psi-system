ALTER TABLE report_dirty ADD COLUMN dirty_since timestamptz;
UPDATE report_dirty SET dirty_since=marked_at;
ALTER TABLE report_dirty ALTER COLUMN dirty_since SET DEFAULT now(),
    ALTER COLUMN dirty_since SET NOT NULL;
