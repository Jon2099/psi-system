-- Retain the first observed delivery failure when retrying under a new lease.
ALTER TABLE outbox ADD COLUMN first_failed_at timestamptz;
