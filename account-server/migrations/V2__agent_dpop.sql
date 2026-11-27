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
