-- 账号、登录会话和 OAuth 授权
create table account (
    id uuid primary key,
    login_name text not null check (char_length(login_name) between 1 and 128),
    login_key text collate "C" not null unique check (char_length(login_key) between 1 and 128),
    status text not null check (status in ('active', 'disabled')),
    version bigint not null default 1 check (version > 0),
    created_at timestamptz not null default now(),
    activated_at timestamptz
);
create index account_by_status on account (status, id);

create table login_name_reservation (
    name_digest bytea primary key check (octet_length(name_digest) = 32)
);

create table password_credential (
    account_id uuid primary key references account,
    password_hash text not null check (char_length(password_hash) between 1 and 1024),
    changed_at timestamptz not null default now()
);

create table activation_ticket (
    token_digest bytea primary key check (octet_length(token_digest) = 32),
    account_id uuid not null references account,
    expires_at timestamptz not null,
    consumed_at timestamptz,
    revoked_at timestamptz,
    purpose text not null check (purpose in ('activate', 'reset')),
    delivery_channel text not null check (delivery_channel in ('manual', 'external')),
    delivered_at timestamptz
);
create index activation_ticket_expiry on activation_ticket (expires_at);
create index activation_ticket_by_account on activation_ticket (account_id);
create unique index credential_ticket_current
    on activation_ticket (account_id, purpose) where consumed_at is null and revoked_at is null;

create table account_admin (
    account_id uuid primary key references account,
    granted_at timestamptz not null default now(),
    granted_by uuid references account,
    revoked_at timestamptz
);
create index account_admin_by_grantor on account_admin (granted_by) where granted_by is not null;

create table admin_command (
    actor_id uuid not null references account,
    operation text not null,
    idem_key text not null,
    request_hash bytea check (octet_length(request_hash) = 32),
    response_status integer not null check (response_status between 200 and 599),
    response_body jsonb not null check (jsonb_typeof(response_body) = 'object'),
    target_subject_id uuid references account,
    created_at timestamptz not null default now(),
    primary key (actor_id, operation, idem_key)
);
create index admin_command_by_subject on admin_command (target_subject_id) where target_subject_id is not null;
create index admin_command_by_time on admin_command (created_at);

create table oauth_client (
    client_id text primary key,
    name text not null check (char_length(name) between 1 and 128),
    kind text not null check (kind in ('public', 'confidential')),
    secret_hash text,
    previous_secret_hash text,
    previous_secret_expires_at timestamptz,
    enabled boolean not null default true,
    allow_refresh boolean not null default false,
    version bigint not null default 1 check (version > 0),
    check ((kind = 'confidential') = (secret_hash is not null)),
    check ((previous_secret_hash is null) = (previous_secret_expires_at is null)),
    check (kind = 'confidential' or previous_secret_hash is null)
);

create table client_redirect (
    client_id text not null references oauth_client,
    redirect_uri text not null,
    primary key (client_id, redirect_uri)
);
create table client_post_logout_redirect (
    client_id text not null references oauth_client,
    redirect_uri text not null,
    primary key (client_id, redirect_uri)
);
create table client_audience (
    client_id text not null references oauth_client,
    audience text not null,
    enabled boolean not null default true,
    primary key (client_id, audience)
);

create table login_session (
    id uuid primary key,
    account_id uuid not null references account,
    cookie_digest bytea not null unique check (octet_length(cookie_digest) = 32),
    authenticated_at timestamptz not null,
    expires_at timestamptz not null check (expires_at > authenticated_at),
    revoked_at timestamptz
);
create index login_session_by_account on login_session (account_id, id);
create index login_session_expiry on login_session (expires_at);

create table oauth_grant (
    id uuid primary key,
    session_id uuid not null references login_session,
    client_id text not null,
    audience text not null,
    scopes text[] not null,
    issued_at timestamptz not null default now(),
    revoked_at timestamptz,
    foreign key (client_id, audience) references client_audience
);
create index oauth_grant_by_session on oauth_grant (session_id, id);
create index oauth_grant_by_client_audience on oauth_grant (client_id, audience, id);

create table authorization_code (
    code_digest bytea primary key check (octet_length(code_digest) = 32),
    grant_id uuid not null unique references oauth_grant,
    redirect_uri text not null,
    nonce text not null,
    pkce_s256_challenge text not null check (char_length(pkce_s256_challenge) = 43),
    expires_at timestamptz not null,
    used_at timestamptz
);
create index authorization_code_expiry on authorization_code (expires_at);

create table refresh_token (
    id uuid primary key,
    grant_id uuid not null references oauth_grant,
    token_digest bytea not null unique check (octet_length(token_digest) = 32),
    previous_id uuid unique,
    issued_at timestamptz not null default now(),
    expires_at timestamptz not null check (expires_at > issued_at),
    used_at timestamptz,
    unique (grant_id, id),
    foreign key (grant_id, previous_id) references refresh_token (grant_id, id)
);
create unique index refresh_token_unspent on refresh_token (grant_id) where used_at is null;
create index refresh_token_expiry on refresh_token (expires_at);

