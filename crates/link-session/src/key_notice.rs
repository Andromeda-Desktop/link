//! Tells the user that `andromeda-linkd` cannot read its sealed key, once per outage: the daemon ends and is started
//! again, so it cannot tell them itself.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::time::Instant;
use zbus::Variant;

const UNIT: &str = "andromeda-linkd.service";
/// A refusal that passes within this time is not worth a notice.
const PATIENCE: Duration = Duration::from_secs(30);

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait Manager {
    fn subscribe(&self) -> zbus::Result<()>;
    fn load_unit(&self, name: &str) -> zbus::Result<zbus::OwnedObjectPath>;
}

#[zbus::proxy(interface = "org.freedesktop.systemd1.Service", default_service = "org.freedesktop.systemd1")]
trait Service {
    #[zbus(property)]
    fn exec_main_status(&self) -> zbus::Result<i32>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[expect(clippy::too_many_arguments, reason = "the interface's own")]
    fn notify(
        &self,
        app: &str,
        replaces: u32,
        icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Variant<'_>>,
        timeout: i32,
    ) -> zbus::Result<u32>;
    fn close_notification(&self, id: u32) -> zbus::Result<()>;
}

#[derive(Debug, PartialEq)]
enum Notice {
    Quiet,
    /// The key was refused; the user hears of it at this time, unless the daemon is back by then.
    Due(Instant),
    Shown(u32),
}

/// A session without systemd has no unit to follow: this ends then.
pub async fn run(bus: zbus::Connection) {
    if let Err(error) = follow(&bus, PATIENCE).await {
        log::debug!("not following {UNIT}: {error}");
    }
}

async fn follow(bus: &zbus::Connection, patience: Duration) -> zbus::Result<()> {
    let manager = ManagerProxy::new(bus).await?;
    // systemd announces a unit's changes only while someone is subscribed.
    manager.subscribe().await?;
    let service = ServiceProxy::builder(bus).path(manager.load_unit(UNIT).await?).build().await?;
    let notifications = NotificationsProxy::new(bus).await?;
    let dbus = zbus::fdo::DBusProxy::new(bus).await?;
    let mut owners = dbus.receive_name_owner_changed_with_args(&[(0, link_api::SERVICE)]).await?;
    let mut ended = service.receive_exec_main_status_changed().await;
    let mut notice = Notice::Quiet;
    loop {
        let due = match notice {
            Notice::Due(at) => Some(at),
            Notice::Quiet | Notice::Shown(_) => None,
        };
        tokio::select! {
            Some(status) = ended.next() => {
                if notice == Notice::Quiet && status.get().await? == link_api::KEY_UNREADABLE {
                    notice = Notice::Due(Instant::now() + patience);
                }
            }
            Some(change) = owners.next() => {
                if change.args()?.new_owner().is_some() {
                    if let Notice::Shown(id) = notice {
                        // The user may have closed it.
                        drop(notifications.close_notification(id).await);
                    }
                    notice = Notice::Quiet;
                }
            }
            () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                let hints = HashMap::from([("desktop-entry", Variant::from("org.andromeda.Link"))]);
                let shown = notifications
                    .notify(
                        "Link",
                        0,
                        "phone",
                        "Link can’t read its key",
                        "Your phones can’t connect until it can. Link keeps trying; restarting the computer may help.",
                        &[],
                        hints,
                        -1,
                    )
                    .await;
                notice = match shown {
                    Ok(id) => Notice::Shown(id),
                    Err(error) => {
                        log::warn!("Notify: {error}");
                        Notice::Due(Instant::now() + patience)
                    }
                };
            }
            else => return Ok(()),
        }
    }
}
