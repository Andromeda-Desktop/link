//! Accepts QUIC and Bluetooth connections and runs each one as a pairing attempt or a session, as the hub admits it.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use link_core::control::Control;
use link_core::identity::Spki;
use link_core::pairing::{client_guess, pair_as_server};
use link_core::path::Route;
#[cfg(unix)]
use link_core::path::{LinkKind, StreamLink};
use link_core::proto::message::Hello;
use link_core::proto::message::{
    BLUETOOTH_SCHEME, BT_LE, BT_PAIRING, CALL_APP, CALLS, CAPABILITIES, CLIP_CLOCK, CLIP_ITEMS, CONTROL, GROUP_CHANNEL,
    HEARTBEAT, HEARTBEAT_ON_DEMAND, LATE_HASH, MESSAGES, MIRROR_STREAMS, NOTIFICATION_CATEGORY, NOTIFICATION_REPLIES,
    NOTIFICATION_SYNC, PAIRING, PRESENTING, PUBLIC_SCHEME, RELAY_SCHEME, SCREEN_SHAPE, SHARE_OUTBOX, SHARING,
    STATUS_SIGNAL, STATUS_STORAGE, STATUS_TOGGLES, SYSTEM, SYSTEM_CONTROL, TERMINAL, TEXTS_MMS, WIFI_DIRECT_JOIN,
};
use link_core::proto::session::Role;
use link_core::proto::{CloseCode, VERSION};
use link_core::session::session as start_session;
use link_core::transport::{CONNECT_TIMEOUT, PathServer};
use link_core::wire::Connection;
use link_core::{Error, close_code_for, net, tls};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;

use crate::bluetooth::Bluetooth;

use crate::hub::{Admission, Attempt, HubHandle};

pub struct Listener {
    server: Arc<PathServer>,
    bluetooth: BluetoothState,
    context: Arc<Context>,
}

enum BluetoothState {
    /// The adapter registers; macOS asks the user first, which can take minutes.
    Starting(oneshot::Receiver<Bluetooth>),
    /// Held whole: the RFCOMM profile lives as long as its system bus connection inside.
    Ready(Bluetooth),
    /// The start task ended without a result.
    Gone,
}

/// Handshakes and sessions at once, over QUIC and Bluetooth: far above the phones one desktop pairs.
const MAX_CONNECTIONS: usize = 256;
/// Above this many, a new QUIC connection must answer a Retry first, so spoofed sources cost nothing.
const RETRY_ABOVE: usize = 16;

struct Context {
    hub: HubHandle,
    own: Spki,
    name: String,
    endpoint: quinn::Endpoint,
    /// Set once the adapter serves Link: its address, and whether it takes LE channels too.
    bluetooth: OnceLock<(String, bool)>,
    relay: Option<String>,
    /// This desktop's address as its relay sees it.
    relay_seen: watch::Receiver<Option<SocketAddr>>,
}

impl Listener {
    pub fn new(
        server: Arc<PathServer>,
        bluetooth: oneshot::Receiver<Bluetooth>,
        relay: Option<String>,
        relay_seen: watch::Receiver<Option<SocketAddr>>,
        hub: HubHandle,
        own: Spki,
        name: String,
    ) -> Self {
        let endpoint = server.endpoint.clone();
        let context = Arc::new(Context { hub, own, name, endpoint, bluetooth: OnceLock::new(), relay, relay_seen });
        Self { server, bluetooth: BluetoothState::Starting(bluetooth), context }
    }

    /// Runs until the daemon stops: a closed endpoint only ends accepting, since its sessions' close still has to go
    /// out over the links this holds.
    pub async fn run(mut self) -> anyhow::Result<()> {
        let mut connections = JoinSet::new();
        let mut accepting = true;
        loop {
            tokio::select! {
                incoming = self.server.endpoint.accept(), if accepting => {
                    let Some(incoming) = incoming else {
                        accepting = false;
                        continue;
                    };
                    if connections.len() >= MAX_CONNECTIONS {
                        incoming.refuse();
                    } else if connections.len() >= RETRY_ABOVE && incoming.may_retry() {
                        // A Retry proves the source address before the handshake costs a task.
                        let _ = incoming.retry();
                    } else {
                        connections.spawn(handle(incoming, self.server.clone(), self.context.clone()));
                    }
                }
                // An RFCOMM link: its QUIC connection arrives on the endpoint like any other.
                Some(connection) = next_bluetooth(&mut self.bluetooth, &self.context) => self.add_bluetooth(connection),
                Some(joined) = connections.join_next() => {
                    if let Err(join) = joined {
                        log::error!("connection task: {join}");
                    }
                }
                else => std::future::pending::<()>().await,
            }
        }
    }
}