create table oidc_browser_interaction (
    interaction_digest bytea primary key check (octet_length(interaction_digest) = 32),
    browser_digest bytea not null check (octet_length(browser_digest) = 32),
    csrf_digest bytea not null check (octet_length(csrf_digest) = 32),
    kind text not null check (kind in ('login', 'consent', 'logout')),
    client_id text references oauth_client,
    session_id uuid references login_session,
    request_params jsonb not null check (jsonb_typeof(request_params) = 'object'),
    created_at timestamptz not null default now(),
    expires_at timestamptz not null check (expires_at > created_at),
    consumed_at timestamptz,
    check (kind = 'logout' or client_id is not null),
    check (kind = 'login' or session_id is not null)
);
create index oidc_interaction_expiry on oidc_browser_interaction (expires_at);
create index oidc_interaction_by_client on oidc_browser_interaction (client_id) where client_id is not null;
create index oidc_interaction_by_session on oidc_browser_interaction (session_id) where session_id is not null;

create table login_rate_window (
    window_started_at timestamptz not null,
    dimension text not null check (dimension in ('source', 'source_login', 'login')),
    key_digest bytea not null check (octet_length(key_digest) = 32),
    attempts integer not null check (attempts > 0),
    primary key (window_started_at, dimension, key_digest)
);

-- 内网限流与外部票据投递
create table internal_rate_window (
    window_started_at timestamptz not null,
    dimension text not null check (dimension in ('member_subject', 'mcp_directory')),
    key_digest bytea not null check (octet_length(key_digest) = 32),
    attempts integer not null check (attempts > 0),
    primary key (window_started_at, dimension, key_digest)
);

create table account_ticket_delivery (
    id uuid primary key,
    ticket_digest bytea not null unique references activation_ticket(token_digest),
    sealed_payload bytea,
    status text not null default 'pending' check (status in ('pending','delivered','failed','discarded')),
    attempts integer not null default 0 check (attempts >= 0),
    attempts_since_retry integer not null default 0 check (attempts_since_retry >= 0),
    next_attempt_at timestamptz not null default now(),
    lease_id uuid,
    lease_until timestamptz,
    last_error text,
    created_at timestamptz not null default now(),
    delivered_at timestamptz,
    check ((status in ('pending','failed')) = (sealed_payload is not null)),
    check ((status = 'delivered') = (delivered_at is not null)),
    check ((lease_id is null) = (lease_until is null))
);
create index ticket_delivery_due on account_ticket_delivery (next_attempt_at,id) where status='pending';
create index ticket_delivery_terminal on account_ticket_delivery (created_at) where status<>'pending';

-- Agent 委托
create table delegation_edge (
    actor_client text not null,
    source_aud text not null,
    target_aud text not null,
    version bigint not null default 1 check (version > 0),
    enabled boolean not null default true,
    allowed_scopes text[] not null check (cardinality(allowed_scopes) > 0),
    updated_at timestamptz not null default now(),
    primary key (actor_client, source_aud, target_aud),
    foreign key (actor_client, target_aud) references client_audience,
    check ((actor_client = 'agent-worker' and source_aud = 'agent-api' and target_aud = 'agent-mcp')
        or (actor_client = 'agent-gateway' and source_aud = 'agent-mcp'
            and target_aud in ('account-mcp','psi-mcp','finance-mcp','payment-mcp')))
);
create index delegation_by_target on delegation_edge (actor_client, target_aud);

create table agent_grant_context (
    grant_id uuid primary key references oauth_grant,
    org_id uuid not null
);

create table agent_grant_edge (
    grant_id uuid not null references agent_grant_context,
    actor_client text not null,
    source_aud text not null,
    target_aud text not null,
    consented_version bigint not null check (consented_version > 0),
    primary key (grant_id, actor_client, source_aud, target_aud),
    foreign key (actor_client, source_aud, target_aud) references delegation_edge
);
create index agent_grant_by_edge on agent_grant_edge (actor_client, source_aud, target_aud);

create table delegated_token (
    id uuid primary key,
    token_digest bytea not null unique check (octet_length(token_digest) = 32),
    grant_id uuid not null,
    parent_id uuid,
    actor_client text not null,
    source_aud text not null,
    target_aud text not null,
    scopes text[] not null check (cardinality(scopes) > 0),
    issued_at timestamptz not null,
    expires_at timestamptz not null,
    revoked_at timestamptz,
    unique (grant_id, id),
    foreign key (grant_id, actor_client, source_aud, target_aud) references agent_grant_edge,
    foreign key (grant_id, parent_id) references delegated_token (grant_id, id),
    check (expires_at > issued_at and expires_at <= issued_at + interval '120 seconds'),
    check (parent_id is distinct from id),
    check ((parent_id is null and source_aud = 'agent-api' and target_aud = 'agent-mcp')
        or (parent_id is not null and source_aud = 'agent-mcp'))
);
create index delegated_by_parent on delegated_token (grant_id, parent_id);
create index delegated_by_edge on delegated_token (grant_id, actor_client, source_aud, target_aud);
create index delegated_token_expiry on delegated_token (expires_at);
create index delegated_pending_expiry on delegated_token (expires_at, id)
    where revoked_at is null;

