create table agent_tenant (
    org_id uuid primary key,
    active_limit integer not null default 8 check (active_limit >= 8),
    queue_limit integer not null default 128 check (queue_limit > 0),
    timezone text not null default 'Asia/Shanghai',
    week_start smallint not null default 0 check (week_start between 0 and 6),
    calendar_revision bigint not null default 1
);
create table agent_conversation (
    id uuid primary key,
    issuer text not null,
    subject uuid not null,
    org_id uuid not null references agent_tenant(org_id),
    created_at timestamptz not null default clock_timestamp(),
    deleted_at timestamptz,
    next_turn bigint not null default 1,
    last_activity_at timestamptz not null default clock_timestamp()
);
create index agent_conversation_owner on agent_conversation
    (org_id, issuer, subject, last_activity_at desc, id desc) where deleted_at is null;
create table agent_run (
    id uuid primary key,
    conversation_id uuid not null references agent_conversation(id) on delete cascade,
    message_id uuid not null unique,
    turn_seq bigint not null,
    grant_id uuid not null,
    credential_ref uuid not null,
    request_hash bytea not null,
    input jsonb not null,
    received_at timestamptz not null,
    deadline timestamptz not null,
    timezone text not null,
    week_start smallint not null,
    calendar_revision bigint not null,
    status text not null check (status in ('queued','running','completed','clarification','failed','cancelled')),
    lease_epoch bigint not null default 0,
    lease_until timestamptz,
    claim_digest bytea,
    next_event_seq bigint not null default 1,
    model_attempts integer not null default 0,
    tool_attempts integer not null default 0,
    plan jsonb,
    receipts jsonb not null default '{}'::jsonb,
    answer jsonb,
    error_code text,
    finished_at timestamptz,
    unique (conversation_id, turn_seq)
);
create index agent_run_queue on agent_run (received_at, id) where status in ('queued','running');
create table agent_command (
    conversation_id uuid not null references agent_conversation(id) on delete cascade,
    key text not null,
    request_hash bytea not null,
    run_id uuid not null references agent_run(id) on delete cascade,
    primary key (conversation_id, key)
);
create index agent_command_run on agent_command(run_id);
create table agent_event (
    run_id uuid not null references agent_run(id) on delete cascade,
    seq bigint not null,
    kind text not null,
    payload jsonb not null,
    created_at timestamptz not null default clock_timestamp(),
    primary key (run_id, seq)
);
create index agent_event_retention on agent_event(created_at, run_id, seq);
create table agent_evidence (
    id uuid primary key,
    run_id uuid not null references agent_run(id) on delete cascade,
    descriptor jsonb not null
);
create index agent_evidence_run on agent_evidence(run_id);
create table agent_memory (
    org_id uuid not null,
    issuer text not null,
    subject uuid not null,
    client_id text not null,
    key text not null,
    version bigint not null,
    value jsonb,
    updated_at timestamptz not null default clock_timestamp(),
    primary key (org_id, issuer, subject, client_id, key)
);
create table agent_proof_replay (
    jkt text not null,
    jti_digest bytea not null,
    expires_at timestamptz not null,
    primary key (jkt, jti_digest)
);
create index agent_proof_expiry on agent_proof_replay(expires_at);
create table agent_activity (
    org_id uuid not null,
    issuer text not null,
    subject uuid not null,
    operation text not null,
    bucket bigint not null,
    used integer not null,
    updated_at timestamptz not null default clock_timestamp(),
    primary key (org_id, issuer, subject, operation, bucket)
);
create index agent_activity_expiry on agent_activity(updated_at);
create table agent_delete_log (
    id uuid primary key,
    org_id uuid not null,
    issuer text not null,
    subject uuid not null,
    resource text not null,
    resource_key text not null,
    version bigint,
    deleted_at timestamptz not null default clock_timestamp()
);

create table agent_quota_revision (
    singleton boolean primary key default true check (singleton),
    revision bigint not null,
    digest bytea not null
);
insert into agent_quota_revision(singleton,revision,digest) values(true,0,''::bytea);

