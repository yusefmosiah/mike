//! The two key claims of a hybrid session, and how their answers pair.
//!
//! A session needs a `signed_curve25519` key and an `x.mlkem768` prekey of the
//! same device, and a `/keys/claim` request names one algorithm per device. The
//! first claim (the Curve25519 key) is matrix-sdk-crypto's own request, from
//! `get_missing_sessions`, beside any classical claims; the second (the
//! prekey) is made here and handed out once ([`Claims::next_request`]): by
//! the next `get_missing_sessions` call, so that a caller that calls it until
//! it returns nothing sends both claims before it shares a room key, or else
//! by `OlmMachine::outgoing_requests`. The
//! two answers pair per device, in whichever order they arrive, and only
//! answers to the two requests a device's pair was made with count. When both
//! are in, the device's two key objects go back to matrix-sdk-crypto together;
//! nothing is made from one.
//!
//! What fails, the caller marks failed with its own back-off:
//! - a device left out of a second claim's answer (unless its server failed);
//! - a device whose pair got its first answer and not, within
//!   [`PAIR_TIMEOUT`], its second ([`Claims::expire`]).
//!
//! A device left out of a first claim's answer is marked by matrix-sdk-crypto,
//! as any device left out of its request. The next `get_missing_sessions` call
//! supersedes every pair whose first claim was never answered ([`Claims::begin`]),
//! as it supersedes its own request: only one is in flight at a time.
//!
//! The clock is the caller's (`now`), so that the timeout is tested here.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use ruma::{
    DeviceId, OneTimeKeyAlgorithm, OwnedDeviceId, OwnedServerName, OwnedTransactionId, OwnedUserId,
    TransactionId, UserId,
    api::client::keys::claim_keys::v3::{Request, Response},
    time::Instant,
};
use tracing::{debug, warn};

use crate::Keys;

/// How long a pair may wait for its second answer before its device is
/// marked failed. A claim's ids are remembered for twice as long, so that a
/// late answer is still recognised as this module's.
pub const PAIR_TIMEOUT: Duration = Duration::from_secs(120);

/// A device: its user and device ids.
pub type Device = (OwnedUserId, OwnedDeviceId);

/// One device's two claims and what has come back.
#[derive(Debug)]
struct Pair {
    first: OwnedTransactionId,
    second: OwnedTransactionId,
    curve: Option<Keys>,
    kem: Option<Keys>,
    started: Instant,
}

/// One `get_missing_sessions` call's hybrid claims, kept for twice
/// [`PAIR_TIMEOUT`] so that their answers are recognised, and never read as a classical
/// claim's, even after the pairs are gone.
#[derive(Debug)]
struct Sent {
    first: OwnedTransactionId,
    devices: BTreeSet<Device>,
    request: Request,
    made: Instant,
    /// Whether the claim was handed out: it is, once.
    handed_out: bool,
}

/// What [`Claims::receive`] makes of an answer.
#[derive(Debug)]
pub struct Received {
    /// The answer for matrix-sdk-crypto's session creation: the classical
    /// devices of a first claim, and each pair now complete with both of its
    /// key objects. No other device of a hybrid claim is in it.
    pub rest: Response,
    /// Whether the answer was to a second claim, which is this module's
    /// alone.
    pub second: bool,
    /// The devices to mark failed.
    pub failed: Vec<Device>,
}

/// The claims in progress.
#[derive(Debug, Default)]
pub struct Claims {
    pairs: BTreeMap<OwnedUserId, BTreeMap<OwnedDeviceId, Pair>>,
    /// By the second claim's request id.
    sent: BTreeMap<OwnedTransactionId, Sent>,
}

impl Claims {
    /// Whether this device's pair has its first answer and waits for its
    /// second, so that it is not claimed again now.
    pub fn waiting(&self, user_id: &UserId, device_id: &DeviceId, now: Instant) -> bool {
        let pair = self
            .pairs
            .get(user_id)
            .and_then(|devices| devices.get(device_id));
        pair.is_some_and(|pair| pair.curve.is_some() && !expired(pair.started, now))
    }

