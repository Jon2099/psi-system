alter table agent_run
    add column explanation_attempts integer not null default 0
        check (explanation_attempts between 0 and model_attempts);

alter table agent_model_attempt
    add column stage text not null default 'intent' check (stage in ('intent', 'explanation')),
    drop constraint agent_model_attempt_pkey,
    add primary key (run_id,stage,target);