alter table agent_delete_log add column client_id text;
alter table agent_delete_log add column archived_at timestamptz;
create index agent_delete_log_delivery on agent_delete_log(deleted_at,id) where archived_at is null;
create index agent_delete_log_lookup on agent_delete_log
    (org_id,issuer,subject,resource,resource_key,version);

create table agent_stream_lease (
    id uuid primary key,
    org_id uuid not null,
    issuer text not null,
    subject uuid not null,
    expires_at timestamptz not null
);
create index agent_stream_lease_scope on agent_stream_lease(org_id,issuer,subject,expires_at);
create index agent_stream_lease_expiry on agent_stream_lease(expires_at);

alter table agent_run add column model_route jsonb;

create table agent_model_attempt (
    run_id uuid not null references agent_run(id) on delete cascade,
    target text not null,
    started_at timestamptz not null default clock_timestamp(),
    primary key (run_id,target)
);

alter table agent_conversation add column history_revision bigint not null default 0
    check (history_revision >= 0);
alter table agent_conversation add unique (org_id,id);

create table agent_conversation_summary (
    org_id uuid not null,
    conversation_id uuid not null,
    revision bigint not null default 0 check (revision >= 0),
    covered_through bigint not null default 0 check (covered_through >= 0),
    schema_version integer not null default 1 check (schema_version = 1),
    source_revision bigint not null check (source_revision >= 0),
    policy_revision bigint not null check (policy_revision > 0),
    items jsonb not null default '[]' check (jsonb_typeof(items) = 'array' and jsonb_array_length(items) <= 68),
    updated_at timestamptz not null default clock_timestamp(),
    primary key (org_id,conversation_id),
    foreign key (org_id,conversation_id) references agent_conversation(org_id,id) on delete cascade
);

alter table agent_run add column history_attempts integer not null default 0
    check (history_attempts between 0 and 6);

create function agent_note_history_edit() returns trigger language plpgsql as $$
begin
    if old.status in ('completed','clarification','failed','cancelled')
        and (new.input,new.plan,new.answer) is distinct from (old.input,old.plan,old.answer) then
        update agent_conversation set history_revision=history_revision+1
        where id=old.conversation_id;
    end if;
    return new;
end;
$$;
create trigger agent_run_history_revision after update of input,plan,answer on agent_run
    for each row execute function agent_note_history_edit();

create function agent_note_evidence_edit() returns trigger language plpgsql as $$
begin
    if tg_op = 'DELETE' or new.descriptor is distinct from old.descriptor then
        update agent_conversation c set history_revision=history_revision+1
        from agent_run r
        where r.id=old.run_id and c.id=r.conversation_id and c.deleted_at is null;
    end if;
    return null;
end;
$$;

create trigger agent_evidence_history_revision after update of descriptor or delete on agent_evidence
    for each row execute function agent_note_evidence_edit();

create function agent_note_history_removal() returns trigger language plpgsql as $$
begin
    update agent_conversation set history_revision=history_revision+1
    where id=old.conversation_id and deleted_at is null;
    return null;
end;
$$;

create trigger agent_run_history_removal after delete on agent_run
    for each row execute function agent_note_history_removal();

alter table agent_model_attempt
    add column reserved_input_tokens integer check (reserved_input_tokens >= 0),
    add column reserved_output_tokens integer check (reserved_output_tokens >= 0),
    add column prompt_tokens integer check (prompt_tokens >= 0),
    add column completion_tokens integer check (completion_tokens >= 0),
    add column outcome text check (outcome in ('completed', 'timeout', 'temporary', 'throttled', 'configuration', 'invalid_output'));

create index agent_model_attempt_retention on agent_model_attempt (started_at);

alter table agent_tenant
    add column accounting_periods jsonb not null default '[]' check (jsonb_typeof(accounting_periods) = 'array');

alter table agent_run
    add column previous_accounting_period jsonb check (jsonb_typeof(previous_accounting_period) = 'object');