    /// Drops the pairs past [`PAIR_TIMEOUT`], and the claim ids past twice
    /// that. Returns the
    /// devices whose pair got its first answer and not its second: the caller
    /// marks them failed. (A pair whose first claim was never answered is
    /// superseded by the next [`Claims::begin`] instead.)
    pub fn expire(&mut self, now: Instant) -> Vec<Device> {
        let mut failed = Vec::new();
        for (user_id, devices) in &mut self.pairs {
            devices.retain(|device_id, pair| {
                let keep = !expired(pair.started, now);
                if !keep && pair.curve.is_some() {
                    warn!(
                        ?user_id,
                        ?device_id,
                        "No hybrid session: the prekey claim timed out"
                    );
                    failed.push((user_id.clone(), device_id.clone()));
                }
                keep
            });
        }
        self.pairs.retain(|_, devices| !devices.is_empty());
        self.sent
            .retain(|_, sent| !expired(sent.made + PAIR_TIMEOUT, now));
        failed
    }

    /// Starts a pair for each of `devices`, whose Curve25519 keys the first
    /// claim `first` asks for, and queues their second claim with `timeout`.
    /// Pairs whose first claim was never answered are superseded first.
    pub fn begin(
        &mut self,
        now: Instant,
        first: Option<&TransactionId>,
        devices: impl IntoIterator<Item = Device>,
        timeout: Duration,
    ) {
        for devices in self.pairs.values_mut() {
            devices.retain(|_, pair| pair.curve.is_some());
        }
        self.pairs.retain(|_, devices| !devices.is_empty());
        let devices: BTreeSet<Device> = devices.into_iter().collect();
        let Some(first) = first.filter(|_| !devices.is_empty()) else {
            return;
        };

        let second = TransactionId::new();
        let mut by_user: BTreeMap<OwnedUserId, BTreeMap<OwnedDeviceId, OneTimeKeyAlgorithm>> =
            BTreeMap::new();
        for (user_id, device_id) in &devices {
            let algorithm = pqolm::KEM_KEY_ALGORITHM.into();
            by_user
                .entry(user_id.clone())
                .or_default()
                .insert(device_id.clone(), algorithm);
            let pair = Pair {
                first: first.to_owned(),
                second: second.clone(),
                curve: None,
                kem: None,
                started: now,
            };
            self.pairs
                .entry(user_id.clone())
                .or_default()
                .insert(device_id.clone(), pair);
        }
        let mut request = Request::new(by_user);
        request.timeout = Some(timeout);
        debug!(
            ?first,
            ?second,
            ?devices,
            "Claiming the hybrid set-up's keys in two requests"
        );
        let sent = Sent {
            first: first.to_owned(),
            devices,
            request,
            made: now,
            handed_out: false,
        };
        self.sent.insert(second, sent);
    }

    /// A second claim that a pair still waits for and that was not handed
    /// out yet: each is handed out once. A claim the caller loses is not
    /// sent again: its pairs time out and their devices are marked failed,
    /// rather than spending one of the peer's one-time prekeys per resend.
    pub fn next_request(&mut self) -> Option<(OwnedTransactionId, Request)> {
        let pairs = &self.pairs;
        let waiting = |id: &TransactionId| {
            let mut pairs = pairs.values().flat_map(BTreeMap::values);
            pairs.any(|pair| pair.second == id && pair.kem.is_none())
        };
        let (id, sent) = self
            .sent
            .iter_mut()
            .find(|(id, sent)| !sent.handed_out && waiting(id))?;
        sent.handed_out = true;
        Some((id.clone(), sent.request.clone()))
    }

    /// The second claims still waited for, handed out or not.
    #[cfg(test)]
    fn waited_for(&self) -> Vec<(OwnedTransactionId, Request)> {
        let pairs = self.pairs.values().flat_map(BTreeMap::values);
        let waiting = |id: &TransactionId| pairs.clone().any(|p| p.second == id && p.kem.is_none());
        let sent = self.sent.iter().filter(|(id, _)| waiting(id));
        sent.map(|(id, sent)| (id.clone(), sent.request.clone()))
            .collect()
    }

    /// Every second claim [`Claims::next_request`] would hand out.
    pub fn outgoing_requests(&mut self) -> Vec<(OwnedTransactionId, Request)> {
        std::iter::from_fn(|| self.next_request()).collect()
    }

