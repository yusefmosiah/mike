//! The browser binding of a hybrid-only build.
//!
//! This crate is the cdylib. The patched `matrix-sdk-crypto-wasm` is an rlib
//! dependency (wasm patch 0008), so every export of upstream's binding lands
//! in this module unchanged; this file adds the calls a hybrid-only build
//! needs that upstream's binding has no place for, and nothing else:
//!
//! - `hybridModuleHealthy`: false once anything in this module has panicked
//!   (a panic traps the WebAssembly instance; see "A panic" below);
//! - `hybridPrekeyHealth` and `hybridRetireAfterRestore`: the prekeys'
//!   upkeep (README, "Rules for anyone building with the feature");
//! - `hybridRoomAlgorithm` and `hybridEncryptionAlgorithm`: the hybrid room
//!   algorithm's name for `m.room.encryption`, and the binding's
//!   `EncryptionAlgorithm` value that stands for it in `EncryptionSettings`;
//! - `hybridSetRoomEncryption` and `hybridGetRoomEncryption`: a room's
//!   stored settings, written only ever with the hybrid room algorithm and
//!   read back with the algorithm's real name (upstream's `getRoomSettings`
//!   reports a hybrid room as Megolm v1);
//! - `encryptRoomEventChecked` and `encryptStateEventChecked`: upstream's
//!   `encryptRoomEvent` and `encryptStateEvent` panic when the room has no
//!   usable outbound session (open item 42), and on content that is JSON but
//!   not an object; these reject instead;
//! - `decryptRoomEventChecked`: upstream's `decryptRoomEvent` together with
//!   the hybrid room algorithm, which it reports only for an event that
//!   decrypted, under a room key recorded as hybrid (the crypto crate's
//!   `EncryptionInfo` still names Megolm v1, open item 5).
//!
//! Nothing here builds an inbound group session or reads a room key out.
//!
//! # One machine per store
//!
//! The checked encryptions read the room's outbound session from the store,
//! while upstream encrypts with the machine's cached copy. The two agree only
//! while one `OlmMachine` owns the store: a second machine on the same store
//! (another tab, or a second `initialize` in this one) has its own cache, and
//! the check is then unsound. The cross-tab owner lock is S3.7e.
//!
//! # A panic
//!
//! This build aborts on panic: a panic runs the panic hook and then executes
//! `unreachable`, which traps. A trap unwinds nothing: no destructor runs, so
//! anything held at the time (a lock guard, a `RefCell` borrow, wasm-bindgen's
//! borrow of a JavaScript-owned object) stays held. What the caller sees
//! depends on where the trap happened:
//!
//! - in a synchronous export: the call throws `RuntimeError: unreachable`;
//!   the module keeps working, but the object it was called on stays
//!   borrowed, so later calls on it (`free()` and `close()` included) throw;
//! - inside a future (most exports return a promise): in a browser that
//!   promise never settles and the rest of the module keeps running; in Node
//!   the trap is an uncaught exception and ends the process.
//!
//! The panic hook installed here (chained after upstream's, which logs to the
//! console) marks the module stopped and wakes every call waiting on the
//! checked encryptions' gate. From then on every export of this crate
//! rejects (or throws) a `ModuleStoppedError` at once, and
//! `hybridModuleHealthy()` returns false, so a driver can time out a pending
//! upstream promise against it instead of hanging. It cannot see a trap that
//! does not go through Rust's panic machinery: a stack overflow, an
//! allocation failure (which aborts without the hook), or a trap in the C
//! code compiled into the module.

use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    future::poll_fn,
    rc::Rc,
    task::{Poll, Waker},
    time::Duration,
};

