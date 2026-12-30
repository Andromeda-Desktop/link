use super::redial::{Standby, Start};
use super::{
    CLIP_CLOCK, CLIP_ITEMS, ClientActor, ClientEvent, ClipPeer, CloseCode, DeviceId, Ended, Error, Hop, Instant,
    LATE_HASH, PairReply, PairTarget, Peer, Role, Route, SHARE_OUTBOX, SessionHandle, SocketAddr, Via, oneshot, phone,
    session, slot,
};

impl ClientActor {
    /// Pairs off the actor, since reaching the desktop can take many seconds. It stops when whoever waits for it goes
    /// away: they left the pairing screen, and want no desktop from it.
    pub(super) fn pair(&mut self, target: PairTarget, mut reply: PairReply) {
        let (dialing, own) = (self.phone.dialing(), self.phone.spki().clone());
        self.pairings.spawn(async move {
            let opened = tokio::select! {
                opened = dialing.pair(target, &own) => opened,
                () = reply.closed() => {
                    log::info!("pairing: stopped, since nobody waits for it");
                    Err(Error::Stopped)
                }
            };
            (reply, opened)
        });
    }

    /// Finishes a pairing on the actor. One that succeeded is kept even if its caller has just left: the desktop
    /// remembers this phone by then.
    pub(super) async fn paired(&mut self, reply: PairReply, opened: Result<phone::Opened, Error>) {
        let result = match opened.and_then(|opened| self.phone.opened(opened)) {
            Ok(session) => {
                let peer = session.desktop.clone();
                self.adopt(session).await;
                Ok(peer)
            }
            Err(error) => Err(error),
        };
        drop(reply.send(result));
    }

    /// Answers with the live session to `id`, else once the dial to it, running or started now, ends.
    pub(super) fn session_for(&mut self, id: &DeviceId, reply: oneshot::Sender<Result<SessionHandle, Error>>) {
        if let Some(handle) = self.sessions.get(id).filter(|handle| handle.is_live()) {
            return drop(reply.send(Ok(handle.clone())));
        }
        match self.dial(id, Start::Any) {
            Some(dial) => dial.waiters.push(reply),
            None => drop(reply.send(Err(Error::UnknownDevice))),
        }
    }

    pub(super) async fn adopt(&mut self, session: phone::Session) -> SessionHandle {
        let phone::Session { connection, control, desktop, addr, via, resumed, route: path, relay } = session;
        let id = desktop.id.clone();
        match relay {
            Some(relay) => drop(self.relayed.insert(id.clone(), relay)),
            None => drop(self.relayed.remove(&id)),
        }
        let route = Route {
            peer: id.clone(),
            events: self.session_events_tx.clone(),
            transfers: self.transfers.clone(),
            heartbeat: session::HeartbeatMode::from_features(|feature| desktop.has(feature)),
            path,
        };
        let (handle, actor) = session::session(connection, control, Role::Phone, route);
        let (task_id, stable_id) = (id.clone(), handle.stable_id());
        self.running.spawn(async move { Ended { id: task_id, stable_id, result: actor.run().await } });
        if let Some(old) = self.sessions.insert(id.clone(), handle.clone()) {
            old.close(CloseCode::Done);
        }
        self.sync_insert_session(id.clone(), handle.clone());
        // Before finish_upgrades wakes the sends waiting on this move, so none goes out on the closing session.
        let clip = ClipPeer {
            granted: desktop.grants.clipboard,
            items: desktop.has(CLIP_ITEMS),
            clock: desktop.has(CLIP_CLOCK),
        };
        self.transfers.attach(id.clone(), handle.clone(), clip, desktop.has(LATE_HASH)).await;
        self.outbox.live(id.clone(), handle.clone(), desktop.has(SHARE_OUTBOX));
        self.retries.remove(&id);
        self.path_changed(&id, via, addr).await;
        if !matches!(via, Via::Bluetooth | Via::Relay) {
            self.open_standby(&desktop, &handle);
        }
        if let Some(status) = self.status {
            let (handle, status) = (handle.clone(), self.status_message(&id, status));
            self.status_to.insert(id.clone(), status.clone());
            if let Err(error) = handle.send(status).await {
                log::info!("{id}: sending the status: {error}");
            }
        }
        self.send_notifications(&id, &handle, &[]).await;
        Self::send_sharing(&desktop, &handle).await;
        self.emit(ClientEvent::Connected { desktop, addr, via, resumed });
        handle
    }

    /// Opens a Bluetooth standby link beside `handle`'s IP path, so a stalled Wi-Fi (a locked phone) moves the session
    /// over at once: LE L2CAP where the desktop takes it, else RFCOMM.
    pub(super) fn open_standby(&mut self, desktop: &Peer, handle: &SessionHandle) {
        if handle.path().is_none() {
            return;
        }
        let Some((le, open)) = self.phone.standby_opener(desktop) else { return };
        let (id, stable_id) = (desktop.id.clone(), handle.stable_id());
        if !self.standby_opening.insert((id.clone(), stable_id)) {
            return;
        }
        let standby = if le { Standby::Le } else { Standby::Rfcomm };
        self.standbys.spawn(async move {
            let opened =
                tokio::task::spawn_blocking(open).await.unwrap_or_else(|join| Err(std::io::Error::other(join)));
            (id, stable_id, standby, opened.map_err(Error::from))
        });
    }

    /// What follows a session's move to `via`, whether a new session or the same one on another path.
    pub(super) async fn path_changed(&mut self, id: &DeviceId, via: Via, addr: Option<SocketAddr>) {
        if via == Via::Bluetooth {
            log::info!("{id}: connected over Bluetooth");
            self.on_hotspot.remove(id);
            self.wifi_direct_failed.remove(id);
            self.next_probe = Some(Instant::now());
        } else {
            log::info!("{id}: connected at {}", addr.map_or_else(|| format!("{via:?}"), |addr| addr.to_string()));
            if via == Via::Relay {
                self.next_probe = Some(Instant::now());
            }
            if matches!(via, Via::Hotspot | Via::WifiDirect) {
                self.on_hotspot.insert(id.clone());
            } else {
                self.on_hotspot.remove(id);
            }
            self.finish_upgrades(id, &Ok(()));
            let busy = self.is_busy(id);
            self.slot_event(slot::Event::Adopted { peer: id.clone(), busy }).await;
        }
    }

    /// Whether `id`'s live session still runs through the relay it started on.
    pub(super) fn on_relay(&self, id: &DeviceId, handle: &SessionHandle) -> bool {
        self.relayed.contains_key(id) && handle.path().is_some_and(|path| matches!(path.via(), Some(Hop::Link(_))))
    }

    /// Whether `id`'s live session runs over Bluetooth: QUIC routed over an L2CAP or RFCOMM link.
    pub(super) fn on_bluetooth(&self, id: &DeviceId) -> bool {
        self.sessions.get(id).is_some_and(SessionHandle::on_bluetooth)
    }

    pub(super) fn sync_insert_session(&self, id: DeviceId, handle: SessionHandle) {
        if let Ok(mut live) = self.live_sessions.write() {
            live.insert(id, handle);
        }
    }

    pub(super) fn sync_remove_session(&self, id: &DeviceId) {
        if let Ok(mut live) = self.live_sessions.write() {
            live.remove(id);
        }
    }
}