-- 审计事件及按月分区
create table identity_audit (
    id bigint generated always as identity,
    occurred_at timestamptz not null default now(),
    action text not null check (action in (
        'login', 'logout', 'session_revoke', 'token_revoke', 'account_create', 'account_status',
        'account_rename', 'ticket_issue', 'ticket_consume', 'ticket_retry', 'client_config',
        'audience_config', 'key_rotate', 'admin_grant', 'admin_revoke', 'delegation_config'
    )),
    actor_id uuid references account,
    subject_id uuid references account,
    target_kind text,
    target_id text,
    reason text check (char_length(reason) between 1 and 500),
    detail jsonb not null default '{}' check (jsonb_typeof(detail) = 'object'),
    request_id text,
    correlation_id text,
    source_ref text,
    outcome text not null check (outcome in ('success', 'failure', 'denied')),
    primary key (occurred_at, id),
    check ((target_kind is null) = (target_id is null))
) partition by range (occurred_at);
create index audit_by_subject on identity_audit (subject_id, occurred_at desc);
create index audit_by_actor on identity_audit (actor_id, occurred_at desc);

create function prepare_audit_partitions() returns void
language plpgsql security definer set search_path = pg_catalog, public set timezone = 'UTC' as $$
declare
    boundary date := date_trunc('month', current_date)::date;
    next_boundary date;
    partition_name text;
begin
    perform pg_advisory_xact_lock(82751243);
    for month_offset in 0..3 loop
        next_boundary := (boundary + interval '1 month')::date;
        partition_name := 'identity_audit_' || to_char(boundary, 'YYYYMM');
        if to_regclass('public.' || partition_name) is null then
            execute format('create table public.%I partition of public.identity_audit for values from (%L) to (%L)',
                           partition_name, boundary, next_boundary);
        end if;
        boundary := next_boundary;
    end loop;
end;
$$;
revoke execute on function prepare_audit_partitions() from public;
grant execute on function prepare_audit_partitions() to psi_account_cleanup;
select prepare_audit_partitions();

-- 运行、维护和投递角色权限
grant usage on schema public to psi_account_runtime;
grant select, insert, update on account, password_credential, activation_ticket,
    oauth_client, client_audience, login_session, oauth_grant, authorization_code,
    refresh_token, oidc_browser_interaction, login_rate_window to psi_account_runtime;
grant select, insert on client_redirect, client_post_logout_redirect to psi_account_runtime;
grant delete on client_redirect, client_post_logout_redirect to psi_account_runtime;
grant select, insert on login_name_reservation, admin_command to psi_account_runtime;
grant select on account_admin to psi_account_runtime;
grant insert on identity_audit to psi_account_runtime;
grant select on delegation_edge to psi_account_runtime;
grant select, insert on agent_grant_context, agent_grant_edge, delegated_token to psi_account_runtime;
grant update (revoked_at) on delegated_token to psi_account_runtime;
grant select, insert, update on internal_rate_window to psi_account_runtime;
grant select, insert, update on account_ticket_delivery to psi_account_runtime;

grant usage on schema public to psi_account_cleanup, psi_account_delivery;
grant select, delete on login_rate_window, internal_rate_window, oidc_browser_interaction, admin_command,
    account_ticket_delivery, activation_ticket, delegated_token, agent_grant_edge, agent_grant_context,
    refresh_token, authorization_code, oauth_grant, login_session to psi_account_cleanup;
grant select on oauth_client to psi_account_cleanup;
grant update (revoked_at) on login_session, activation_ticket, oauth_grant, delegated_token to psi_account_cleanup;
grant update (previous_secret_hash, previous_secret_expires_at) on oauth_client to psi_account_cleanup;
grant update (status, sealed_payload, lease_id, lease_until) on account_ticket_delivery to psi_account_cleanup;

grant select (id,status) on account to psi_account_delivery;
grant select on activation_ticket, account_ticket_delivery to psi_account_delivery;
grant update (delivered_at) on activation_ticket to psi_account_delivery;
grant update on account_ticket_delivery to psi_account_delivery;

alter table client_audience add column dpop_mode text not null default 'off'
    check (dpop_mode = 'off' or (audience = 'agent-api' and dpop_mode in ('optional','required')));
alter table oauth_grant add column dpop_jkt text
    check (dpop_jkt is null or (audience = 'agent-api' and dpop_jkt ~ '^[A-Za-z0-9_-]{43}$'));

-- Only verified proofs at the account token endpoint share this namespace.
create table token_dpop_replay (
    jkt text collate "C" not null,
    jti_digest bytea not null,
    expires_at timestamptz not null,
    primary key (jkt, jti_digest)
);
create index token_dpop_replay_expiry on token_dpop_replay(expires_at);
grant insert, select on token_dpop_replay to psi_account_runtime;
grant select, delete on token_dpop_replay to psi_account_cleanup;