/// The next RFCOMM connection; it takes the adapter first when it is still starting.
async fn next_bluetooth(state: &mut BluetoothState, context: &Context) -> Option<crate::bluetooth::Connection> {
    if let BluetoothState::Starting(ready) = state {
        *state = match ready.await {
            Ok(bluetooth) => {
                if let Some(address) = &bluetooth.address {
                    drop(context.bluetooth.set((address.clone(), bluetooth.le)));
                }
                BluetoothState::Ready(bluetooth)
            }
            Err(_) => BluetoothState::Gone,
        };
    }
    match state {
        BluetoothState::Ready(bluetooth) => bluetooth.incoming.recv().await,
        BluetoothState::Starting(_) | BluetoothState::Gone => std::future::pending().await,
    }
}

impl Listener {
    #[cfg(unix)]
    fn add_bluetooth(&self, connection: crate::bluetooth::Connection) {
        match StreamLink::new(connection, LinkKind::Bluetooth) {
            Ok(link) => log::info!("Bluetooth RFCOMM link {}", self.server.socket.accept_link(link)),
            Err(error) => log::info!("Bluetooth: {error}"),
        }
    }

    #[cfg(windows)]
    #[expect(clippy::unused_self, clippy::needless_pass_by_value, reason = "the Unix twin's signature")]
    fn add_bluetooth(&self, connection: crate::bluetooth::Connection) {
        match connection {}
    }
}

async fn handle(incoming: quinn::Incoming, server: Arc<PathServer>, context: Arc<Context>) {
    let remote = incoming.remote_address();
    let (connecting, path) = match server.accept(incoming) {
        Ok(accepted) => accepted,
        Err(error) => return log::info!("{remote}: {error}"),
    };
    let connection = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(error)) => return log::info!("{remote}: handshake failed: {error}"),
        Err(_) => return log::info!("{remote}: handshake timed out"),
    };
    let Ok(peer) = tls::peer_spki(connection.peer_identity()) else {
        return Connection::from(connection).close(CloseCode::ProtocolError);
    };
    path.follow_connection(&connection);
    let quic = connection;
    let connection = Connection::from(quic.clone());
    let result = match context.hub.admit(peer.clone()).await {
        Admission::Reject(code) => {
            log::info!("{remote}: {} rejected: {}", peer.device_id(), code.reason());
            connection.close(code);
            return;
        }
        Admission::Session => {
            server.socket.claimable(&quic);
            session(&connection, &peer, Some(path), &context).await
        }
        Admission::Pair(attempt) => pairing(&connection, &peer, Some(path), &attempt, &context).await,
    };
    ended(&connection, &peer, result, &context).await;
}

async fn ended(connection: &Connection, peer: &Spki, result: Result<(), Error>, context: &Context) {
    let id = peer.device_id();
    context.hub.disconnected(id.clone(), connection.stable_id()).await;
    match result {
        Ok(()) | Err(Error::Timeout | Error::Closed(_)) => log::info!("{id}: disconnected"),
        Err(error) => {
            log::info!("{id}: {error}");
            connection.close(close_code_for(&error));
        }
    }
}

async fn pairing(
    connection: &Connection,
    peer: &Spki,
    path: Option<Route>,
    attempt: &Attempt,
    context: &Context,
) -> Result<(), Error> {
    let mut control = Control::accept(connection, None).await?;
    let hello = control.hello_as_server(context.hello()).await?;
    pair_and_serve(connection, peer, path, control, hello, attempt, context).await
}

