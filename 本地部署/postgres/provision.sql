\getenv migration_password PSI_MIGRATION_PASSWORD
\getenv runtime_password PSI_RUNTIME_PASSWORD
\getenv cleanup_password PSI_CLEANUP_PASSWORD
\getenv delivery_password PSI_DELIVERY_PASSWORD
\getenv business_password PSI_BUSINESS_PASSWORD
\getenv finance_password PSI_FINANCE_PASSWORD
\getenv agent_password PSI_AGENT_PASSWORD

select pg_advisory_lock(82751240);
select format('create role %I login password %L', name, password)
from (values ('psi_account_migrator', :'migration_password'), ('psi_account_runtime', :'runtime_password'),
             ('psi_account_cleanup', :'cleanup_password'), ('psi_account_delivery', :'delivery_password'),
             ('psi_business', :'business_password'), ('psi_finance', :'finance_password'),
             ('psi_agent', :'agent_password')) roles(name, password)
where not exists (select 1 from pg_roles where rolname = name)
\gexec

select format('create database %I owner %I', name, owner)
from (values ('psi_account', 'psi_account_migrator'), ('psi_business', 'psi_business'),
             ('psi_finance', 'psi_finance'), ('psi_agent', 'psi_agent')) databases(name, owner)
where not exists (select 1 from pg_database where datname = name)
\gexec

revoke connect on database psi_account, psi_business, psi_finance, psi_agent from public;
grant connect on database psi_account to psi_account_runtime, psi_account_cleanup, psi_account_delivery;
