//! Keeps the session from going idle while a phone mirrors here or presents (the daemon's `KeepAwake`), with an
//! inhibit on the shell's org.freedesktop.ScreenSaver; the shell drops it too if this process exits.

use zbus::names::UniqueName;

const SERVICE: &str = "org.freedesktop.ScreenSaver";
const PATH: &str = "/org/freedesktop/ScreenSaver";

pub struct Awake {
    proxy: zbus::Proxy<'static>,
    on: bool,
    /// The inhibit's cookie, and the unique bus name of the server that gave it.
    cookie: Option<(u32, Option<String>)>,
}

impl Awake {
    pub async fn connect(bus: &zbus::Connection) -> zbus::Result<Self> {
        let proxy = zbus::Proxy::new_owned(bus.clone(), SERVICE, PATH, SERVICE).await?;
        Ok(Self { proxy, on: false, cookie: None })
    }

    /// The changes of the `ScreenSaver` server, for [`Awake::server_changed`].
    pub async fn watch(&self) -> zbus::Result<zbus::proxy::OwnerChangedStream<'static>> {
        self.proxy.receive_owner_changed().await
    }

    pub async fn set(&mut self, on: bool) {
        self.on = on;
        if on && self.cookie.is_none() {
            match self.inhibit().await {
                Ok(cookie) => {
                    log::info!("keeping the session awake");
                    self.cookie = Some(cookie);
                }
                Err(error) => log::warn!("inhibiting idle: {error}"),
            }
        } else if !on && let Some((cookie, _)) = self.cookie.take() {
            match self.proxy.call::<_, _, ()>("UnInhibit", &(cookie,)).await {
                Ok(()) => log::info!("the session may go idle again"),
                Err(error) => log::warn!("releasing the idle inhibit: {error}"),
            }
        }
    }

    /// The shell stopped (None) or restarted. Its new server has no inhibit of ours, and there an old cookie may be
    /// another app's.
    pub async fn server_changed(&mut self, server: Option<&UniqueName<'_>>) {
        let server = server.map(ToString::to_string);
        if self.cookie.as_ref().is_some_and(|(_, given_by)| *given_by != server) {
            self.cookie = None;
        }
        if server.is_some() && self.on {
            self.set(true).await;
        }
    }

    async fn inhibit(&self) -> zbus::Result<(u32, Option<String>)> {
        let why = ("Andromeda Link", "A phone shows its screen or presents");
        let reply = self.proxy.call_method("Inhibit", &why).await?;
        let cookie = reply.body().deserialize::<u32>()?;
        Ok((cookie, reply.header().sender().map(ToString::to_string)))
    }
}
