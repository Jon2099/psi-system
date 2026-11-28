create table agent_vault (
    id uuid primary key,
    run_id uuid not null,
    expires_at timestamptz not null,
    sealed bytea not null
);
create index agent_vault_expiry on agent_vault(expires_at);

create table agent_delete_archive_head (
    singleton boolean primary key default true check (singleton),
    last_seq bigint not null check (last_seq>=0)
);
insert into agent_delete_archive_head(singleton,last_seq) values(true,0);
create table agent_delete_archive (
    seq bigint primary key check (seq>0),
    id uuid not null unique,
    org_id uuid not null,
    issuer text not null,
    subject uuid not null,
    client_id text,
    resource text not null check (resource in ('conversation','memory')),
    resource_key text not null,
    version bigint,
    deleted_at timestamptz not null
);