create table agent_calendar_revision (
    singleton boolean primary key default true check (singleton),
    revision bigint not null check (revision > 0),
    digest bytea not null
);
insert into agent_calendar_revision(revision, digest) values(1, ''::bytea);

create or replace function agent_note_history_edit() returns trigger language plpgsql as $$
begin
    if old.status in ('completed','clarification','failed','cancelled')
        and (new.status,new.input,new.plan,new.answer,new.turn_seq,new.message_id)
            is distinct from (old.status,old.input,old.plan,old.answer,old.turn_seq,old.message_id) then
        update agent_conversation set history_revision=history_revision+1
        where id=old.conversation_id and deleted_at is null;
    end if;
    return new;
end;
$$;

drop trigger agent_run_history_revision on agent_run;
create trigger agent_run_history_revision after update of status,input,plan,answer,turn_seq,message_id on agent_run
    for each row execute function agent_note_history_edit();

alter table agent_run add column contract_version smallint not null default 1
    check (contract_version > 0);

create table agent_tool_batch (
    run_id uuid not null references agent_run(id) on delete cascade,
    step_no smallint not null check (step_no between 0 and 12),
    plan_digest bytea not null check (octet_length(plan_digest) = 32),
    primary key (run_id, step_no)
);

create table agent_tool_call (
    run_id uuid not null,
    step_no smallint not null,
    position smallint not null check (position between 0 and 11),
    request_digest bytea not null check (octet_length(request_digest) = 32),
    attempts smallint not null default 0 check (attempts between 0 and 2),
    last_epoch bigint,
    result_digest bytea check (octet_length(result_digest) = 32),
    snapshot jsonb check (jsonb_typeof(snapshot) = 'object'),
    primary key (run_id, step_no, position),
    foreign key (run_id, step_no) references agent_tool_batch(run_id, step_no) on delete cascade,
    check ((attempts = 0) = (last_epoch is null)),
    check (last_epoch >= 0),
    check (result_digest is null or attempts > 0),
    check (snapshot is null or result_digest is not null)
);

create sequence agent_tenant_claim_order;
alter table agent_tenant add column last_claim_order bigint;
alter sequence agent_tenant_claim_order owned by agent_tenant.last_claim_order;

create table agent_tenant_slot (
    org_id uuid not null references agent_tenant(org_id),
    slot_no integer not null check (slot_no > 0),
    run_id uuid not null unique references agent_run(id) on delete cascade,
    epoch bigint not null,
    lease_until timestamptz not null,
    primary key (org_id, slot_no)
);

-- Keep the slot in the run transaction even while older API and Worker binaries are draining.
lock table agent_run in share row exclusive mode;

insert into agent_tenant_slot (org_id, slot_no, run_id, epoch, lease_until)
select c.org_id, row_number() over (partition by c.org_id order by r.received_at, r.id),
       r.id, r.lease_epoch, r.lease_until
from agent_run r join agent_conversation c on c.id = r.conversation_id
where r.status = 'running';

create function agent_sync_tenant_slot() returns trigger language plpgsql as $$
declare
    organization uuid;
    active_limit integer;
    occupied integer;
    available_slot integer;
begin
    if tg_op = 'UPDATE' and old.status = 'running' then
        if new.status = 'running' then
            update agent_tenant_slot set epoch = new.lease_epoch, lease_until = new.lease_until
            where run_id = old.id and epoch = old.lease_epoch;
        else
            delete from agent_tenant_slot where run_id = old.id and epoch = old.lease_epoch;
        end if;
        if not found then
            raise exception 'active run has no matching tenant slot';
        end if;
    elsif new.status = 'running' then
        select c.org_id into strict organization
        from agent_conversation c where c.id = new.conversation_id;
        select q.active_limit into strict active_limit
        from agent_tenant q where q.org_id = organization for no key update;
        select count(*) into occupied from agent_tenant_slot where org_id = organization;
        if occupied >= active_limit then
            raise exception 'tenant active run limit reached';
        end if;
        select candidate into strict available_slot
        from generate_series(1, occupied + 1) candidate
        where not exists (
            select 1 from agent_tenant_slot s where s.org_id = organization and s.slot_no = candidate
        )
        order by candidate limit 1;
        insert into agent_tenant_slot (org_id, slot_no, run_id, epoch, lease_until)
        values (organization, available_slot, new.id, new.lease_epoch, new.lease_until);
    end if;
    return null;
