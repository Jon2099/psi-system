GRANT USAGE ON SCHEMA public,psi_archive TO __ROLE__;
GRANT SELECT ON outbox,outbox_dead_letter,consumer_inbox,consumer_inbox_progress,command_result,
    psi_archive.outbox_dead_letter TO __ROLE__;
GRANT INSERT ON command_result,audit_event TO __ROLE__;
GRANT UPDATE (response_status,response_body) ON command_result TO __ROLE__;
GRANT UPDATE (attempts,first_failed_at,dead_at,next_attempt_at) ON outbox TO __ROLE__;
GRANT UPDATE (status,replayed_at,replayed_by) ON outbox_dead_letter TO __ROLE__;
GRANT UPDATE (status,attempts,next_attempt_at,processed_at,dead_at,dead_reason,last_error)
    ON consumer_inbox TO __ROLE__;