use js_sys::{Error as JsErr, Object, Promise, Reflect, TypeError};
use matrix_sdk_crypto::{
    hybrid_olm_glue::ROOM_ALGORITHM, store::types::RoomSettings,
    types::events::room::encrypted::EncryptedEvent, types::EventEncryptionAlgorithm,
};
use matrix_sdk_crypto_wasm::{
    encryption::{DecryptionSettings, EncryptionAlgorithm},
    error::MegolmDecryptionError,
    machine::OlmMachine,
    responses::DecryptedRoomEvent,
};
use ruma::{
    events::{AnyMessageLikeEventContent, AnyStateEventContent},
    serde::Raw,
    OwnedRoomId, SecondsSinceUnixEpoch,
};
use serde_json::{value::to_raw_value, Map, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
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

/** A room's encryption settings, as `hybridSetRoomEncryption` takes them. */
export interface HybridRoomEncryptionOptions {
    /** Share the room key only with devices we trust. Default false. */
    onlyAllowTrustedDevices?: boolean;
    /** Encrypt state events too. Default false. */
    encryptStateEvents?: boolean;
    /** `rotation_period_ms` of the room's `m.room.encryption`, if it names one. */
    sessionRotationPeriodMs?: number;
    /** `rotation_period_msgs` of the room's `m.room.encryption`, if it names one. */
    sessionRotationPeriodMessages?: number;
}

/** A room's stored encryption settings, as `hybridGetRoomEncryption` reads them. */
export interface HybridRoomEncryption {
    /** The algorithm's real name: the hybrid room algorithm, or (for settings stored by upstream's `setRoomSettings`) another, which this build does not send under. */
    algorithm: string;
    onlyAllowTrustedDevices: boolean;
    encryptStateEvents: boolean;
    sessionRotationPeriodMs: number | null;
    sessionRotationPeriodMessages: number | null;
}

/** A room event that decrypted under a hybrid room key (see `decryptRoomEventChecked`). */
export interface HybridDecryptedRoomEvent {
    /** Upstream's result: the plaintext event, the sender and its device, and `shieldState(strict)`. */
    decrypted: DecryptedRoomEvent;
    /** The algorithm that protected the event: always the hybrid room algorithm. */
    algorithm: string;
}
"#;

/// The checked encryptions reject with this name when the room has no
/// outbound session they may use: share the room key (and send the share's
/// requests) first.
const NOT_SHARED: &str = "RoomKeyNotSharedError";

/// The name of the error for an event, a room key or a room's settings
/// under another algorithm than the hybrid room algorithm.
const NOT_HYBRID: &str = "NotHybridError";

/// The name of the error every export of this crate gives once the module
/// has panicked.
const STOPPED: &str = "ModuleStoppedError";

/// A room key is not used this close to its time-based expiry, so that it
/// cannot expire between the check and upstream's own (which panics).
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// The crypto crate's floor on a session's rotation period
/// (`OutboundGroupSession::safe_rotation_period`).
const MIN_ROTATION_PERIOD: Duration = Duration::from_secs(60 * 60);

/// One checked encryption at a time in this module: two at once on a
/// session one message short of its limit would both pass the check and the
/// second would reach upstream's panic. Not a `futures` mutex: after a trap
/// its holder never releases it, and the panic hook must be able to wake
/// everything waiting on it (`stop`).
#[derive(Default)]
struct Gate {
    busy: Cell<bool>,
    waiting: RefCell<VecDeque<Waker>>,
}

/// The gate, held; released when dropped (on every exit path that returns).
struct Held(Rc<Gate>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.busy.set(false);
        self.0.wake_all();
    }
}

impl Gate {
    fn wake_all(&self) {
        // Taken out first, so that no borrow is held while wakers run.
        let waiting = match self.waiting.try_borrow_mut() {
            Ok(mut w) => std::mem::take(&mut *w),
            Err(_) => return,
        };
        for w in waiting {
            w.wake();
        }
    }

    async fn enter(self: Rc<Self>) -> Result<Held, JsValue> {
        poll_fn(|cx| {
            if stopped() {
                return Poll::Ready(Err(stopped_error()));
            }
            if !self.busy.replace(true) {
                return Poll::Ready(Ok(Held(Rc::clone(&self))));
            }
            if let Ok(mut w) = self.waiting.try_borrow_mut() {
                w.push_back(cx.waker().clone());
            }
            Poll::Pending
        })
        .await
    }
}

thread_local! {
    /// Set by the panic hook: the module has trapped (or is about to).
    static STOPPED_FLAG: Cell<bool> = const { Cell::new(false) };
    static GATE: Rc<Gate> = Rc::new(Gate::default());
    /// Outbound sessions whose encryption failed (its store write, most
    /// likely): the machine's cached copy may count more messages than the
    /// stored one this check reads, so they are not used again; the machine's
    /// copy is also discarded, so that the next share makes a new one.
    static UNSAVED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Chains our panic hook after upstream's. Upstream's start function calls
/// `console_error_panic_hook::set_once()`, which replaces any hook; calling
/// it here first makes upstream's call a no-op whichever start runs first,
/// and ours then wraps it. Private: it adds no export.
#[wasm_bindgen(start, private)]
pub fn install_panic_hook() {
    console_error_panic_hook::set_once();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        stop();
        previous(info);
    }));
}