end;
$$;

create trigger agent_run_sync_tenant_slot
after insert or update of status, lease_epoch, lease_until on agent_run
for each row execute function agent_sync_tenant_slot();

create table agent_restore_state (
    singleton boolean primary key default true check (singleton),
    restore_id uuid not null,
    last_seq bigint check (last_seq >= 0)
);

create table agent_tenant_activity (
    org_id uuid not null references agent_tenant(org_id),
    operation text not null,
    bucket bigint not null,
    used integer not null check (used > 0),
    primary key (org_id, operation, bucket)
);
create index agent_tenant_activity_expiry on agent_tenant_activity(bucket);

create table agent_subject_model_usage (
    org_id uuid not null references agent_tenant(org_id),
    issuer text not null,
    subject uuid not null,
    day_utc date not null,
    tokens bigint not null check (tokens >= 0),
    primary key (org_id, issuer, subject, day_utc)
);
create index agent_subject_model_usage_expiry on agent_subject_model_usage(day_utc);

lock table agent_model_attempt in share row exclusive mode;

insert into agent_subject_model_usage (org_id, issuer, subject, day_utc, tokens)
select c.org_id, c.issuer, c.subject, (a.started_at at time zone 'UTC')::date,
       sum(coalesce(a.prompt_tokens, a.reserved_input_tokens, 0)::bigint
           + coalesce(a.completion_tokens, a.reserved_output_tokens, 0))
from agent_model_attempt a
join agent_run r on r.id = a.run_id
join agent_conversation c on c.id = r.conversation_id
where a.started_at >= (((clock_timestamp() at time zone 'UTC')::date - 1)::timestamp at time zone 'UTC')
group by 1, 2, 3, 4;

create function agent_account_model_usage() returns trigger language plpgsql as $$
declare
    owner_org uuid;
    owner_issuer text;
    owner_subject uuid;
    usage_day date := (new.started_at at time zone 'UTC')::date;
    new_tokens bigint := coalesce(new.prompt_tokens, new.reserved_input_tokens, 0)::bigint
                       + coalesce(new.completion_tokens, new.reserved_output_tokens, 0);
    old_tokens bigint;
    daily_limit constant bigint := 1048576;
begin
    select c.org_id, c.issuer, c.subject into strict owner_org, owner_issuer, owner_subject
    from agent_run r join agent_conversation c on c.id = r.conversation_id
    where r.id = new.run_id;

    if tg_op = 'INSERT' then
        insert into agent_subject_model_usage as total (org_id, issuer, subject, day_utc, tokens)
        select owner_org, owner_issuer, owner_subject, usage_day, new_tokens
        where new_tokens <= daily_limit
        on conflict (org_id, issuer, subject, day_utc) do update set tokens = total.tokens + excluded.tokens
        where total.tokens + excluded.tokens <= daily_limit;
        if not found then
            raise exception 'subject model token limit reached' using errcode = 'P7501';
        end if;
    else
        old_tokens := coalesce(old.prompt_tokens, old.reserved_input_tokens, 0)::bigint
                    + coalesce(old.completion_tokens, old.reserved_output_tokens, 0);
        if old_tokens <> new_tokens then
            update agent_subject_model_usage set tokens = tokens + new_tokens - old_tokens
            where org_id = owner_org and issuer = owner_issuer and subject = owner_subject and day_utc = usage_day;
        end if;
    end if;
    return null;
end;
$$;

-- Only a newly inserted attempt reserves tokens. Removing history keeps the usage already incurred.
create trigger agent_model_attempt_subject_usage
after insert or update of prompt_tokens, completion_tokens on agent_model_attempt
for each row execute function agent_account_model_usage();
