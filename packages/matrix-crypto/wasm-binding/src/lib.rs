//! The browser binding of a hybrid-only build.
//!
//! This crate is the cdylib. The patched `matrix-sdk-crypto-wasm` is an rlib
//! dependency (wasm patch 0008), so every export of upstream's binding lands
//! in this module unchanged; this file adds the calls a hybrid-only build
//! needs that upstream's binding has no place for, and nothing else:
//!
//! - `hybridPrekeyHealth` and `hybridRetireAfterRestore`: the prekeys'
//!   upkeep (README, "Rules for anyone building with the feature");
//! - `hybridRoomAlgorithm` and `hybridEncryptionAlgorithm`: the hybrid room
//!   algorithm's name for `m.room.encryption`, and the binding's
//!   `EncryptionAlgorithm` value that stands for it in room settings and
//!   `EncryptionSettings`;
//! - `hybridRoomEventAlgorithm`: which algorithm protected a room event,
//!   from the event's label and its room key's record (the crypto crate's
//!   `EncryptionInfo` still names Megolm v1, open item 5);
//! - `encryptRoomEventChecked` and `encryptStateEventChecked`: upstream's
//!   `encryptRoomEvent` and `encryptStateEvent` panic when the room has no
//!   usable outbound session (open item 42), and a panic traps the whole
//!   WebAssembly instance; these return a `RoomKeyNotSharedError` instead.
//!
//! Nothing here builds an inbound group session or reads a room key out.

use std::{cell::RefCell, collections::HashSet, rc::Rc, time::Duration};

use futures_util::lock::Mutex;
use js_sys::{Error as JsErr, Object, Promise, Reflect};
use matrix_sdk_crypto::{hybrid_olm_glue::ROOM_ALGORITHM, types::EventEncryptionAlgorithm};
use matrix_sdk_crypto_wasm::{encryption::EncryptionAlgorithm, machine::OlmMachine};
use ruma::{OwnedRoomId, SecondsSinceUnixEpoch};
use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

#[wasm_bindgen(typescript_custom_section)]
const HEALTH_TYPE: &str = r#"
/** What the hybrid prekeys' upkeep could not do (see `hybridPrekeyHealth`). */
export interface HybridPrekeyHealth {
    /** The fallback keys moved behind the prekey store's back: call `hybridRetireAfterRestore`. */
    needsRetirement: boolean;
    /** Keys are made and not yet uploaded: send the key upload first. */
    waitingForUpload: boolean;
    /** Reports in a row that found keys waiting for upload. */
    waitingReports: number;
    /** A rotation due and held back until the waiting keys are uploaded, or null. */
    rotationHeldBack: string | null;
    /** The last upkeep's or upload's error, or null once a later one succeeded. */
    lastError: string | null;
}
"#;

/// The name of the error the checked encryptions reject with when the room
/// has no outbound session they may use: share the room key (and send the
/// share's requests) first.
const NOT_SHARED: &str = "RoomKeyNotSharedError";

/// A room key is not used this close to its time-based expiry, so that it
/// cannot expire between the check and upstream's own (which panics).
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// The crypto crate's floor on a session's rotation period
/// (`OutboundGroupSession::safe_rotation_period`).
const MIN_ROTATION_PERIOD: Duration = Duration::from_secs(60 * 60);

