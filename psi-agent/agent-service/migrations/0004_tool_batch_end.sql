-- A full 12-step business plan may finish at step 13 without reserving a call.
alter table agent_tool_batch
    drop constraint agent_tool_batch_step_no_check,
    add constraint agent_tool_batch_step_no_check check (step_no between 0 and 13);

alter table agent_tool_call
    add constraint agent_tool_call_step_no_check check (step_no between 0 and 12);
