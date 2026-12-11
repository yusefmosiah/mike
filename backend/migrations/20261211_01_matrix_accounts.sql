-- Migration date: 2026-12-11
--
-- One Matrix account on this install's homeserver per person (the chat
-- identity bridge, backend/src/modules/matrix-identity/). The bridge creates
-- the account through shared-secret registration and mints short-lived login
-- tokens for the localpart recorded here, and only for that localpart. It
-- never holds, sees or stores an end-to-end key, a device or a Matrix access
-- token. See docs/matrix-identity.md.
--
-- localpart: random, `p` + 20 base32 characters, chosen once and never
--   derived from the email, the display name or the product name. Neither
--   it nor the owner nor the server name may change after insert (trigger
--   below): a changed localpart would make the bridge sign in as someone else.
-- state: provisioning -> active; conflict when the localpart was found taken
--   by an account the bridge did not create (refused, never adopted, needs an
--   operator); deactivating -> deactivated are reserved for account deletion
--   (no behaviour yet).
-- reauth_secret_*: the account's re-authentication password, AES-256-GCM
--   encrypted by the backend (iv and tag beside it, as user_api_keys stores
--   keys). Kept only under the identity-reset default (D-IDENTITY-RESET);
--   null in no-reset mode once the account is active.
create table if not exists public.matrix_accounts (
  id uuid primary key default gen_random_uuid(),
  kind text not null default 'person',
  owner_user_id uuid not null references auth.users(id) on delete cascade,
  server_name text not null,
  localpart text not null,
  state text not null default 'provisioning',
  reauth_secret_ciphertext text,
  reauth_secret_iv text,
  reauth_secret_tag text,
  provisioning_attempts integer not null default 0,
  provisioning_lease_until timestamptz,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now(),
  provisioned_at timestamptz,
  conflict_detected_at timestamptz,
  deactivation_requested_at timestamptz,
  deactivated_at timestamptz,
  constraint matrix_accounts_kind_check check (kind in ('person')),
  constraint matrix_accounts_state_check
    check (state in ('provisioning', 'active', 'conflict', 'deactivating', 'deactivated')),
  constraint matrix_accounts_localpart_format check (localpart ~ '^p[a-z2-7]{20}$'),
  constraint matrix_accounts_server_name_check
    check (char_length(server_name) between 1 and 255),
  constraint matrix_accounts_reauth_secret_complete check (
    (reauth_secret_ciphertext is null and reauth_secret_iv is null and reauth_secret_tag is null)
    or (reauth_secret_ciphertext is not null and reauth_secret_iv is not null and reauth_secret_tag is not null)
  ),
  constraint matrix_accounts_home_localpart_key unique (server_name, localpart)
);

-- One person account per person per home. Partial so that agent principals
-- (a later kind) can share an owner.
create unique index if not exists matrix_accounts_one_person_per_home
  on public.matrix_accounts(owner_user_id, server_name)
  where kind = 'person';

create or replace function public.matrix_accounts_identity_immutable()
returns trigger
language plpgsql
set search_path = ''
as $$
begin
  if new.owner_user_id is distinct from old.owner_user_id
     or new.server_name is distinct from old.server_name
     or new.localpart is distinct from old.localpart
     or new.kind is distinct from old.kind then
    raise exception 'matrix_accounts identity columns are immutable'
      using errcode = '23514';
  end if;
  return new;
end;
$$;

revoke all on function public.matrix_accounts_identity_immutable()
  from public, anon, authenticated;

drop trigger if exists matrix_accounts_identity_immutable on public.matrix_accounts;
create trigger matrix_accounts_identity_immutable
  before update on public.matrix_accounts
  for each row
  execute function public.matrix_accounts_identity_immutable();

alter table public.matrix_accounts enable row level security;
revoke all on table public.matrix_accounts from public, anon, authenticated;
grant select, insert, update, delete on public.matrix_accounts to service_role;
