-- Store only routing metadata for a conflicting delivery; the incoming body may contain business data.
ALTER TABLE inbox_conflict ADD COLUMN envelope_summary jsonb;
