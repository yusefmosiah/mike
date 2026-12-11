//! A store that fails the sync's write on purpose: it wraps another store
//! and, for a save that carries the account, returns an error before
//! handing it on (nothing is written) or after (it is written, and the
//! caller cannot tell). Around a later save of the account it can also let
//! another writer store the account, or stop the process (the save never
//! returns: the test drops the caller, as a crash would). Everything else is
//! the inner store's. The delegation is upstream's own
//! (`store/traits.rs`), as in `upstream_format_store.rs`.

use std::{collections::HashMap, sync::Mutex};

use async_trait::async_trait;
use matrix_sdk_common::cross_process_lock::CrossProcessLockGeneration;
use matrix_sdk_crypto::{
    Account, DeviceData, GossipRequest, SecretInfo, UserIdentityData,
    olm::{
        InboundGroupSession, OlmMessageHash, OutboundGroupSession, PrivateCrossSigningIdentity,
        SenderDataType, Session,
    },
    store::{
        CryptoStore, CryptoStoreError, Result,
        types::{
            BackupKeys, Changes, DehydratedDeviceKey, PendingChanges, RoomKeyCounts,
            RoomKeyWithheldEntry, RoomPendingKeyBundleDetails, RoomSettings,
            StoredRoomKeyBundleData, TrackedUser,
        },
    },
};
use ruma::{
    DeviceId, OwnedDeviceId, RoomId, TransactionId, UserId, events::secret::request::SecretName,
};
use vodozemac::Curve25519PublicKey;
use zeroize::Zeroizing;

/// What happens around a later save of the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Then {
    /// Another writer (another process of the device) loads the account and
    /// stores it once more, just after it.
    Interlope,
    /// The process stops just before the save reaches the store.
    CrashBefore,
    /// The process stops just after the save was stored.
    CrashAfter,
}

/// Where a save of the account fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Before the inner store sees it: nothing is written.
    Before,
    /// After the inner store wrote it: the outcome is unknown to the caller.
    After,
}

#[derive(Debug)]
struct Injected;

impl std::fmt::Display for Injected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("injected store failure")
    }
}

impl std::error::Error for Injected {}

#[derive(Debug)]
pub struct FaultyStore<S> {
    pub inner: S,
    /// The fault for the next saves of the account: how many.
    fault: Mutex<Option<(Fault, usize)>>,
    /// What happens at a later save of the account: after how many others.
    then: Mutex<Option<(Then, usize)>>,
    /// How many saves of the account outside a sync's write (a forget of
    /// kept first messages) to refuse.
    refuse_forgets: Mutex<usize>,
    /// Refuses every save marking a kept first message handled.
    pub poison: std::sync::atomic::AtomicBool,
    /// Told when the process stopped.
    pub crashed: tokio::sync::Notify,
}

impl<S> FaultyStore<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            fault: Mutex::new(None),
            then: Mutex::new(None),
            refuse_forgets: Mutex::new(0),
            poison: Default::default(),
            crashed: tokio::sync::Notify::new(),
        }
    }

    /// `then` happens at the save of the account after the next `skip`.
    pub fn then(&self, then: Then, skip: usize) {
        *self.then.lock().unwrap() = Some((then, skip));
    }

    fn take_then(&self, has_account: bool) -> Option<Then> {
        let mut guard = self.then.lock().unwrap();
        let (then, skip) = guard.as_mut().filter(|_| has_account)?;
        if *skip > 0 {
            *skip -= 1;
            return None;
        }
        let then = *then;
        *guard = None;
        Some(then)
    }

    /// Runs `save` of a write (carrying the account or not) with `then`.
    async fn around(&self, has_account: bool, save: impl Future<Output = Result<()>>) -> Result<()>
    where
        S: CryptoStore,
        S::Error: Into<CryptoStoreError>,
    {
        let then = self.take_then(has_account);
        if then == Some(Then::CrashBefore) {
            return self.crash().await;
        }
        save.await?;
        match then {
            Some(Then::CrashAfter) => self.crash().await,
            Some(Then::Interlope) => {
                let other = self.inner.load_account().await.map_err(Into::into)?;
                let changes = PendingChanges { account: other };
                self.inner
                    .save_pending_changes(changes)
                    .await
                    .map_err(Into::into)
            }
            _ => Ok(()),
        }
    }

    async fn crash(&self) -> Result<()> {
        self.crashed.notify_one();
        std::future::pending().await
    }

    /// Refuses the next `times` saves of the account outside a sync's write.
    pub fn refuse_forgets(&self, times: usize) {
        *self.refuse_forgets.lock().unwrap() = times;
    }

    fn refused(&self) -> bool {
        let mut refuse = self.refuse_forgets.lock().unwrap();
        let refused = *refuse > 0;
        *refuse = refuse.saturating_sub(1);
        refused
    }

    /// Fails the next `times` saves of the account at `fault`.
    pub fn fail(&self, fault: Fault, times: usize) {
        *self.fault.lock().unwrap() = Some((fault, times));
    }

    fn take(&self, changes: &Changes) -> Option<Fault> {
        let mut guard = self.fault.lock().unwrap();
        let (fault, times) = guard.as_mut().filter(|_| changes.account.is_some())?;
        let fault = *fault;
        *times -= 1;
        if *times == 0 {
            *guard = None;
        }
        Some(fault)
    }
}

