use super::{
    Admission, Arc, Attempt, CloseCode, DeviceId, Event, HashMap, Hub, Instant, PairingUri, Peer, Secret, Secrets,
    Spki, WINDOW, Window, generate_secrets, net, watch,
};

/// How many different wrong codes a report takes before it is dropped, so that its code is not guessed.
const WRONG_CODES: usize = 3;

/// The code each phone reported while Android pairs Bluetooth with it.
#[derive(Default)]
pub(super) struct Passkeys(HashMap<DeviceId, Passkey>);

struct Passkey {
    code: u32,
    until: Instant,
    wrong: Vec<u32>,
}

impl Passkeys {
    pub(super) fn report(&mut self, id: DeviceId, code: u32, until: Instant) {
        self.0.insert(id, Passkey { code, until, wrong: Vec::new() });
    }

    pub(super) fn forget(&mut self, id: &DeviceId) {
        self.0.remove(id);
    }

    /// Takes the report of `code`. A miss counts against every report once per code, since the agent's call repeats.
    pub(super) fn confirm(&mut self, code: u32) -> bool {
        let now = Instant::now();
        self.0.retain(|_, passkey| now < passkey.until);
        let reported = self.0.iter().find(|(_, passkey)| passkey.code == code).map(|(id, _)| id.clone());
        if let Some(id) = reported {
            self.0.remove(&id);
            return true;
        }
        self.0.retain(|_, passkey| {
            if !passkey.wrong.contains(&code) {
                passkey.wrong.push(code);
            }
            passkey.wrong.len() < WRONG_CODES
        });
        false
    }
}

impl Hub {
    /// Names the adapter in later pairing QR codes and opens it to unbonded devices while a phone is paired and during
    /// each window, the open one too.
    pub(super) fn set_bluetooth(
        &mut self,
        address: String,
        open: watch::Sender<crate::bluetooth::Accept>,
        beacon: watch::Sender<bool>,
    ) {
        self.bluetooth = Some((address, open));
        self.beacon = Some(beacon);
        if let Some(deadline) = self.window.as_ref().map(|window| window.deadline) {
            self.open_bluetooth_until(deadline);
        }
        self.refresh();
    }

    /// Keeps the adapter accepting unbonded devices until at least `until`.
    pub(super) fn open_bluetooth_until(&self, until: Instant) {
        if let Some((_, open)) = &self.bluetooth {
            open.send_modify(|accept| accept.until = Some(accept.until.map_or(until, |deadline| deadline.max(until))));
        }
    }

    /// Tells the adapter whether a phone is paired, so it accepts the Bluetooth reconnects of phones paired by QR code.
    pub(super) fn tell_bluetooth_paired(&self) {
        let paired = !self.store.peers.is_empty();
        if let Some((_, open)) = &self.bluetooth {
            open.send_if_modified(|accept| std::mem::replace(&mut accept.paired, paired) != paired);
        }
    }

    pub(super) fn start_pairing(&mut self) -> anyhow::Result<(String, String)> {
        let (code, qr) = generate_secrets()?;
        let uri = PairingUri {
            fingerprint: self.own.fingerprint(),
            secret: qr,
            addresses: net::local_addresses(self.store.port),
            bluetooth: self.bluetooth.as_ref().map(|(address, _)| address.clone()),
        };
        self.open_bluetooth_until(Instant::now() + WINDOW);
        let secrets = Secrets { code: Secret::new(code.clone().into_bytes()), qr: Secret::new(qr.to_vec()) };
        self.windows_opened += 1;
        self.window = Some(Window {
            id: self.windows_opened,
            secrets: Arc::new(secrets),
            deadline: Instant::now() + WINDOW,
            taken: false,
        });
        self.refresh();
        log::info!("pairing window open");
        Ok((code, uri.to_string()))
    }

    pub(super) fn close_window(&mut self) {
        if self.window.take().is_some() {
            self.refresh();
        }
    }

    /// Closes the window only if it is still `id`, so an attempt on a replaced window leaves the new one open.
    pub(super) fn close_window_if(&mut self, id: u64) -> bool {
        if self.window.as_ref().is_none_or(|window| window.id != id) {
            return false;
        }
        self.close_window();
        true
    }

    /// Lets one phone's code guess use up window `id`; until its guess arrives a connection holds nothing, so one that
    /// never guesses keeps no other phone out.
    pub(super) fn claim_window(&mut self, id: u64) -> Result<(), CloseCode> {
        match self.window.as_mut().filter(|window| window.id == id) {
            Some(window) if window.taken => Err(CloseCode::Busy),
            Some(window) => {
                window.taken = true;
                Ok(())
            }
            None => Err(CloseCode::NotPaired),
        }
    }

    pub(super) fn admit(&mut self, spki: &Spki) -> Admission {
        let id = spki.device_id();
        if self.store.revoked.contains(&id) {
            // It may be here to pair again, which only its hello says; any other session of it ends in `connected`.
            return if self.window.is_some() { Admission::Session } else { Admission::Reject(self.refusal(&id)) };
        }
        if self.store.peer(&id).is_some_and(|peer| peer.paused) {
            return Admission::Reject(CloseCode::Paused);
        }
        if self.store.peer(&id).is_some() {
            return Admission::Session;
        }
        self.offer_window(&id)
    }

    /// Why an unknown phone gets no session: one that was unpaired here while it was away is told so, once.
    pub(super) fn refusal(&mut self, id: &DeviceId) -> CloseCode {
        let Some(index) = self.store.revoked.iter().position(|revoked| revoked == id) else {
            return CloseCode::NotPaired;
        };
        self.store.revoked.remove(index);
        self.save();
        CloseCode::Unpaired
    }

    /// A known phone that forgot this desktop and pairs again: the open window admits it as a new pairing.
    pub(super) fn readmit(&mut self, spki: &Spki) -> Admission {
        let id = spki.device_id();
        if self.store.peer(&id).is_some_and(|peer| peer.paused) {
            return Admission::Reject(CloseCode::Paused);
        }
        self.offer_window(&id)
    }

    fn offer_window(&self, id: &DeviceId) -> Admission {
        match &self.window {
            Some(window) if window.taken => Admission::Reject(CloseCode::Busy),
            Some(window) => {
                log::info!("{id}: pairing attempt on window {}", window.id);
                Admission::Pair(Attempt { secrets: window.secrets.clone(), window: window.id })
            }
            None => Admission::Reject(CloseCode::NotPaired),
        }
    }

    /// Stores the phone that proved `window`'s code; false when the user cancelled the window or it ran out or was
    /// replaced meanwhile, so nothing was stored.
    pub(super) async fn paired(&mut self, spki: &Spki, name: String, window: u64) -> bool {
        if self.window.as_ref().is_none_or(|open| open.id != window) {
            log::info!("{}: the pairing window closed before it finished", spki.device_id());
            return false;
        }
        let mut peer = Peer::new(spki, name.clone());
        peer.touch();
        let id = peer.id.clone();
        self.store.upsert(peer);
        self.save();
        log::info!("paired {id} ({name:?})");
        self.close_window();
        self.emit(Event::PairingFinished { id, name }).await;
        true
    }
}
