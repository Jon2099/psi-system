alter table agent_run
    add column prompt_fingerprint text check (prompt_fingerprint ~ '^[0-9a-f]{64}$');

alter table agent_model_attempt
    add column prompt_fingerprint text check (prompt_fingerprint ~ '^[0-9a-f]{64}$'),
    add column request_bytes integer check (request_bytes > 0);

alter table agent_tenant
    add column subject_model_daily_tokens bigint not null default 1048576
        check (subject_model_daily_tokens between 1 and 2147483647);

-- Keep historical usage intact, including usage whose receipts were deleted.
create or replace function agent_account_model_usage() returns trigger language plpgsql as $$
declare
    owner_org uuid;
    owner_issuer text;
    owner_subject uuid;
    usage_day date := (new.started_at at time zone 'UTC')::date;
    new_tokens bigint := coalesce(new.prompt_tokens, new.reserved_input_tokens, 0)::bigint
                       + coalesce(new.completion_tokens, new.reserved_output_tokens, 0);
    old_tokens bigint;
    daily_limit bigint;
begin
    select c.org_id, c.issuer, c.subject, t.subject_model_daily_tokens
    into strict owner_org, owner_issuer, owner_subject, daily_limit
    from agent_run r
    join agent_conversation c on c.id = r.conversation_id
    join agent_tenant t on t.org_id = c.org_id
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