fn stop() {
    STOPPED_FLAG.with(|s| s.set(true));
    // `try_with`: the hook may run while thread-locals are being torn down.
    let _ = GATE.try_with(|g| g.wake_all());
}

fn stopped() -> bool {
    STOPPED_FLAG.with(Cell::get)
}

fn named(name: &str, message: &str) -> JsValue {
    let e = JsErr::new(message);
    e.set_name(name);
    e.into()
}

fn stopped_error() -> JsValue {
    named(
        STOPPED,
        "the crypto module stopped after a panic: reload the page (or restart the process) \
         before using it again",
    )
}

fn error(message: &str) -> JsValue {
    JsErr::new(message).into()
}

fn type_error(message: &str) -> JsValue {
    TypeError::new(message).into()
}

/// A promise of `future`, or a promise already rejected with
/// `ModuleStoppedError` once the module has stopped.
fn promise<F>(future: F) -> Promise
where
    F: std::future::Future<Output = Result<JsValue, JsValue>> + 'static,
{
    if stopped() {
        return Promise::reject(&stopped_error());
    }
    future_to_promise(future)
}

/// For the synchronous exports.
fn alive() -> Result<(), JsValue> {
    if stopped() {
        Err(stopped_error())
    } else {
        Ok(())
    }
}

fn set(object: &Object, key: &str, value: JsValue) {
    // Setting a plain property on a fresh object cannot fail.
    let _ = Reflect::set(object, &key.into(), &value);
}

fn room_id(room_id: &str) -> Result<OwnedRoomId, JsValue> {
    OwnedRoomId::try_from(room_id).map_err(|e| type_error(&format!("invalid room id: {e}")))
}

/// An event's content: a JSON object, or a `TypeError` (upstream panics on
/// any other JSON value, `outbound.rs`'s `get_field("m.relates_to")`).
fn content_object<T>(content: &str) -> Result<Raw<T>, JsValue> {
    let object: Map<String, Value> = serde_json::from_str(content)
        .map_err(|e| type_error(&format!("the event content must be a JSON object: {e}")))?;
    let raw = to_raw_value(&object).map_err(|e| type_error(&e.to_string()))?;
    Ok(Raw::from_json(raw))
}

/// False once anything in this module has panicked (see the crate's docs,
/// "A panic"): then every export of this crate rejects or throws a
/// `ModuleStoppedError`, and upstream's exports may hang or throw. Reload.
#[wasm_bindgen(js_name = "hybridModuleHealthy")]
pub fn hybrid_module_healthy() -> bool {
    !stopped()
}

