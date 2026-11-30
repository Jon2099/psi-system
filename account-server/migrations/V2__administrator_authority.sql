alter table account_admin
    add column authority text not null default 'platform',
    add constraint account_admin_authority check (authority in ('platform', 'account_operator'));
