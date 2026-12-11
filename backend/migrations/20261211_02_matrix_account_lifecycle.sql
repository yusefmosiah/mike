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
-- Identity resets (docs/matrix-identity.md, "Identity reset"):
--
-- * identity_reset_times: when this account's recent identity resets were
--   authorised, in database time. At most three in any rolling 24 hours,
--   taken by public.matrix_take_identity_reset_slot under a row lock, so the
--   limit holds across processes and restarts.
-- * identity_reset_session_*: the homeserver's interactive-auth session id of
--   the reset just authorised, sealed like the re-authentication password,
--   and when it must be closed. Synapse keeps a completed session usable for
--   48 hours; the backend closes it (overwrites its completed stage with the
--   sink account's, below) when the client reports it finished, or at
--   identity_reset_session_close_after at the latest, then clears these.
-- * kind 'reset_sink': one account per home, created by the backend, owned by
--   no one, whose only use is closing those sessions. It is never a person's:
--   it has no owner, no token is ever minted for it (minting looks rows up by
--   owner), and its kind can never change.

alter table public.matrix_accounts
  drop column if exists identity_reset_window_started_at,
  drop column if exists identity_reset_window_count;

alter table public.matrix_accounts
  add column if not exists identity_reset_times timestamptz[] not null default '{}',
  add column if not exists identity_reset_session_ciphertext text,
  add column if not exists identity_reset_session_iv text,
  add column if not exists identity_reset_session_tag text,
  add column if not exists identity_reset_session_close_after timestamptz;

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_kind_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_kind_check check (kind in ('person', 'reset_sink'));

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_reset_session_complete;
alter table public.matrix_accounts
  add constraint matrix_accounts_reset_session_complete check (
    (identity_reset_session_ciphertext is null and identity_reset_session_iv is null
      and identity_reset_session_tag is null and identity_reset_session_close_after is null)
    or (identity_reset_session_ciphertext is not null and identity_reset_session_iv is not null
      and identity_reset_session_tag is not null and identity_reset_session_close_after is not null)
  );

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_reset_times_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_reset_times_check check (cardinality(identity_reset_times) <= 16);

-- The sink belongs to no one and takes no part in resets itself.
alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_sink_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_sink_check check (
    kind <> 'reset_sink'
    or (owner_user_id is null and identity_reset_session_ciphertext is null
        and cardinality(identity_reset_times) = 0)
  );

-- One working sink per home; a retired (deactivated) one stays as a
-- tombstone and a new one can be made (docs/matrix-identity.md, "Rotating").
drop index if exists public.matrix_accounts_one_sink_per_home;
create unique index matrix_accounts_one_sink_per_home
  on public.matrix_accounts(server_name)
  where kind = 'reset_sink' and state <> 'deactivated';

alter table public.matrix_accounts alter column owner_user_id drop not null;

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_owner_user_id_fkey;
alter table public.matrix_accounts
  add constraint matrix_accounts_owner_user_id_fkey
  foreign key (owner_user_id) references auth.users(id) on delete set null;

-- Only a closed row may lose its owner, and then it keeps no secret and no
-- reset history. (The sink never had an owner.)
alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_tombstone_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_tombstone_check check (
    owner_user_id is not null
    or kind = 'reset_sink'
    or (state = 'deactivated' and reauth_secret_ciphertext is null
        and identity_reset_session_ciphertext is null
        and cardinality(identity_reset_times) = 0)
  );

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_deactivated_at_check;
alter table public.matrix_accounts
  add constraint matrix_accounts_deactivated_at_check check (
    state <> 'deactivated' or deactivated_at is not null
  );

alter table public.matrix_accounts
  drop constraint if exists matrix_accounts_reset_window_check;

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

-- Take one identity reset for an active person row and record the session to
-- close, in one locked step, in database time. Returns:
--   'taken'      recorded; the caller may release the stage;
--   'limited'    p_max resets already within p_window;
--   'pending'    a previous reset's session is not closed yet (close it first);
--   'not_active' no active person row with this id.
create or replace function public.matrix_take_identity_reset_slot(
  p_account_id uuid,
  p_max integer,
  p_window interval,
  p_close_after interval,
  p_session_ciphertext text,
  p_session_iv text,
  p_session_tag text
)
returns text
language plpgsql
set search_path = ''
as $$
declare
  v_row public.matrix_accounts%rowtype;
  v_recent timestamptz[];
begin
  select * into v_row
    from public.matrix_accounts
   where id = p_account_id and kind = 'person' and state = 'active'
   for update;
  if not found then
    return 'not_active';
  end if;
  if v_row.identity_reset_session_ciphertext is not null then
    return 'pending';
  end if;
  select coalesce(array_agg(t order by t), '{}')
    into v_recent
    from unnest(v_row.identity_reset_times) as t
   where t > now() - p_window;
  if cardinality(v_recent) >= p_max then
    return 'limited';
  end if;
  update public.matrix_accounts
     set identity_reset_times = v_recent || now(),
         identity_reset_session_ciphertext = p_session_ciphertext,
         identity_reset_session_iv = p_session_iv,
         identity_reset_session_tag = p_session_tag,
         identity_reset_session_close_after = now() + p_close_after,
         updated_at = now()
   where id = p_account_id;
  return 'taken';
end;
$$;

revoke all on function public.matrix_take_identity_reset_slot(uuid, integer, interval, interval, text, text, text)
  from public, anon, authenticated;
grant execute on function public.matrix_take_identity_reset_slot(uuid, integer, interval, interval, text, text, text)
  to service_role;

-- When this person's sign-in credentials last changed, read from GoTrue's
-- own records (v2.189.0), for the chat bridge's cooling-off rule
-- (docs/matrix-identity.md, "Fresh sign-in"): removing chat devices and
-- resetting a chat identity are refused for a while after any of these, so a
-- stolen session that changes the password and signs in again with it gains
-- nothing at once. Only the one time is returned; nothing of the records.
--
--   auth.audit_log_entries, actor = this person:
--     user_updated_password   a password change (recovery included)
--     user_modified           an email (or phone) change requested or
--                             confirmed, or a password change; this app calls
--                             GoTrue's user update for nothing else
--     factor_unenrolled, factor_deleted   an MFA factor removed
--     identity_unlinked       a sign-in method unlinked
--     passkey_created, passkey_updated, passkey_deleted
--   auth.audit_log_entries, an admin acting on this person
--   (traits.user_id): user_modified, factor_updated
--   auth.mfa_factors.created_at   an MFA factor added (any status)
--   auth.identities.created_at    a sign-in method linked after sign-up
--
-- Not counted: a password-recovery REQUEST (anyone can make one for any
-- address, so counting it would let a stranger block these routes) and a
-- sign-in with a recovery link (it changes nothing; the password change that
-- usually follows does count). GoTrue writes the audit rows only while
-- GOTRUE_AUDIT_LOG_DISABLE_POSTGRES is unset (the default).
create or replace function public.auth_latest_credential_change(p_user_id uuid)
returns timestamptz
language sql
stable
security definer
set search_path = ''
as $$
  select greatest(
    (select max(e.created_at)
       from auth.audit_log_entries as e
      where e.payload ->> 'actor_id' = p_user_id::text
        and e.payload ->> 'action' in (
          'user_updated_password', 'user_modified', 'factor_unenrolled', 'factor_deleted',
          'identity_unlinked', 'passkey_created', 'passkey_updated', 'passkey_deleted')),
    (select max(e.created_at)
       from auth.audit_log_entries as e
      where e.payload -> 'traits' ->> 'user_id' = p_user_id::text
        and e.payload ->> 'action' in ('user_modified', 'factor_updated')),
    (select max(f.created_at) from auth.mfa_factors as f where f.user_id = p_user_id),
    (select max(i.created_at)
       from auth.identities as i
       join auth.users as u on u.id = i.user_id
      where i.user_id = p_user_id
        and i.created_at > u.created_at + interval '1 minute')
  );
$$;

revoke all on function public.auth_latest_credential_change(uuid)
  from public, anon, authenticated;
grant execute on function public.auth_latest_credential_change(uuid)
  to service_role;