thread_local! {
    /// One checked encryption at a time in this module: two at once on a
    /// session one message short of its limit would both pass the check and
    /// the second would reach upstream's panic.
    static ENCRYPTING: Rc<Mutex<()>> = Rc::new(Mutex::new(()));
    /// Outbound sessions whose store write failed after an encryption: the
    /// machine's cached copy then counts more messages than the stored one
    /// this check reads, so they are not used again (rotate them).
    static UNSAVED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn error(message: &str) -> JsValue {
    JsErr::new(message).into()
}

fn not_shared(message: &str) -> JsValue {
    let e = JsErr::new(message);
    e.set_name(NOT_SHARED);
    e.into()
}

fn set(object: &Object, key: &str, value: JsValue) {
    // Setting a plain property on a fresh object cannot fail.
    let _ = Reflect::set(object, &key.into(), &value);
}

fn room_id(room_id: &str) -> Result<OwnedRoomId, JsError> {
    OwnedRoomId::try_from(room_id).map_err(|e| JsError::new(&format!("invalid room id: {e}")))
}

/// The hybrid prekeys' state, as a plain object (`HybridPrekeyHealth`).
/// Read it after each sync: when `needsRetirement` is set, call
/// `hybridRetireAfterRestore` (after sending any waiting key upload);
/// surface `lastError`, `waitingReports` and `rotationHeldBack`.
#[wasm_bindgen(js_name = "hybridPrekeyHealth", unchecked_return_type = "Promise<HybridPrekeyHealth>")]
pub fn hybrid_prekey_health(machine: &OlmMachine) -> Promise {
    let machine = machine.inner().clone();
    future_to_promise(async move {
        let health = machine.hybrid_prekey_health().await.map_err(|e| error(&e.to_string()))?;
        let object = Object::new();
        set(&object, "needsRetirement", health.needs_retirement.into());
        set(&object, "waitingForUpload", health.waiting_for_upload.into());
        // A count in a row: far below 2^53.
        set(&object, "waitingReports", (health.waiting_reports as f64).into());
        let held = health.rotation_held_back.map(|r| format!("{r:?}"));
        set(&object, "rotationHeldBack", held.map_or(JsValue::NULL, Into::into));
        let last = health.last_error.map(|e| e.to_string());
        set(&object, "lastError", last.map_or(JsValue::NULL, Into::into));
        Ok(object.into())
    })
}

/// Retires the reusable hybrid keys at once and makes a new pair: after
/// restoring the device from a copy of its store, whenever a restore cannot
/// be ruled out, and whenever `hybridPrekeyHealth` reports
/// `needsRetirement`. Refused (rejects) while keys wait for upload: send the
/// key upload first.
#[wasm_bindgen(js_name = "hybridRetireAfterRestore", unchecked_return_type = "Promise<void>")]
pub fn hybrid_retire_after_restore(machine: &OlmMachine) -> Promise {
    let machine = machine.inner().clone();
    future_to_promise(async move {
        machine.hybrid_retire_after_restore().await.map_err(|e| error(&e.to_string()))?;
        Ok(JsValue::UNDEFINED)
    })
}

/// The hybrid room algorithm's name: the `algorithm` of a hybrid room's
/// `m.room.encryption` state event.
#[wasm_bindgen(js_name = "hybridRoomAlgorithm")]
pub fn hybrid_room_algorithm() -> String {
    ROOM_ALGORITHM.to_owned()
}

/// The binding's `EncryptionAlgorithm` value that stands for the hybrid room
/// algorithm in this build, for `RoomSettings.algorithm` and
/// `EncryptionSettings.algorithm` (wasm patch 0006 maps it both ways). It is
/// `new EncryptionSettings()`'s default; no other value shares a room key.
#[wasm_bindgen(js_name = "hybridEncryptionAlgorithm")]
pub fn hybrid_encryption_algorithm() -> EncryptionAlgorithm {
    EncryptionAlgorithm::from(EventEncryptionAlgorithm::from(ROOM_ALGORITHM))
}

/// The algorithm that protects a room event: the hybrid room algorithm's
/// name, if the event is labelled with it and the room key it names is held
/// and records it (a room key is recorded so only when it arrived over a
/// hybrid Olm session). Rejects otherwise. Use it with `decryptRoomEvent`,
/// whose `EncryptionInfo` names no algorithm here.
#[wasm_bindgen(js_name = "hybridRoomEventAlgorithm", unchecked_return_type = "Promise<string>")]
pub fn hybrid_room_event_algorithm(
    machine: &OlmMachine,
    event: &str,
    room_id: &str,
) -> Result<Promise, JsError> {
    let room_id = self::room_id(room_id)?;
    let event: Value = serde_json::from_str(event)?;
    let machine = machine.inner().clone();
    Ok(future_to_promise(async move {
        let content = &event["content"];
        if content["algorithm"] != ROOM_ALGORITHM {
            return Err(error("not a hybrid room event"));
        }
        let Some(session_id) = content["session_id"].as_str() else {
            return Err(error("the event names no room key"));
        };
        let session = machine
            .store()
            .get_inbound_group_session(&room_id, session_id)
            .await
            .map_err(|e| error(&e.to_string()))?;
        match session {
            Some(s) if s.algorithm().as_str() == ROOM_ALGORITHM => Ok(ROOM_ALGORITHM.into()),
            Some(_) => Err(error("the room key does not record the hybrid room algorithm")),
            None => Err(error("the room key is not held")),
        }
    }))
}

/// Whether the room's stored outbound session may be used for one more
/// event: present, shared (its share's requests all sent), not invalidated,
/// not expired by count and not within `EXPIRY_MARGIN` of expiring by time,
/// and not left behind by a failed write. Returns its id.
async fn usable_session(
    machine: &matrix_sdk_crypto::OlmMachine,
    room_id: &OwnedRoomId,
) -> Result<String, JsValue> {
    let session = match machine.store().get_outbound_group_session(room_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return Err(not_shared("no room key was shared in this room: share first")),
        Err(e) => return Err(error(&e.to_string())),
    };
    let id = session.session_id().to_owned();
    if !session.shared() {
        return Err(not_shared("the room key's share is not complete: send its requests first"));
    }
    if session.invalidated() || session.expired() || UNSAVED.with(|u| u.borrow().contains(&id)) {
        return Err(not_shared("the room key must be replaced: share again"));
    }
    let pickle = session.pickle().await;
    let period = session.settings().rotation_period.max(MIN_ROTATION_PERIOD);
    let created = u64::from(pickle.creation_time.get());
    let now = u64::from(SecondsSinceUnixEpoch::now().get());
    if now + EXPIRY_MARGIN.as_secs() >= created.saturating_add(period.as_secs()) {
        return Err(not_shared("the room key is about to expire: share again"));
    }
    Ok(id)
}

/// After an encryption whose store write failed, its session is not used
/// again by this module (see `UNSAVED`).
fn forget_on_failure<T, E: std::fmt::Display>(id: String, result: Result<T, E>) -> Result<T, JsValue> {
    result.map_err(|e| {
        UNSAVED.with(|u| u.borrow_mut().insert(id));
        error(&e.to_string())
    })
}

/// Upstream's `encryptRoomEvent`, except that it rejects with a
/// `RoomKeyNotSharedError` where upstream panics (and traps the module):
/// when the room has no outbound session, or one that is not shared yet,
/// invalidated, expired or about to expire. Share the room key (calling
/// `getMissingSessions` until it returns nothing first) and send the
/// share's requests, then call this. Resolves to the encrypted content, as
/// JSON.
#[wasm_bindgen(js_name = "encryptRoomEventChecked", unchecked_return_type = "Promise<string>")]
pub fn encrypt_room_event_checked(
    machine: &OlmMachine,
    room_id: &str,
    event_type: String,
    content: &str,
) -> Result<Promise, JsError> {
    let room_id = self::room_id(room_id)?;
    let content = serde_json::from_str(content)?;
    let machine = machine.inner().clone();
    let lock = ENCRYPTING.with(Rc::clone);
    Ok(future_to_promise(async move {
        let _one = lock.lock().await;
        let id = usable_session(&machine, &room_id).await?;
        let result = machine.encrypt_room_event_raw(&room_id, &event_type, &content).await;
        let result = forget_on_failure(id, result)?;
        Ok(serde_json::to_string(&result.content).map_err(|e| error(&e.to_string()))?.into())
    }))
}

/// Upstream's `encryptStateEvent`, checked as `encryptRoomEventChecked` is.
#[wasm_bindgen(js_name = "encryptStateEventChecked", unchecked_return_type = "Promise<string>")]
pub fn encrypt_state_event_checked(
    machine: &OlmMachine,
    room_id: &str,
    event_type: String,
    state_key: String,
    content: &str,
) -> Result<Promise, JsError> {
    let room_id = self::room_id(room_id)?;
    let content = serde_json::from_str(content)?;
    let machine = machine.inner().clone();
    let lock = ENCRYPTING.with(Rc::clone);
    Ok(future_to_promise(async move {
        let _one = lock.lock().await;
        let id = usable_session(&machine, &room_id).await?;
        let result =
            machine.encrypt_state_event_raw(&room_id, &event_type, &state_key, &content).await;
        let result = forget_on_failure(id, result)?;
        Ok(serde_json::to_string(&result).map_err(|e| error(&e.to_string()))?.into())
    }))
}