async fn pair_and_serve(
    connection: &Connection,
    peer: &Spki,
    path: Option<Route>,
    mut control: Control,
    hello: Hello,
    attempt: &Attempt,
    context: &Context,
) -> Result<(), Error> {
    // Any host on the network can connect: one that idles or sends garbage before its guess must not use up the window.
    let guess = client_guess(&mut control).await?;
    if let Err(code) = context.hub.claim_window(attempt.window).await {
        log::info!("{}: pairing refused: {}", peer.device_id(), code.reason());
        connection.close(code);
        return Ok(());
    }
    match pair_as_server(connection, &mut control, &attempt.secrets, &guess, &context.own, peer).await {
        Ok(()) => {
            if !context.hub.paired(peer.clone(), hello.name.clone(), attempt.window).await {
                // The phone has already stored this desktop; `unpaired` makes it forget it.
                connection.close(CloseCode::Unpaired);
                return Ok(());
            }
            serve(connection, peer, path, control, hello, context).await
        }
        Err(error) => {
            context.hub.pairing_failed(error.to_string(), attempt.window).await;
            Err(error)
        }
    }
}

async fn session(connection: &Connection, peer: &Spki, path: Option<Route>, context: &Context) -> Result<(), Error> {
    let mut control = Control::accept(connection, None).await?;
    let hello = control.hello_as_server(context.hello()).await?;
    if hello.addresses.iter().any(|address| address == PAIRING) {
        return match context.hub.readmit(peer.clone()).await {
            Admission::Pair(attempt) => pair_and_serve(connection, peer, path, control, hello, &attempt, context).await,
            Admission::Reject(code) => {
                log::info!("{}: asks to pair again: {}", peer.device_id(), code.reason());
                connection.close(code);
                Ok(())
            }
            Admission::Session => serve(connection, peer, path, control, hello, context).await,
        };
    }
    serve(connection, peer, path, control, hello, context).await
}

/// A live session: this connection's task runs its session actor until the peer leaves or the connection idles out.
async fn serve(
    connection: &Connection,
    peer: &Spki,
    path: Option<Route>,
    control: Control,
    hello: Hello,
    context: &Context,
) -> Result<(), Error> {
    let id = peer.device_id();
    let mut route = context.hub.route(id.clone());
    route.heartbeat = link_core::session::HeartbeatMode::from_features(|feature| {
        hello.addresses.iter().any(|entry| entry == feature)
    });
    route.path = path;
    let (handle, actor) = start_session(connection.clone(), control, Role::Desktop, route);
    context.hub.connected(id, hello, handle).await;
    actor.run().await
}

impl Context {
    fn hello(&self) -> Hello {
        let port = self.endpoint.local_addr().map_or(0, |addr| addr.port());
        let mut addresses: Vec<String> = net::local_addresses(port).iter().map(ToString::to_string).collect();
        addresses.extend(self.bluetooth.get().iter().map(|(address, _)| format!("{BLUETOOTH_SCHEME}{address}")));
        addresses.extend(self.relay.iter().map(|spec| format!("{RELAY_SCHEME}{spec}")));
        addresses.extend(self.relay_seen.borrow().map(|seen| format!("{PUBLIC_SCHEME}{seen}")));
        if let Some((_, le)) = self.bluetooth.get() {
            addresses.push(BT_PAIRING.to_owned());
            if *le {
                addresses.push(BT_LE.to_owned());
            }
        }
        if cfg!(target_os = "linux") {
            addresses.extend([WIFI_DIRECT_JOIN.to_owned(), GROUP_CHANNEL.to_owned()]);
        }
        if cfg!(unix) {
            addresses.push(TERMINAL.to_owned());
        }
        addresses.extend(
            [
                STATUS_SIGNAL,
                STATUS_STORAGE,
                MESSAGES,
                TEXTS_MMS,
                CALLS,
                CALL_APP,
                CONTROL,
                PRESENTING,
                CAPABILITIES,
                SYSTEM,
                SYSTEM_CONTROL,
                STATUS_TOGGLES,
                NOTIFICATION_SYNC,
                NOTIFICATION_REPLIES,
                NOTIFICATION_CATEGORY,
                CLIP_ITEMS,
                CLIP_CLOCK,
                SHARE_OUTBOX,
                MIRROR_STREAMS,
                SCREEN_SHAPE,
                HEARTBEAT,
                HEARTBEAT_ON_DEMAND,
                LATE_HASH,
                SHARING,
            ]
            .map(str::to_owned),
        );
        Hello { version: VERSION, name: self.name.clone(), addresses }
    }
}
