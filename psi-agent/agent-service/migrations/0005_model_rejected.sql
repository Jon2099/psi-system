alter table agent_model_attempt
    drop constraint agent_model_attempt_outcome_check,
    add constraint agent_model_attempt_outcome_check
        check (outcome in (
            'completed', 'timeout', 'temporary', 'throttled', 'configuration', 'invalid_output', 'rejected'
        ));