    /// Takes a `/keys/claim` answer to `request_id`, whose `failures` named
    /// `failed_servers`. Every device of a first claim of this module, and
    /// every device with a pair, is taken out of the answer; each pair now
    /// complete goes back in with both of its key objects.
    pub fn receive(
        &mut self,
        request_id: &TransactionId,
        response: &Response,
        failed_servers: &BTreeSet<OwnedServerName>,
    ) -> Received {
        let second = self.sent.contains_key(request_id);
        let mut rest = if second {
            BTreeMap::new()
        } else {
            response.one_time_keys.clone()
        };
        let ours = self.sent.values().filter(|sent| sent.first == request_id);
        let ours = ours.flat_map(|sent| sent.devices.iter().map(|(u, d)| (u, d)));
        let paired = self
            .pairs
            .iter()
            .flat_map(|(u, devices)| devices.keys().map(move |d| (u, d)));
        for (user_id, device_id) in ours.chain(paired) {
            if let Some(devices) = rest.get_mut(user_id) {
                devices.remove(device_id);
            }
        }
        rest.retain(|_, devices| !devices.is_empty());

        let (mut complete, mut dropped) = (Vec::new(), Vec::new());
        for (user_id, devices) in &mut self.pairs {
            for (device_id, pair) in devices.iter_mut() {
                let half = if pair.first == request_id {
                    &mut pair.curve
                } else if pair.second == request_id {
                    &mut pair.kem
                } else {
                    continue;
                };
                let device = (user_id.clone(), device_id.clone());
                match response
                    .one_time_keys
                    .get(user_id)
                    .and_then(|d| d.get(device_id))
                {
                    // A repeated answer changes nothing: the first one stands.
                    Some(_) if half.is_some() => {
                        warn!(
                            ?user_id,
                            ?device_id,
                            "A repeated `/keys/claim` answer ignored"
                        );
                    }
                    Some(keys) => *half = Some(keys.clone()),
                    None => dropped.push(device.clone()),
                }
                if pair.curve.is_some() && pair.kem.is_some() {
                    complete.push(device);
                }
            }
        }

        let mut failed = Vec::new();
        for (user_id, device_id) in dropped {
            warn!(
                ?user_id,
                ?device_id,
                "No hybrid session: a claimed key is missing"
            );
            self.remove(&user_id, &device_id);
            if second && !failed_servers.contains(user_id.server_name()) {
                failed.push((user_id, device_id));
            }
        }
        for (user_id, device_id) in complete {
            let Some(pair) = self.remove(&user_id, &device_id) else {
                continue;
            };
            let mut keys = pair.curve.unwrap_or_default();
            keys.extend(pair.kem.unwrap_or_default());
            rest.entry(user_id).or_default().insert(device_id, keys);
        }
        Received {
            rest: Response::new(rest),
            second,
            failed,
        }
    }

    fn remove(&mut self, user_id: &UserId, device_id: &DeviceId) -> Option<Pair> {
        let devices = self.pairs.get_mut(user_id)?;
        let pair = devices.remove(device_id);
        if devices.is_empty() {
            self.pairs.remove(user_id);
        }
        pair
    }
}

fn expired(started: Instant, now: Instant) -> bool {
    now.saturating_duration_since(started) >= PAIR_TIMEOUT
}

#[cfg(test)]
mod tests {
    use ruma::{owned_device_id, owned_server_name, owned_user_id, serde::Raw};

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn device(n: u8) -> Device {
        (
            owned_user_id!("@bob:example.org"),
            format!("DEVICE{n}").into(),
        )
    }

