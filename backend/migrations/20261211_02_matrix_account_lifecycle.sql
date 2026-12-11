-- Migration date: 2026-12-11
--
-- Closing a chat account before the account it belongs to can go, and a
-- durable per-account limit on identity resets (the chat identity bridge,
-- backend/src/modules/matrix-identity/; docs/matrix-identity.md).
--
-- Account deletion now closes the person's Matrix account first: the row
-- moves to `deactivating`, every device is deleted, the account is
-- deactivated with erase on the homeserver, and the row becomes
-- `deactivated`. Only then may the auth user go. The database enforces the
-- order instead of trusting the caller:
--
-- * owner_user_id becomes nullable and its foreign key `on delete set null`.
--   Deleting an auth user therefore UPDATEs the person's row instead of
--   deleting it, and that update is refused (the trigger and the tombstone
--   check below) unless the row is already `deactivated`. A live chat
--   account makes the auth user undeletable until it is closed.
-- * A `deactivated` row whose owner is gone stays as a tombstone: the
--   localpart, the server name, the state and timestamps, with no owner, no
--   re-authentication secret and nothing personal. The unique key on
--   (server_name, localpart) keeps that localpart reserved for ever, so no
--   later row (a service-role delete-then-insert included) can be given the
--   erased account's localpart and be minted tokens for it.
-- * A row in `active`, `deactivating` or `deactivated` cannot be deleted,
--   and a closing or closed row cannot be reopened.
--
-- identity_reset_window_*: identity resets taken in the current 24-hour
-- window, compare-and-set by the backend, so the limit holds across
-- processes and restarts.

alter table public.matrix_accounts
  add column if not exists identity_reset_window_started_at timestamptz,
  add column if not exists identity_reset_window_count integer not null default 0;

alter table public.matrix_accounts alter column owner_user_id drop not null;

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_owner_user_id_fkey;
alter table public.matrix_accounts
  add constraint matrix_accounts_owner_user_id_fkey
  foreign key (owner_user_id) references auth.users(id) on delete set null;

-- Only a closed row may lose its owner, and then it keeps no secret.
alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_tombstone_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_tombstone_check check (
    owner_user_id is not null
    or (state = 'deactivated' and reauth_secret_ciphertext is null)
  );

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_deactivated_at_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_deactivated_at_check check (
    state <> 'deactivated' or deactivated_at is not null
  );

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_reset_window_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_reset_window_check check (identity_reset_window_count >= 0);

create or replace function public.matrix_accounts_identity_immutable()
returns trigger
language plpgsql
set search_path = ''
as $$
begin
  -- The owner may only be cleared, and only on a closed row: that is the
  -- `on delete set null` of a deleted auth user reaching a tombstone.
  if new.owner_user_id is distinct from old.owner_user_id
     and not (old.owner_user_id is not null
              and new.owner_user_id is null
              and old.state = 'deactivated'
              and new.state = 'deactivated') then
    raise exception 'matrix_accounts identity columns are immutable; close the chat account before deleting its owner'
      using errcode = '23514';
  end if;
  if new.server_name is distinct from old.server_name
     or new.localpart is distinct from old.localpart
     or new.kind is distinct from old.kind then
    raise exception 'matrix_accounts identity columns are immutable'
      using errcode = '23514';
  end if;
  if old.state = 'deactivated' and new.state <> 'deactivated' then
    raise exception 'a closed chat account cannot be reopened'
      using errcode = '23514';
  end if;
  if old.state = 'deactivating' and new.state not in ('deactivating', 'deactivated') then
    raise exception 'a closing chat account cannot be reopened'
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

-- A row that is, was, or is becoming a real account is never deleted: a live
-- one would lose the only record of which person it belongs to, and a closed
-- one is the tombstone that keeps its localpart from being reused.
-- `provisioning` and `conflict` rows stay deletable for the operator
-- procedures in docs/matrix-identity.md.
create or replace function public.matrix_accounts_keep_accounts()
returns trigger
language plpgsql
set search_path = ''
as $$
begin
  if old.state in ('active', 'deactivating', 'deactivated') then
    raise exception 'matrix_accounts rows in state % are not deleted', old.state
      using errcode = '23514';
  end if;
  return old;
end;
$$;

revoke all on function public.matrix_accounts_keep_accounts()
  from public, anon, authenticated;

drop trigger if exists matrix_accounts_keep_accounts on public.matrix_accounts;
create trigger matrix_accounts_keep_accounts
  before delete on public.matrix_accounts
  for each row
  execute function public.matrix_accounts_keep_accounts();