/// The hybrid prekeys' state, as a plain object (`HybridPrekeyHealth`).
/// Read it after each sync: when `needsRetirement` is set, call
/// `hybridRetireAfterRestore` (after sending any waiting key upload);
/// surface `lastError`, `waitingReports` and `rotationHeldBack`.
#[wasm_bindgen(js_name = "hybridPrekeyHealth", unchecked_return_type = "Promise<HybridPrekeyHealth>")]
pub fn hybrid_prekey_health(machine: &OlmMachine) -> Promise {
    let machine = machine.inner().clone();
    promise(async move {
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

/// Retires the reusable hybrid keys at once and makes a new pair. It is
/// destructive: a pre-key message already on its way to us under the retired
/// fallback key no longer decrypts. Call it only when `hybridPrekeyHealth`
/// reports `needsRetirement`, or after a known restore of the device from a
/// copy of its store. Refused (rejects) while keys wait for upload: send the
/// key upload first.
#[wasm_bindgen(js_name = "hybridRetireAfterRestore", unchecked_return_type = "Promise<void>")]
pub fn hybrid_retire_after_restore(machine: &OlmMachine) -> Promise {
    let machine = machine.inner().clone();
    promise(async move {
        machine.hybrid_retire_after_restore().await.map_err(|e| error(&e.to_string()))?;
        Ok(JsValue::UNDEFINED)
    })
}

/// The hybrid room algorithm's name: the `algorithm` of a hybrid room's
/// `m.room.encryption` state event. A room whose state event names any other
/// algorithm is not supported by this build: do not set it, do not send
/// into it.
#[wasm_bindgen(js_name = "hybridRoomAlgorithm")]
pub fn hybrid_room_algorithm() -> Result<String, JsValue> {
    alive()?;
    Ok(ROOM_ALGORITHM.to_owned())
}

/// The binding's `EncryptionAlgorithm` value that stands for the hybrid room
/// algorithm in this build, for `EncryptionSettings.algorithm` (wasm patch
/// 0006 maps it both ways). It is `new EncryptionSettings()`'s default; no
/// other value shares a room key.
#[wasm_bindgen(js_name = "hybridEncryptionAlgorithm")]
pub fn hybrid_encryption_algorithm() -> Result<EncryptionAlgorithm, JsValue> {
    alive()?;
    Ok(EncryptionAlgorithm::from(EventEncryptionAlgorithm::from(ROOM_ALGORITHM)))
}

fn option_bool(options: &JsValue, key: &str) -> Result<bool, JsValue> {
    let value = Reflect::get(options, &key.into())?;
    if value.is_undefined() {
        return Ok(false);
    }
    value.as_bool().ok_or_else(|| type_error(&format!("{key} must be a boolean")))
}

fn option_count(options: &JsValue, key: &str) -> Result<Option<u64>, JsValue> {
    let value = Reflect::get(options, &key.into())?;
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    match value.as_f64() {
        Some(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= 9_007_199_254_740_991.0 => {
            Ok(Some(n as u64))
        }
        _ => Err(type_error(&format!("{key} must be a whole number from 0 to 2^53 - 1"))),
    }
}

/// Stores the room's encryption settings, always under the hybrid room
/// algorithm (`HybridRoomEncryptionOptions`, from its `m.room.encryption`).
/// Upstream keeps a room's settings once written: any later change, even a
/// tighter one, is refused as an `EncryptionDowngrade`, as are settings for a
/// room whose stored settings name another algorithm. Never call upstream's
/// `setRoomSettings` (it accepts Megolm v1).
#[wasm_bindgen(js_name = "hybridSetRoomEncryption", unchecked_return_type = "Promise<void>")]
pub fn hybrid_set_room_encryption(
    machine: &OlmMachine,
    room_id: &str,
    #[wasm_bindgen(unchecked_param_type = "HybridRoomEncryptionOptions | undefined")]
    options: JsValue,
) -> Promise {
    let machine = machine.inner().clone();
    let parsed = (|| {
        let room_id = self::room_id(room_id)?;
        let options = if options.is_undefined() || options.is_null() {
            Object::new().into()
        } else if options.is_object() {
            options
        } else {
            return Err(type_error("the options must be an object"));
        };
        let settings = RoomSettings {
            algorithm: EventEncryptionAlgorithm::from(ROOM_ALGORITHM),
            encrypt_state_events: option_bool(&options, "encryptStateEvents")?,
            only_allow_trusted_devices: option_bool(&options, "onlyAllowTrustedDevices")?,
            session_rotation_period: option_count(&options, "sessionRotationPeriodMs")?
                .map(Duration::from_millis),
            session_rotation_period_messages: option_count(&options, "sessionRotationPeriodMessages")?
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
        };
        Ok((room_id, settings))
    })();
    promise(async move {
        let (room_id, settings) = parsed?;
        machine.set_room_settings(&room_id, &settings).await.map_err(|e| error(&e.to_string()))?;
        Ok(JsValue::UNDEFINED)
    })
}

/// The room's stored encryption settings (`HybridRoomEncryption`), with the
/// algorithm's real name, or `undefined` if none are stored. Use it rather
/// than upstream's `getRoomSettings`, which reports a hybrid room as Megolm
/// v1. `shareRoomKey` does not read these: build its `EncryptionSettings`
/// from them (the hybrid algorithm, the rotation, the trust requirement).
#[wasm_bindgen(
    js_name = "hybridGetRoomEncryption",
    unchecked_return_type = "Promise<HybridRoomEncryption | undefined>"
)]
pub fn hybrid_get_room_encryption(machine: &OlmMachine, room_id: &str) -> Promise {
    let machine = machine.inner().clone();
    let room_id = self::room_id(room_id);
    promise(async move {
        let room_id = room_id?;
        let Some(s) = machine.room_settings(&room_id).await.map_err(|e| error(&e.to_string()))?
        else {
            return Ok(JsValue::UNDEFINED);
        };
        let object = Object::new();
        set(&object, "algorithm", s.algorithm.as_str().into());
        set(&object, "onlyAllowTrustedDevices", s.only_allow_trusted_devices.into());
        set(&object, "encryptStateEvents", s.encrypt_state_events.into());
        let ms = s.session_rotation_period.map(|d| d.as_millis() as f64);
        set(&object, "sessionRotationPeriodMs", ms.map_or(JsValue::NULL, Into::into));
        let msgs = s.session_rotation_period_messages.map(|n| n as f64);
        set(&object, "sessionRotationPeriodMessages", msgs.map_or(JsValue::NULL, Into::into));
        Ok(object.into())
    })
}

/// Whether the room's stored outbound session may be used for one more
/// event: the room's settings (if stored) name the hybrid room algorithm; the
/// session is present, shared (its share's requests all sent), not
/// invalidated, not expired by count and not within `EXPIRY_MARGIN` of
/// expiring by time, and not left behind by a failed encryption. Returns its
/// id. The time is read after the store reads, just before upstream's call.
async fn usable_session(
    machine: &matrix_sdk_crypto::OlmMachine,
    room_id: &OwnedRoomId,
) -> Result<String, JsValue> {
    let settings = machine.room_settings(room_id).await.map_err(|e| error(&e.to_string()))?;
    if settings.is_some_and(|s| s.algorithm.as_str() != ROOM_ALGORITHM) {
        return Err(named(
            NOT_HYBRID,
            "the room's settings name another algorithm than the hybrid room algorithm: this \
             build does not send into it",
        ));
    }
    let session = match machine.store().get_outbound_group_session(room_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return Err(named(NOT_SHARED, "no room key was shared in this room: share first")),
        Err(e) => return Err(error(&e.to_string())),
    };
    let id = session.session_id().to_owned();
    if !session.shared() {
        return Err(named(NOT_SHARED, "the room key's share is not complete: send its requests first"));
    }
    if session.invalidated() || session.expired() || UNSAVED.with(|u| u.borrow().contains(&id)) {
        return Err(named(NOT_SHARED, "the room key must be replaced: share again"));
    }
    let pickle = session.pickle().await;
    let period = session.settings().rotation_period.max(MIN_ROTATION_PERIOD);
    let created = u64::from(pickle.creation_time.get());
    let now = u64::from(SecondsSinceUnixEpoch::now().get());
    if now + EXPIRY_MARGIN.as_secs() >= created.saturating_add(period.as_secs()) {
        return Err(named(NOT_SHARED, "the room key is about to expire: share again"));
    }
    Ok(id)
}

/// After a failed encryption (its store write, most likely) the session is
/// not used again by this module (see `UNSAVED`), and the machine's copy is
/// discarded so that "share again" makes a new room key.
async fn forget_on_failure<T, E: std::fmt::Display>(
    machine: &matrix_sdk_crypto::OlmMachine,
    room_id: &OwnedRoomId,
    id: String,
    result: Result<T, E>,
) -> Result<T, JsValue> {
    match result {
        Ok(t) => Ok(t),
        Err(e) => {
            UNSAVED.with(|u| u.borrow_mut().insert(id));
            // Marks the cached session invalidated before its store write,
            // so even a failing store leaves the next share a new key.
            let _ = machine.discard_room_key(room_id).await;
            Err(error(&e.to_string()))
        }
    }
}

/// Upstream's `encryptRoomEvent`, except that it rejects where upstream
/// panics (and traps the module): a `TypeError` for content that is not a
/// JSON object or an invalid room id; a `NotHybridError` when the room's
/// stored settings name another algorithm; a `RoomKeyNotSharedError` when
/// the room has no outbound session, or one that is not shared yet,
/// invalidated, expired, about to expire, or left behind by a failed
/// encryption (share again). Share the room key (calling `getMissingSessions`
/// until it returns nothing first) and send the share's requests, then call
/// this. Sound only with one machine owning the store (see the crate's
/// docs). Resolves to the encrypted content, as JSON.
#[wasm_bindgen(js_name = "encryptRoomEventChecked", unchecked_return_type = "Promise<string>")]
pub fn encrypt_room_event_checked(
    machine: &OlmMachine,
    room_id: &str,
    event_type: String,
    content: &str,
) -> Promise {
    let machine = machine.inner().clone();
    let parsed = self::room_id(room_id)
        .and_then(|r| Ok((r, content_object::<AnyMessageLikeEventContent>(content)?)));
    let gate = GATE.with(Rc::clone);
    promise(async move {
        let (room_id, content) = parsed?;
        let _held = gate.enter().await?;
        let id = usable_session(&machine, &room_id).await?;
        alive()?;
        let result = machine.encrypt_room_event_raw(&room_id, &event_type, &content).await;
        let result = forget_on_failure(&machine, &room_id, id, result).await?;
        Ok(serde_json::to_string(&result.content).map_err(|e| error(&e.to_string()))?.into())
    })
}

/// Upstream's `encryptStateEvent`, checked as `encryptRoomEventChecked` is.
#[wasm_bindgen(js_name = "encryptStateEventChecked", unchecked_return_type = "Promise<string>")]
pub fn encrypt_state_event_checked(
    machine: &OlmMachine,
    room_id: &str,
    event_type: String,
    state_key: String,
    content: &str,
) -> Promise {
    let machine = machine.inner().clone();
    let parsed = self::room_id(room_id)
        .and_then(|r| Ok((r, content_object::<AnyStateEventContent>(content)?)));
    let gate = GATE.with(Rc::clone);
    promise(async move {
        let (room_id, content) = parsed?;
        let _held = gate.enter().await?;
        let id = usable_session(&machine, &room_id).await?;
        alive()?;
        let result =
            machine.encrypt_state_event_raw(&room_id, &event_type, &state_key, &content).await;
        let result = forget_on_failure(&machine, &room_id, id, result).await?;
        Ok(serde_json::to_string(&result).map_err(|e| error(&e.to_string()))?.into())
    })
}

/// Upstream's `decryptRoomEvent`, for a hybrid room event only, resolving
/// to the result and the algorithm together (`HybridDecryptedRoomEvent`), so
/// that nothing is labelled hybrid that did not decrypt. Rejects with a
/// `NotHybridError` for an event not labelled with the hybrid room algorithm
/// (before decrypting it) or one whose room key does not record it, and with
/// upstream's `MegolmDecryptionError` when decryption fails. The sender
/// fields are as upstream reports them: read `decrypted.shieldState(strict)`
/// before trusting them.
#[wasm_bindgen(
    js_name = "decryptRoomEventChecked",
    unchecked_return_type = "Promise<HybridDecryptedRoomEvent>"
)]
pub fn decrypt_room_event_checked(
    machine: &OlmMachine,
    event: &str,
    room_id: &str,
    decryption_settings: &DecryptionSettings,
) -> Promise {
    let machine = machine.inner().clone();
    let settings: matrix_sdk_crypto::DecryptionSettings = decryption_settings.into();
    let parsed = self::room_id(room_id).and_then(|r| {
        let label: Value = serde_json::from_str(event)
            .map_err(|e| type_error(&format!("the event must be JSON: {e}")))?;
        let raw: Raw<EncryptedEvent> = serde_json::from_str(event)
            .map_err(|e| type_error(&format!("the event must be JSON: {e}")))?;
        Ok((r, label, raw))
    });
    promise(async move {
        let (room_id, label, raw) = parsed?;
        if label["content"]["algorithm"] != ROOM_ALGORITHM {
            return Err(named(NOT_HYBRID, "not a hybrid room event"));
        }
        let decrypted = machine
            .decrypt_room_event(&raw, &room_id, &settings)
            .await
            .map_err(|e| JsValue::from(MegolmDecryptionError::from(e)))?;
        let Some(session_id) = decrypted.encryption_info.session_id().map(str::to_owned) else {
            return Err(named(NOT_HYBRID, "the event names no room key"));
        };
        let session = machine
            .store()
            .get_inbound_group_session(&room_id, &session_id)
            .await
            .map_err(|e| error(&e.to_string()))?;
        if !session.is_some_and(|s| s.algorithm().as_str() == ROOM_ALGORITHM) {
            return Err(named(NOT_HYBRID, "the room key does not record the hybrid room algorithm"));
        }
        let decrypted = DecryptedRoomEvent::try_from(decrypted).map_err(|e| {
            JsValue::from(MegolmDecryptionError::unable_to_decrypt(format!("{e:#}")))
        })?;
        let object = Object::new();
        set(&object, "decrypted", decrypted.into());
        set(&object, "algorithm", ROOM_ALGORITHM.into());
        Ok(object.into())
    })
}