    fn key(algorithm: &str, n: u8) -> Keys {
        let id = format!("{algorithm}:K{n}").try_into().unwrap();
        let raw = Raw::from_json_string(format!(r#"{{"key":"{algorithm}{n}"}}"#)).unwrap();
        BTreeMap::from([(id, raw)])
    }

    fn curve(n: u8) -> Keys {
        key(pqolm::SIGNED_CURVE25519, n)
    }

    fn kem(n: u8) -> Keys {
        key(pqolm::KEM_KEY_ALGORITHM, n)
    }

    fn answer(entries: &[(&Device, Keys)]) -> Response {
        let mut keys: BTreeMap<OwnedUserId, BTreeMap<OwnedDeviceId, Keys>> = BTreeMap::new();
        for ((user_id, device_id), k) in entries {
            keys.entry(user_id.clone())
                .or_default()
                .insert(device_id.clone(), k.clone());
        }
        Response::new(keys)
    }

    fn devices_in(response: &Response) -> Vec<Device> {
        let entries = response.one_time_keys.iter();
        entries
            .flat_map(|(u, d)| d.keys().map(|d| (u.clone(), d.clone())))
            .collect()
    }

    /// Claims for `devices` begun at `now`: (claims, first id, second id).
    fn begun(now: Instant, devices: &[Device]) -> (Claims, OwnedTransactionId, OwnedTransactionId) {
        let mut claims = Claims::default();
        let first = TransactionId::new();
        claims.begin(now, Some(&first), devices.iter().cloned(), TIMEOUT);
        let outgoing = claims.waited_for();
        assert_eq!(outgoing.len(), 1);
        let (second, request) = outgoing.into_iter().next().unwrap();
        assert_eq!(request.timeout, Some(TIMEOUT));
        for (user_id, device_id) in devices {
            assert_eq!(
                request.one_time_keys[user_id][device_id].as_str(),
                pqolm::KEM_KEY_ALGORITHM
            );
        }
        (claims, first, second)
    }

    #[test]
    fn both_answers_pair_in_either_order() {
        let now = Instant::now();
        let none = BTreeSet::new();
        for curve_first in [true, false] {
            let bob = device(1);
            let (mut claims, first, second) = begun(now, &[bob.clone()]);
            let answers = [
                (&first, answer(&[(&bob, curve(1))])),
                (&second, answer(&[(&bob, kem(1))])),
            ];
            let [a, b] = if curve_first { [0, 1] } else { [1, 0] };
            let one = claims.receive(answers[a].0, &answers[a].1, &none);
            assert!(one.rest.one_time_keys.is_empty() && one.failed.is_empty());
            assert_eq!(one.second, !curve_first);
            let two = claims.receive(answers[b].0, &answers[b].1, &none);
            let keys = &two.rest.one_time_keys[&bob.0][&bob.1];
            let mut both = curve(1);
            both.extend(kem(1));
            assert_eq!(
                keys.keys().collect::<Vec<_>>(),
                both.keys().collect::<Vec<_>>()
            );
            assert!(two.failed.is_empty());
            assert!(claims.waited_for().is_empty());
            assert!(!claims.waiting(&bob.0, &bob.1, now));
        }
    }

    #[test]
    fn classical_devices_of_a_first_claim_pass_through() {
        let now = Instant::now();
        let (bob, carol) = (
            device(1),
            (owned_user_id!("@carol:example.org"), owned_device_id!("C")),
        );
        let (mut claims, first, _) = begun(now, &[bob.clone()]);
        let received = claims.receive(
            &first,
            &answer(&[(&bob, curve(1)), (&carol, curve(2))]),
            &BTreeSet::new(),
        );
        assert_eq!(devices_in(&received.rest), vec![carol]);
        assert!(!received.second);
    }

    #[test]
    fn a_device_left_out_of_the_second_answer_fails_unless_its_server_did() {
        let now = Instant::now();
        let bob = device(1);
        let (mut claims, first, second) = begun(now, &[bob.clone()]);
        claims.receive(&first, &answer(&[(&bob, curve(1))]), &BTreeSet::new());
        let received = claims.receive(&second, &answer(&[]), &BTreeSet::new());
        assert_eq!(received.failed, vec![bob.clone()]);
        assert!(received.rest.one_time_keys.is_empty());
        assert!(!claims.waiting(&bob.0, &bob.1, now));

        let (mut claims, _, second) = begun(now, &[bob.clone()]);
        let server = BTreeSet::from([owned_server_name!("example.org")]);
        assert!(
            claims
                .receive(&second, &answer(&[]), &server)
                .failed
                .is_empty()
        );
        assert!(claims.waited_for().is_empty(), "the pair is dropped");
    }

    #[test]
    fn a_device_left_out_of_the_first_answer_drops_its_pair() {
        let now = Instant::now();
        let bob = device(1);
        let (mut claims, first, second) = begun(now, &[bob.clone()]);
        let received = claims.receive(&first, &answer(&[]), &BTreeSet::new());
        // Marked failed by matrix-sdk-crypto, as any device left out.
        assert!(received.failed.is_empty());
        assert!(
            claims.waited_for().is_empty(),
            "the second claim is withdrawn"
        );
        // Answered anyway: nothing comes of it.
        let late = claims.receive(&second, &answer(&[(&bob, kem(1))]), &BTreeSet::new());
        assert!(late.second && late.rest.one_time_keys.is_empty() && late.failed.is_empty());
    }

    #[test]
    fn repeated_and_replayed_answers_change_nothing() {
        let now = Instant::now();
        let bob = device(1);
        let none = BTreeSet::new();
        let (mut claims, first, second) = begun(now, &[bob.clone()]);
        claims.receive(&first, &answer(&[(&bob, curve(1))]), &none);
        claims.receive(&first, &answer(&[(&bob, curve(2))]), &none);
        let done = claims.receive(&second, &answer(&[(&bob, kem(1))]), &none);
        let keys = &done.rest.one_time_keys[&bob.0][&bob.1];
        assert!(
            keys.contains_key(curve(1).keys().next().unwrap()),
            "the first answer stands"
        );
        // Replays after the pair is complete: the device is not handed on.
        for (id, keys) in [(&first, curve(3)), (&second, kem(3))] {
            let mut both = keys;
            both.extend(kem(4));
            let replay = claims.receive(id, &answer(&[(&bob, both)]), &none);
            assert!(replay.rest.one_time_keys.is_empty() && replay.failed.is_empty());
        }
    }

    #[test]
    fn a_new_call_supersedes_unanswered_claims_and_not_answered_ones() {
        let now = Instant::now();
        let (bob, dave) = (device(1), device(2));
        let none = BTreeSet::new();
        let (mut claims, first, _) = begun(now, &[bob.clone(), dave.clone()]);
        claims.receive(&first, &answer(&[(&bob, curve(1))]), &none);
        // Dave's first claim is lost; a new call claims him again.
        let again = TransactionId::new();
        claims.begin(now, Some(&again), [dave.clone()], TIMEOUT);
        assert!(claims.waiting(&bob.0, &bob.1, now));
        assert_eq!(claims.waited_for().len(), 2);
        // Each is handed out once, the new one too.
        assert_eq!(claims.outgoing_requests().len(), 2);
        assert!(claims.outgoing_requests().is_empty());
        // The old claim's answer for Dave is not his pair's.
        let old = claims.receive(&first, &answer(&[(&dave, curve(2))]), &none);
        assert!(old.rest.one_time_keys.is_empty());
    }

    #[test]
    fn a_pair_without_its_second_answer_fails_its_device_at_the_timeout() {
        let start = Instant::now();
        let bob = device(1);
        let (mut claims, first, second) = begun(start, &[bob.clone()]);
        claims.receive(&first, &answer(&[(&bob, curve(1))]), &BTreeSet::new());
        let almost = start + PAIR_TIMEOUT - Duration::from_secs(1);
        assert!(claims.expire(almost).is_empty());
        assert!(claims.waiting(&bob.0, &bob.1, almost));
        let late = start + PAIR_TIMEOUT;
        assert!(!claims.waiting(&bob.0, &bob.1, late));
        assert_eq!(claims.expire(late), vec![bob.clone()]);
        assert!(claims.waited_for().is_empty());
        // Its answer, after the timeout, is still not a classical claim's...
        let after = claims.receive(&first, &answer(&[(&bob, curve(2))]), &BTreeSet::new());
        assert!(after.rest.one_time_keys.is_empty());
        assert!(
            claims
                .receive(&second, &answer(&[(&bob, kem(1))]), &BTreeSet::new())
                .second
        );
        // ...until the claim ids are forgotten too.
        assert!(claims.expire(late + PAIR_TIMEOUT).is_empty());
        assert!(claims.sent.is_empty() && claims.pairs.is_empty());
    }

    #[test]
    fn a_pair_whose_first_claim_was_never_answered_is_not_failed_at_the_timeout() {
        let start = Instant::now();
        let bob = device(1);
        let (mut claims, _, _) = begun(start, &[bob.clone()]);
        assert!(claims.expire(start + PAIR_TIMEOUT).is_empty());
        assert!(claims.pairs.is_empty());
    }

    #[test]
    fn nothing_is_begun_without_a_first_claim_or_devices() {
        let mut claims = Claims::default();
        claims.begin(Instant::now(), None, [device(1)], TIMEOUT);
        claims.begin(Instant::now(), Some(&TransactionId::new()), [], TIMEOUT);
        assert!(claims.waited_for().is_empty() && claims.pairs.is_empty());
    }

    #[test]
    fn a_second_claim_is_handed_out_once() {
        let now = Instant::now();
        let bob = device(1);
        let (mut claims, first, second) = begun(now, &[bob.clone()]);
        assert_eq!(
            claims.next_request().map(|(id, _)| id),
            Some(second.clone())
        );
        assert!(claims.next_request().is_none(), "not again, unanswered");
        assert!(claims.outgoing_requests().is_empty());
        // Still waited for: its answer pairs.
        claims.receive(&first, &answer(&[(&bob, curve(1))]), &BTreeSet::new());
        let two = claims.receive(&second, &answer(&[(&bob, kem(1))]), &BTreeSet::new());
        assert_eq!(devices_in(&two.rest), vec![bob]);
    }
}