#[async_trait]
impl<S> CryptoStore for FaultyStore<S>
where
    S: CryptoStore,
    S::Error: Into<CryptoStoreError>,
{
    type Error = CryptoStoreError;

    async fn load_account(&self) -> Result<Option<Account>> {
        self.inner.load_account().await.map_err(Into::into)
    }

    async fn save_pending_changes(&self, changes: PendingChanges) -> Result<()> {
        let has_account = changes.account.is_some();
        if has_account && self.refused() {
            return Err(CryptoStoreError::backend(Injected));
        }
        let save = async {
            self.inner
                .save_pending_changes(changes)
                .await
                .map_err(Into::into)
        };
        self.around(has_account, save).await
    }

    async fn load_identity(&self) -> Result<Option<PrivateCrossSigningIdentity>> {
        self.inner.load_identity().await.map_err(Into::into)
    }

    async fn save_changes(&self, changes: Changes) -> Result<()> {
        let marks = changes.message_hashes.iter();
        let marked = marks
            .into_iter()
            .any(|h| h.sender_key.starts_with("x-hybrid-olm.handled:"));
        if marked && self.poison.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CryptoStoreError::backend(Injected));
        }
        let fault = self.take(&changes);
        if fault == Some(Fault::Before) {
            return Err(CryptoStoreError::backend(Injected));
        }
        let has_account = changes.account.is_some();
        let save = async { self.inner.save_changes(changes).await.map_err(Into::into) };
        self.around(has_account, save).await?;
        if fault == Some(Fault::After) {
            return Err(CryptoStoreError::backend(Injected));
        }
        Ok(())
    }

    async fn save_inbound_group_sessions(
        &self,
        sessions: Vec<InboundGroupSession>,
        backed_up_to_version: Option<&str>,
    ) -> Result<()> {
        self.inner
            .save_inbound_group_sessions(sessions, backed_up_to_version)
            .await
            .map_err(Into::into)
    }

    async fn get_sessions(&self, sender_key: &str) -> Result<Option<Vec<Session>>> {
        self.inner
            .get_sessions(sender_key)
            .await
            .map_err(Into::into)
    }

    async fn get_inbound_group_session(
        &self,
        room_id: &RoomId,
        session_id: &str,
    ) -> Result<Option<InboundGroupSession>> {
        self.inner
            .get_inbound_group_session(room_id, session_id)
            .await
            .map_err(Into::into)
    }

    async fn get_inbound_group_sessions(&self) -> Result<Vec<InboundGroupSession>> {
        self.inner
            .get_inbound_group_sessions()
            .await
            .map_err(Into::into)
    }

    async fn get_inbound_group_sessions_by_room_id(
        &self,
        room_id: &RoomId,
    ) -> Result<Vec<InboundGroupSession>> {
        self.inner
            .get_inbound_group_sessions_by_room_id(room_id)
            .await
            .map_err(Into::into)
    }

    async fn get_inbound_group_sessions_for_device_batch(
        &self,
        curve_key: Curve25519PublicKey,
        sender_data_type: SenderDataType,
        after_session_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<InboundGroupSession>> {
        self.inner
            .get_inbound_group_sessions_for_device_batch(
                curve_key,
                sender_data_type,
                after_session_id,
                limit,
            )
            .await
            .map_err(Into::into)
    }

    async fn inbound_group_session_counts(
        &self,
        backup_version: Option<&str>,
    ) -> Result<RoomKeyCounts> {
        self.inner
            .inbound_group_session_counts(backup_version)
            .await
            .map_err(Into::into)
    }
    async fn inbound_group_sessions_for_backup(
        &self,
        backup_version: &str,
        limit: usize,
    ) -> Result<Vec<InboundGroupSession>> {
        self.inner
            .inbound_group_sessions_for_backup(backup_version, limit)
            .await
            .map_err(Into::into)
    }

    async fn mark_inbound_group_sessions_as_backed_up(
        &self,
        backup_version: &str,
        room_and_session_ids: &[(&RoomId, &str)],
    ) -> Result<()> {
        self.inner
            .mark_inbound_group_sessions_as_backed_up(backup_version, room_and_session_ids)
            .await
            .map_err(Into::into)
    }

    async fn reset_backup_state(&self) -> Result<()> {
        self.inner.reset_backup_state().await.map_err(Into::into)
    }

    async fn load_backup_keys(&self) -> Result<BackupKeys> {
        self.inner.load_backup_keys().await.map_err(Into::into)
    }

    async fn load_dehydrated_device_pickle_key(&self) -> Result<Option<DehydratedDeviceKey>> {
        self.inner
            .load_dehydrated_device_pickle_key()
            .await
            .map_err(Into::into)
    }

    async fn delete_dehydrated_device_pickle_key(&self) -> Result<(), Self::Error> {
        self.inner
            .delete_dehydrated_device_pickle_key()
            .await
            .map_err(Into::into)
    }

    async fn get_outbound_group_session(
        &self,
        room_id: &RoomId,
    ) -> Result<Option<OutboundGroupSession>> {
        self.inner
            .get_outbound_group_session(room_id)
            .await
            .map_err(Into::into)
    }

    async fn load_tracked_users(&self) -> Result<Vec<TrackedUser>> {
        self.inner.load_tracked_users().await.map_err(Into::into)
    }

    async fn save_tracked_users(&self, users: &[(&UserId, bool)]) -> Result<()> {
        self.inner
            .save_tracked_users(users)
            .await
            .map_err(Into::into)
    }

    async fn get_device(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
    ) -> Result<Option<DeviceData>> {
        self.inner
            .get_device(user_id, device_id)
            .await
            .map_err(Into::into)
    }

    async fn get_user_devices(
        &self,
        user_id: &UserId,
    ) -> Result<HashMap<OwnedDeviceId, DeviceData>> {
        self.inner
            .get_user_devices(user_id)
            .await
            .map_err(Into::into)
    }

    async fn get_own_device(&self) -> Result<DeviceData> {
        self.inner.get_own_device().await.map_err(Into::into)
    }

    async fn get_user_identity(&self, user_id: &UserId) -> Result<Option<UserIdentityData>> {
        self.inner
            .get_user_identity(user_id)
            .await
            .map_err(Into::into)
    }

    async fn is_message_known(&self, message_hash: &OlmMessageHash) -> Result<bool> {
        self.inner
            .is_message_known(message_hash)
            .await
            .map_err(Into::into)
    }

    async fn get_outgoing_secret_requests(
        &self,
        request_id: &TransactionId,
    ) -> Result<Option<GossipRequest>> {
        self.inner
            .get_outgoing_secret_requests(request_id)
            .await
            .map_err(Into::into)
    }

    async fn get_secret_request_by_info(
        &self,
        secret_info: &SecretInfo,
    ) -> Result<Option<GossipRequest>> {
        self.inner
            .get_secret_request_by_info(secret_info)
            .await
            .map_err(Into::into)
    }

    async fn get_unsent_secret_requests(&self) -> Result<Vec<GossipRequest>> {
        self.inner
            .get_unsent_secret_requests()
            .await
            .map_err(Into::into)
    }

    async fn delete_outgoing_secret_requests(&self, request_id: &TransactionId) -> Result<()> {
        self.inner
            .delete_outgoing_secret_requests(request_id)
            .await
            .map_err(Into::into)
    }

    async fn get_secrets_from_inbox(
        &self,
        secret_name: &SecretName,
    ) -> Result<Vec<Zeroizing<String>>> {
        self.inner
            .get_secrets_from_inbox(secret_name)
            .await
            .map_err(Into::into)
    }

    async fn delete_secrets_from_inbox(&self, secret_name: &SecretName) -> Result<()> {
        self.inner
            .delete_secrets_from_inbox(secret_name)
            .await
            .map_err(Into::into)
    }

    async fn get_withheld_info(
        &self,
        room_id: &RoomId,
        session_id: &str,
    ) -> Result<Option<RoomKeyWithheldEntry>, Self::Error> {
        self.inner
            .get_withheld_info(room_id, session_id)
            .await
            .map_err(Into::into)
    }

    async fn get_withheld_sessions_by_room_id(
        &self,
        room_id: &RoomId,
    ) -> Result<Vec<RoomKeyWithheldEntry>, Self::Error> {
        self.inner
            .get_withheld_sessions_by_room_id(room_id)
            .await
            .map_err(Into::into)
    }

    async fn get_room_settings(&self, room_id: &RoomId) -> Result<Option<RoomSettings>> {
        self.inner
            .get_room_settings(room_id)
            .await
            .map_err(Into::into)
    }

    async fn get_received_room_key_bundle_data(
        &self,
        room_id: &RoomId,
        user_id: &UserId,
    ) -> Result<Option<StoredRoomKeyBundleData>> {
        self.inner
            .get_received_room_key_bundle_data(room_id, user_id)
            .await
            .map_err(Into::into)
    }

    async fn has_downloaded_all_room_keys(&self, room_id: &RoomId) -> Result<bool, Self::Error> {
        self.inner
            .has_downloaded_all_room_keys(room_id)
            .await
            .map_err(Into::into)
    }

    async fn get_pending_key_bundle_details_for_room(
        &self,
        room_id: &RoomId,
    ) -> Result<Option<RoomPendingKeyBundleDetails>, Self::Error> {
        self.inner
            .get_pending_key_bundle_details_for_room(room_id)
            .await
            .map_err(Into::into)
    }

    async fn get_all_rooms_pending_key_bundles(
        &self,
    ) -> Result<Vec<RoomPendingKeyBundleDetails>, Self::Error> {
        self.inner
            .get_all_rooms_pending_key_bundles()
            .await
            .map_err(Into::into)
    }

    async fn get_custom_value(&self, key: &str) -> Result<Option<Vec<u8>>, Self::Error> {
        self.inner.get_custom_value(key).await.map_err(Into::into)
    }

    async fn set_custom_value(&self, key: &str, value: Vec<u8>) -> Result<(), Self::Error> {
        self.inner
            .set_custom_value(key, value)
            .await
            .map_err(Into::into)
    }

    async fn remove_custom_value(&self, key: &str) -> Result<(), Self::Error> {
        self.inner
            .remove_custom_value(key)
            .await
            .map_err(Into::into)
    }

    async fn try_take_leased_lock(
        &self,
        lease_duration_ms: u32,
        key: &str,
        holder: &str,
    ) -> Result<Option<CrossProcessLockGeneration>, Self::Error> {
        self.inner
            .try_take_leased_lock(lease_duration_ms, key, holder)
            .await
            .map_err(Into::into)
    }

    async fn next_batch_token(&self) -> Result<Option<String>, Self::Error> {
        self.inner.next_batch_token().await.map_err(Into::into)
    }

    async fn delete_next_batch_token(&self) -> Result<(), Self::Error> {
        self.inner
            .delete_next_batch_token()
            .await
            .map_err(Into::into)
    }

    async fn close(&self) -> Result<(), Self::Error> {
        self.inner.close().await.map_err(Into::into)
    }

    async fn reopen(&self) -> Result<(), Self::Error> {
        self.inner.reopen().await.map_err(Into::into)
    }

    async fn get_size(&self) -> Result<Option<usize>, Self::Error> {
        self.inner.get_size().await.map_err(Into::into)
    }
}
