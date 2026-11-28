\getenv vault_password PSI_AGENT_VAULT_PASSWORD
select pg_advisory_lock(82751240);
select format('create role psi_agent_vault login password %L', :'vault_password')
where not exists (select 1 from pg_roles where rolname='psi_agent_vault')
\gexec
select 'create database psi_agent_vault owner psi_agent_vault'
where not exists (select 1 from pg_database where datname='psi_agent_vault')
\gexec
revoke connect on database psi_agent_vault from public;
