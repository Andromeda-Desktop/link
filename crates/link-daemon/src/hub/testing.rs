//! A hub and a real phone session under it, for the hub's unit tests.
#![expect(clippy::expect_used, reason = "a failed step fails the test")]

use std::net::SocketAddr;
use std::path::PathBuf;

use link_core::control::Control;
use link_core::identity::{DeviceId, Identity};
use link_core::inbox::Inbox;
use link_core::proto::VERSION;
use link_core::proto::message::Hello;
use link_core::proto::session::Role;
use link_core::session::{HeartbeatMode, Route, SessionHandle, session};
use link_core::store::{Peer, Store};
use link_core::tls::ServerPin;
use link_core::transport::{Dialer, PathServer, server_endpoint};
use link_core::wire::Connection;
use tokio::sync::mpsc;

use super::{Event, Hub, HubHandle, Request, Transfers};

/// A desktop with one paired phone, which connects as often as a test wants.
pub struct Rig {
    pub hub: Hub,
    pub id: DeviceId,
    pub phone: Identity,
    pub media: mpsc::Receiver<Request>,
    events: mpsc::Receiver<Event>,
    desktop: Identity,
    dir: PathBuf,
}

/// The phone's end of a session, which lives as long as this.
pub struct PhoneEnd {
    pub stable_id: usize,
    pub connection: Connection,
    _control: Control,
}

impl Rig {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("link-hub-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (desktop, phone) = (Identity::generate().expect("key"), Identity::generate().expect("key"));
        let id = phone.device_id();
        let mut store = Store::default();
        store.upsert(Peer::new(phone.spki(), "phone".to_owned()));
        let paths = crate::paths::Paths {
            state: dir.clone(),
            identity: dir.join("identity.pk8"),
            sealed_identity: dir.join("identity.cred"),
            devices: dir.join("devices.json"),
            downloads: dir.join("downloads"),
            art: dir.join("art"),
            notifications: dir.join("notifications"),
        };
        let (handle, actor, transfer_events) =
            link_core::transfer::transfers(Inbox::new(dir.join("downloads"), &dir).expect("inbox"));
        tokio::spawn(actor.run());
        let (signals, localsend_signals) = mpsc::unbounded_channel();
        let (_localsend_actor, localsend, _nearby) =
            crate::localsend::LocalSend::new(&dir, dir.join("downloads"), "desktop".to_owned(), signals)
                .expect("localsend");
        let transfers = Transfers { handle, events: transfer_events, localsend, localsend_signals };
        let (desktop_media, media) = crate::desktop_media::channel();
        let puncher = PathServer::bind(&desktop, SocketAddr::from(([127, 0, 0, 1], 0))).expect("endpoint").puncher;
        let (hub, _handle, _snapshots, events) =
            Hub::new(desktop.spki().clone(), store, paths, desktop_media, transfers, puncher, None);
        Self { hub, id, phone, media, events, desktop, dir }
    }

    /// A handle to the hub, whose queue stays open as long as this.
    pub fn handle(&self) -> HubHandle {
        self.hub.me.clone()
    }

    /// Dials the desktop from the phone and hands the session to the hub, as the listener does.
    pub async fn connect(&mut self) -> PhoneEnd {
        let (session, hello, phone) = self.session().await;
        self.hub.connected(self.id.clone(), hello, session).await;
        phone
    }

    /// A session from the phone that the hub has not been told of.
    pub async fn session(&self) -> (SessionHandle, Hello, PhoneEnd) {
        let server = server_endpoint(&self.desktop, SocketAddr::from(([127, 0, 0, 1], 0))).expect("server");
        let phone_dialer = Dialer::new(&self.phone).expect("dialer");
        let pin = ServerPin::Key(self.desktop.spki().fingerprint());
        let accept = async { server.accept().await.expect("incoming").await.expect("accepted") };
        let (dialed, accepted) = tokio::join!(phone_dialer.dial(server.local_addr().expect("address"), pin), accept);
        let (phone, desktop) = (Connection::from(dialed.expect("dialed").connection), Connection::from(accepted));
        let own = |name: &str| Hello { version: VERSION, name: name.to_owned(), addresses: Vec::new() };
        let (phone_control, (desktop_control, hello)) = tokio::join!(
            async {
                let mut control = Control::open(&phone, None).await.expect("phone control");
                control.hello_as_client(own("phone")).await.expect("phone hello");
                control
            },
            async {
                let mut control = Control::accept(&desktop, None).await.expect("desktop control");
                let hello = control.hello_as_server(own("desktop")).await.expect("desktop hello");
                (control, hello)
            }
        );
        let route = Route {
            peer: self.id.clone(),
            events: self.hub.me.session_events.clone(),
            transfers: self.hub.transfers.clone(),
            heartbeat: HeartbeatMode::TransportOnly,
            path: None,
        };
        let (handle, actor) = session(desktop, desktop_control, Role::Desktop, route);
        tokio::spawn(actor.run());
        let end = PhoneEnd { stable_id: handle.stable_id(), connection: phone, _control: phone_control };
        (handle, hello, end)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.dir));
    }
}

/// The events the hub emitted since the last call.
pub fn events(rig: &mut Rig) -> Vec<Event> {
    std::iter::from_fn(|| rig.events.try_recv().ok()).collect()
}

/// What the hub asked the desktop's players since the last call.
pub fn players(rig: &mut Rig) -> Vec<Request> {
    std::iter::from_fn(|| rig.media.try_recv().ok()).collect()
}
