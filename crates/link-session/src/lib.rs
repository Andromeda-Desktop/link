//! `andromeda-link-session`: Link's desktop integration outside `andromeda-linkd`'s sandbox: phone notifications
//! through the session's notification server, the clipboard both ways, the phone as touchpad and keyboard, and the
//! output volume, each through a backend the session offers. See "Stage 0" in `docs/link-v2.md`.

#[cfg(target_os = "linux")]
mod audio_nodes;
#[cfg_attr(target_os = "macos", path = "macos/awake.rs")]
#[cfg_attr(windows, path = "windows/awake.rs")]
mod awake;
#[cfg(target_os = "linux")]
mod camera;
mod clipboard;
mod input;
#[cfg(target_os = "linux")]
mod key_notice;
mod link;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod mic;
#[cfg(target_os = "linux")]
mod notify;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(any(target_os = "linux", windows))]
mod prefetch;
mod ring;
#[cfg(target_os = "linux")]
mod screen;
#[cfg(target_os = "linux")]
mod shown;
#[cfg(target_os = "linux")]
mod speaker;
#[cfg_attr(target_os = "macos", path = "macos/system.rs")]
#[cfg_attr(windows, path = "windows/system.rs")]
mod system;
#[cfg_attr(target_os = "macos", path = "macos/volume.rs")]
#[cfg_attr(windows, path = "windows/volume.rs")]
mod volume;
// Not `windows`: that name would shadow the `windows` crate.
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod win;

use anyhow::Context;
use futures_util::{FutureExt, StreamExt};
#[cfg(target_os = "linux")]
use tokio::signal::unix::{SignalKind, signal};

#[cfg(target_os = "linux")]
use crate::notify::{Notifications, Posted};

/// The daemon's socket or pipe, waited for: at login the service manager starts this and the daemon together.
#[cfg(any(target_os = "macos", windows))]
async fn connect_daemon() -> anyhow::Result<zbus::Connection> {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
    let started = std::time::Instant::now();
    loop {
        match link_api::connect().await {
            Ok(connection) => return Ok(connection),
            Err(error) if started.elapsed() >= WAIT => {
                return Err(anyhow::Error::new(error).context("connecting to andromeda-linkd"));
            }
            Err(error) => log::debug!("andromeda-linkd not up yet: {error}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// The backend a connect attempt found, if any; a failure is logged and skipped.
fn attempt<T>(name: &str, result: anyhow::Result<Option<T>>) -> Option<T> {
    match result {
        Ok(Some(backend)) => Some(backend),
        Ok(None) => {
            log::debug!("no {name} in this session");
            None
        }
        Err(error) => {
            log::warn!("{name}: {error:#}");
            None
        }
    }
}

#[cfg(target_os = "linux")]
fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("WAYLAND_SOCKET").is_some()
}

async fn next_clipboard(clipboard: &mut Option<clipboard::Backend>) -> anyhow::Result<clipboard::Event> {
    match clipboard {
        Some(clipboard) => clipboard.next().await,
        None => std::future::pending().await,
    }
}

async fn pump_input(input: &mut Option<input::Backend>) -> anyhow::Result<()> {
    match input {
        Some(input) => input.pump().await,
        None => std::future::pending().await,
    }
}

/// Runs a phone's input; the daemon sends it only from devices holding the input grant. `point` finds a remote-control
/// point on the shown monitor.
fn on_remote_input(
    signal: &link_api::RemoteInput,
    input: &mut Option<input::Backend>,
    held: &mut input::Held,
    point: impl Fn(i32, i32) -> Option<input::Point>,
) -> anyhow::Result<()> {
    let (Ok(args), Some(backend)) = (signal.args(), input.as_mut()) else { return Ok(()) };
    let action = match args.action {
        "point" => point(args.dx, args.dy).map(input::Action::Point),
        action => input::Action::parse(action, args.dx, args.dy, args.detail.to_owned()),
    };
    let Some(action) = action else {
        // Unknown here, or a point outside a shared monitor.
        log::debug!("remote input {} ignored", args.action);
        return Ok(());
    };
    held.run(backend, args.device_id, action).context("the input backend stopped")
}

/// Drains a ready burst of `remote_input` signals in one pass, coalescing consecutive motion/scroll/point signals
/// from the same phone and flushing the input backend once at the end of the burst.
#[cfg(target_os = "linux")]
fn on_remote_inputs(
    first: &link_api::RemoteInput,
    remote_input: &mut link_api::RemoteInputStream,
    input: &mut Option<input::Backend>,
    held: &mut input::Held,
    point: impl Fn(i32, i32) -> Option<input::Point>,
) -> anyhow::Result<()> {
    let Some(backend) = input.as_mut() else { return Ok(()) };
    let mut batch = vec![first.clone()];
    while let Some(Some(next)) = remote_input.next().now_or_never() {
        batch.push(next);
    }
    let mut pending: Option<(String, input::Action)> = None;
    for signal in &batch {
        let Ok(args) = signal.args() else { continue };
        let action = match args.action {
            "point" => point(args.dx, args.dy).map(input::Action::Point),
            action => input::Action::parse(action, args.dx, args.dy, args.detail.to_owned()),
        };
        let Some(action) = action else {
            log::debug!("remote input {} ignored", args.action);
            continue;
        };
        match (pending.take(), action) {
            (Some((dev, input::Action::Move(px, py))), input::Action::Move(dx, dy)) if dev == args.device_id => {
                pending = Some((dev, input::Action::Move(px + dx, py + dy)));
            }
            (Some((dev, input::Action::Scroll(px, py))), input::Action::Scroll(dx, dy)) if dev == args.device_id => {
                pending = Some((dev, input::Action::Scroll(px + dx, py + dy)));
            }
            (Some((dev, input::Action::Point(_))), input::Action::Point(next)) if dev == args.device_id => {
                pending = Some((dev, input::Action::Point(next)));
            }
            (prev, action) => {
                if let Some((dev, prev)) = prev {
                    held.queue(backend, &dev, prev).context("the input backend stopped")?;
                }
                match action {
                    input::Action::Move(..) | input::Action::Scroll(..) | input::Action::Point(..) => {
                        pending = Some((args.device_id.to_owned(), action));
                    }
                    discrete => held.queue(backend, args.device_id, discrete).context("the input backend stopped")?,
                }
            }
        }
    }
    if let Some((dev, prev)) = pending.take() {
        held.queue(backend, &dev, prev).context("the input backend stopped")?;
    }
    backend.flush().context("the input backend stopped")
}

/// `phone` sends no more input, or no phone does for None: the buttons it left down are released. The input it sent
/// before runs first: select takes ready streams in any order, and a press read after this would stay down.
fn input_ended(
    phone: Option<&str>,
    remote_input: &mut link_api::RemoteInputStream,
    input: &mut Option<input::Backend>,
    held: &mut input::Held,
    point: impl Fn(i32, i32) -> Option<input::Point>,
) -> anyhow::Result<()> {
    while let Some(Some(signal)) = remote_input.next().now_or_never() {
        on_remote_input(&signal, input, held, &point)?;
    }
    match input {
        Some(backend) => held.release(backend, phone).context("the input backend stopped"),
        None => Ok(()),
    }
}

/// Where the touchpad stands in the optional capabilities.
#[cfg(target_os = "linux")]
const TOUCHPAD: usize = 5;
/// How often to look for the touchpad service, ten seconds apart, before it counts as not there. A desktop without
/// `/dev/uinput` starts and ends the service each time.
#[cfg(target_os = "linux")]
const TOUCHPAD_TRIES: u8 = 6;

/// Feeds a phone's fingers to the touchpad; the daemon sends them only from devices holding the input grant.
#[cfg(target_os = "linux")]
fn on_remote_touch(signal: &link_api::RemoteTouch, touchpad: &mut Option<input::uinput::Touchpad>) {
    let (Ok(args), Some(pad)) = (signal.args(), touchpad.as_mut()) else { return };
    let touched = pad.touch(args.device_id, &args.contacts);
    keep_touchpad(touchpad, touched);
}

/// A touchpad whose service stopped (an upgrade, a hang) is gone, and everything else goes on.
#[cfg(target_os = "linux")]
fn keep_touchpad(touchpad: &mut Option<input::uinput::Touchpad>, done: std::io::Result<()>) {
    if let Err(error) = done {
        log::warn!("the touchpad service stopped: {error}");
        *touchpad = None;
    }
}

/// [`input_ended`] for the touchpad: the fingers left down lift.
#[cfg(target_os = "linux")]
fn touch_ended(
    phone: Option<&str>,
    remote_touch: &mut link_api::RemoteTouchStream,
    touchpad: &mut Option<input::uinput::Touchpad>,
) {
    while let Some(Some(signal)) = remote_touch.next().now_or_never() {
        on_remote_touch(&signal, touchpad);
    }
    if let Some(pad) = touchpad {
        let lifted = pad.lift(phone);
        keep_touchpad(touchpad, lifted);
    }
}

async fn volume_changed(volume: &mut Option<volume::Volume>) -> anyhow::Result<()> {
    match volume {
        Some(volume) => volume.changed().await,
        None => std::future::pending().await,
    }
}

/// Runs a phone's command; the daemon sends it only from devices holding the system grant. The error is for the user.
async fn system_command(
    volume: Option<&volume::Volume>,
    system: &mut system::System,
    command: &str,
    value: u32,
) -> Result<(), String> {
    let volume = || volume.ok_or_else(|| "No volume control on this desktop".to_owned());
    let failed = |error: anyhow::Error| format!("Volume failed: {error:#}");
    match command {
        "set-volume" => volume()?.set_volume(u8::try_from(value.min(100)).unwrap_or(100)).await.map_err(failed),
        "set-mute" => volume()?.set_muted(value != 0).await.map_err(failed),
        _ => system.run(command, value).await,
    }
}

/// What this session can do, as `org.andromeda.Link1.SetSessionCapabilities` takes it.
#[cfg(target_os = "linux")]
fn capabilities(optional: [(bool, &'static str); 6], system: &system::System) -> Vec<&'static str> {
    std::iter::once("notifications")
        .chain(optional.into_iter().filter(|(on, _)| *on).map(|(_, name)| name))
        .chain(system.capabilities())
        .collect()
}

async fn report(link: &link::Link, capabilities: &[&str], volume: Option<&volume::Volume>, system: &system::System) {
    link.report_capabilities(capabilities).await;
    report_status(link, volume, system).await;
}

/// Reports the desktop's state to the daemon, which sends phones a change.
async fn report_status(link: &link::Link, volume: Option<&volume::Volume>, system: &system::System) {
    let volume = match volume {
        Some(volume) => volume.read().await.inspect_err(|error| log::warn!("reading the volume: {error:#}")).ok(),
        None => None,
    };
    link.report_desktop_status(volume, &system.read().await).await;
}

/// Gives a new selection to the daemon, which sends it to phones now or on connect, or serves a paste of `remote`,
/// the phone clip the selection holds as (device id, clip id); on Windows the paste names its clip. `prefetch` follows
/// the selection: none once another app's, a new one when a phone clip becomes it. A phone clip's own selection never
/// comes back here.
fn on_clipboard(
    link: &link::Link,
    event: clipboard::Event,
    #[cfg(unix)] remote: Option<(String, u64)>,
    #[cfg(any(target_os = "linux", windows))] prefetch: &mut Option<prefetch::Prefetch>,
) {
    #[cfg(any(target_os = "linux", windows))]
    let pasted = prefetch.clone();
    match event {
        clipboard::Event::Local { types } => {
            #[cfg(any(target_os = "linux", windows))]
            {
                *prefetch = None;
            }
            // In a task: a large offer must not hold up a paste the loop has to serve meanwhile.
            let link = link.clone();
            tokio::spawn(async move { link.offer_clipboard(types).await });
        }
        #[cfg(unix)]
        clipboard::Event::Paste { mime, sink, done } => {
            let link = link.clone();
            tokio::spawn(async move {
                let pulled = match remote {
                    Some(remote) => {
                        #[cfg(target_os = "linux")]
                        let served = match pasted {
                            Some(prefetch) => prefetch.serve(&remote, &mime, sink).await,
                            None => Err(sink),
                        };
                        #[cfg(not(target_os = "linux"))]
                        let served: Result<bool, std::os::fd::OwnedFd> = Err(sink);
                        match served {
                            Ok(written) => written,
                            Err(sink) => link.pull_clipboard(&remote.0, remote.1, &mime, sink).await,
                        }
                    }
                    None => false,
                };
                if let Some(done) = done {
                    let _ = done.send(pulled);
                }
            });
        }
        #[cfg(windows)]
        clipboard::Event::Paste { device, id, mime, reply } => {
            let link = link.clone();
            tokio::spawn(async move {
                let clip = (device, id);
                let held = match &pasted {
                    Some(prefetch) => prefetch.held(&clip, &mime).await,
                    None => None,
                };
                let data = match held {
                    Some(held) => held.data().map(<[u8]>::to_vec),
                    None => link.pull_clipboard(&clip.0, clip.1, &mime).await,
                };
                // The clipboard thread blocks on this answer, so the channel is never full.
                if reply.try_send(data).is_err() {
                    log::warn!("the clipboard thread stopped before a paste of {mime} was answered");
                }
            });
        }
        #[cfg(windows)]
        clipboard::Event::Taken { device, id, mimes, size } => {
            *prefetch = prefetch::Prefetch::start(link, &device, id, &mimes, size);
        }
    }
}

/// The native backends, then on Wayland the portal for what they lack. The portal's first session asks the user.
#[cfg(target_os = "linux")]
async fn backends(bus: &zbus::Connection) -> (Option<clipboard::Backend>, Option<input::Backend>) {
    let mut clipboard = clipboard::Backend::native();
    let mut input = input::Backend::native();
    if on_wayland()
        && (clipboard.is_none() || input.is_none())
        && let Some(session) = attempt("RemoteDesktop portal", portal::Session::start(bus).await)
    {
        if clipboard.is_none() {
            clipboard = clipboard::Backend::portal(&session).await;
        }
        if input.is_none() {
            input = input::Backend::portal(&session).await;
        }
    }
    match &clipboard {
        Some(backend) => log::info!("clipboard through {}", backend.name()),
        None => log::warn!("no clipboard backend"),
    }
    match &input {
        Some(backend) => log::info!("input through {}", backend.name()),
        None => log::warn!("no input backend"),
    }
    (clipboard, input)
}

/// The program; `args` follow the program name. On macOS the Link app's own executable runs it as `--session`, so
/// macOS asks for and keeps one set of permissions for all of Link.
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,zbus=warn,tracing=warn"))
        .format_timestamp(None)
        .init();
    #[cfg(target_os = "macos")]
    if args.into_iter().any(|arg| arg == macos::PERMISSIONS_FLAG) {
        std::process::exit(macos::permissions());
    }
    #[cfg(not(target_os = "macos"))]
    drop(args);
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(run())
}

#[cfg(target_os = "macos")]
async fn run() -> anyhow::Result<()> {
    macos::run().await
}

#[cfg(windows)]
async fn run() -> anyhow::Result<()> {
    win::run().await
}

#[cfg(target_os = "linux")]
#[expect(clippy::too_many_lines, reason = "one select arm per event source")]
async fn run() -> anyhow::Result<()> {
    let bus = zbus::Connection::session().await?;
    tokio::spawn(key_notice::run(bus.clone()));
    let link = link::Link::connect(&bus).await?;
    let mut notifications = Notifications::connect(&bus, link.clone()).await?;
    // Subscribed before the backends start, so signals sent while a portal dialog waits are queued, not lost.
    let mut posted = link.proxy.receive_notification_posted().await?;
    let mut removed = link.proxy.receive_notification_removed().await?;
    let mut invoked = notifications.proxy.receive_signal("ActionInvoked").await?;
    let mut replied = notifications.proxy.receive_signal("NotificationReplied").await?;
    let mut closed = notifications.proxy.receive_signal("NotificationClosed").await?;
    let mut notification_server = notifications.proxy.receive_owner_changed().await?;
    let mut clip_offered = link.proxy.receive_clipboard_offered().await?;
    let mut remote_input = link.proxy.receive_remote_input().await?;
    let mut remote_touch = link.proxy.receive_remote_touch().await?;
    let mut input_over = link.proxy.receive_remote_input_ended().await?;
    let mut remote_requested = link.proxy.receive_remote_control_requested().await?;
    let mut remote_stopped = link.proxy.receive_remote_control_stopped().await?;
    let mut system_commands = link.proxy.receive_system_command().await?;
    let mut ring_requests = link.proxy.receive_ring_requested().await?;
    let mut ring = ring::Ring::default();
    let ring_wanted = ring::wanted();
    // At login the portal and the shell may start after this; their capabilities need a restart to be reported.
    let mut late_check = tokio::time::interval(std::time::Duration::from_secs(10));
    let mut terminate = signal(SignalKind::terminate())?;
    let mut daemon_owner = link.proxy.inner().receive_owner_changed().await?;
    let (mut lock_changed, mut show_locked_changed, mut access_off) = notifications.watch(&bus).await?;
    notifications.catch_up().await;
    let mut keep_awake = link.proxy.receive_keep_awake_changed().await;
    let mut awake = awake::Awake::connect(&bus).await?;
    let mut awake_server = awake.watch().await?;
    awake.set(link.proxy.keep_awake().await.unwrap_or(false)).await;
    // The portal dialog can wait for minutes; a stop must not wait for it.
    let (mut clipboard, mut input) = tokio::select! {
        backends = backends(&bus) => backends,
        _ = terminate.recv() => return Ok(()),
    };
    let mut volume = attempt("WirePlumber volume", volume::Volume::connect().await);
    let mut system = system::System::connect(&bus).await;
    // Remote control needs input too: the phone without it would only watch.
    let screen = input.is_some() && screen::available(&bus).await;
    let (screen_requests, screen_target) = screen::spawn(bus.clone(), link.clone());
    let nodes = attempt("PipeWire nodes", audio_nodes::Nodes::start().map(Some));
    let mut speakers = nodes
        .clone()
        .and_then(|nodes| attempt("phone speakers", speaker::Speakers::new(link.clone(), nodes).map(Some)));
    let mut device_info = link.proxy.receive_device_info_changed().await;
    let mut mics =
        nodes.clone().and_then(|nodes| attempt("phone microphones", mic::Mics::new(nodes, mic::Kind::Mic).map(Some)));
    let mut mic_requests = link.proxy.receive_mic_requested().await?;
    let mut sounds = nodes.and_then(|nodes| attempt("phone sound", mic::Mics::new(nodes, mic::Kind::Sound).map(Some)));
    let mut sound_requests = link.proxy.receive_phone_sound_requested().await?;
    let mut cameras = attempt("phone webcams", camera::Cameras::new().map(Some));
    let mut camera_requests = link.proxy.receive_camera_requested().await?;
    if let Some(speakers) = speakers.as_mut() {
        speakers.refresh().await;
    }
    let mut held = input::Held::default();
    let mut touchpad = attempt("touchpad service", input::uinput::Touchpad::open().map(Some).map_err(Into::into));
    let mut touchpad_tries = TOUCHPAD_TRIES;
    let mut optional = [
        (clipboard.is_some(), "clipboard"),
        (input.is_some(), "input"),
        (volume.is_some(), "volume"),
        (screen, "screen"),
        (input.as_ref().is_some_and(input::Backend::shortcuts), "shortcuts"),
        (touchpad.is_some(), "touchpad"),
    ];
    let mut can = capabilities(optional, &system);
    log::info!("can: {}", can.join(", "));
    report(&link, &can, volume.as_ref(), &system).await;
    // The phone clip the selection serves, as (device id, clip id).
    let mut remote: Option<(String, u64)> = None;
    let mut prefetch: Option<prefetch::Prefetch> = None;
    log::info!("running");
    let replaced = replaced();
    tokio::pin!(replaced);
    loop {
        // The touchpad service comes and goes without this program; phones are told.
        let has_touchpad = &mut optional[TOUCHPAD].0;
        if *has_touchpad != touchpad.is_some() {
            *has_touchpad = touchpad.is_some();
            touchpad_tries = TOUCHPAD_TRIES;
            can = capabilities(optional, &system);
            link.report_capabilities(&can).await;
        }
        tokio::select! {
            Some(signal) = posted.next() => {
                if let Ok(args) = signal.args() {
                    notifications.posted(Posted::from(&args)).await;
                }
            }
            Some(signal) = removed.next() => {
                if let Ok(args) = signal.args() {
                    notifications.removed(args.device_id, args.id).await;
                }
            }
            Some(message) = invoked.next() => {
                if let Ok((shown, key)) = message.body().deserialize::<(u32, String)>() {
                    notifications.action_invoked(shown, &key).await;
                }
            }
            Some(message) = replied.next() => {
                if let Ok((shown, text)) = message.body().deserialize::<(u32, String)>() {
                    notifications.replied(shown, text).await;
                }
            }
            Some(message) = closed.next() => {
                if let Ok((shown, reason)) = message.body().deserialize::<(u32, u32)>() {
                    notifications.closed(shown, reason).await;
                }
            }
            Some(server) = notification_server.next() => notifications.server_changed(server.as_ref()).await,
            Some(signal) = clip_offered.next() => {
                // The daemon forwards only offers from devices holding the clipboard grant.
                let Ok(args) = signal.args() else { continue };
                let (device, id) = (args.device_id.to_owned(), args.id);
                let mimes: Vec<String> = args.mimes.iter().map(|&mime| mime.to_owned()).collect();
                if let Some(backend) = clipboard.as_mut() {
                    match backend.offer_remote(&prefetch::offered(&mimes, args.size)).await {
                        Ok(()) => {
                            prefetch = prefetch::Prefetch::start(&link, &device, id, &mimes, args.size);
                            remote = Some((device, id));
                        }
                        Err(error) => log::warn!("taking the selection for {device}'s clip: {error}"),
                    }
                }
            }
            event = next_clipboard(&mut clipboard) => match event {
                Ok(event) => on_clipboard(&link, event, remote.clone(), &mut prefetch),
                // The unit restarts the service, which connects the backends again.
                Err(error) => return Err(error.context("the clipboard backend stopped")),
            },
            // No stream arm has a guard: zbus queues a Link1 owner change in every signal stream, and one never polled
            // stops all delivery after 8 of them (4 daemon restarts).
            Some(signal) = ring_requests.next() => {
                let (true, Ok(args)) = (ring_wanted, signal.args()) else { continue };
                ring.set(&link, args.device_id, args.on).await;
            }
            () = ring.timed_out() => ring.stop(&link).await,
            _ = late_check.tick(), if touchpad.is_none() && touchpad_tries > 0
                || (input.is_some() && !screen) || !system.has_shell() =>
            {
                if touchpad.is_none() && touchpad_tries > 0 {
                    touchpad_tries -= 1;
                    touchpad = tokio::task::spawn_blocking(input::uinput::Touchpad::open).await?.ok();
                }
                if (input.is_some() && !screen && screen::available(&bus).await)
                    || (!system.has_shell() && system::System::shell_ready(&bus).await)
                {
                    anyhow::bail!("the screen-sharing portal or the shell started after link-session; restarting to use it");
                }
            }
            () = &mut replaced => anyhow::bail!("an upgrade replaced andromeda-link-session; exiting to run the new one"),
            Some(signal) = remote_input.next() => {
                on_remote_inputs(&signal, &mut remote_input, &mut input, &mut held, |dx, dy| screen_target.point(dx, dy))?;
            }
            Some(signal) = remote_touch.next() => on_remote_touch(&signal, &mut touchpad),
            Some(signal) = input_over.next() => {
                let Ok(args) = signal.args() else { continue };
                let point = |dx, dy| screen_target.point(dx, dy);
                input_ended(Some(args.id), &mut remote_input, &mut input, &mut held, point)?;
                touch_ended(Some(args.id), &mut remote_touch, &mut touchpad);
            }
            result = pump_input(&mut input) => result.context("the input backend stopped")?,
            Some(signal) = remote_requested.next() => {
                let (true, Ok(args)) = (screen, signal.args()) else { continue };
                let source = u32::try_from(args.source).ok();
                drop(screen_requests.send(screen::Request::Show { device: args.device_id.to_owned(), source }));
            }
            Some(signal) = remote_stopped.next() => {
                let Ok(args) = signal.args() else { continue };
                drop(screen_requests.send(screen::Request::Stop { device: args.device_id.to_owned() }));
            }
            Some(signal) = system_commands.next() => {
                let Ok(args) = signal.args() else { continue };
                let result = system_command(volume.as_ref(), &mut system, args.command, args.value).await;
                if let Err(error) = &result {
                    log::warn!("{} {}: {error}", args.command, args.value);
                }
                link.system_result(args.device_id, args.serial, result.err().as_deref()).await;
                // Without a watcher, nothing else tells the phone its command took.
                report_status(&link, volume.as_ref(), &system).await;
            }
            result = volume_changed(&mut volume) => match result {
                Ok(()) => report_status(&link, volume.as_ref(), &system).await,
                Err(error) => log::warn!("watching the volume: {error:#}"),
            },
            () = system.changed() => report_status(&link, volume.as_ref(), &system).await,
            Some(message) = lock_changed.next() => notifications.set_locked(message.body().deserialize().ok(), None).await,
            Some(change) = show_locked_changed.next() => notifications.set_locked(None, change.get().await.ok()).await,
            Some(change) = access_off.next() => notifications.set_access_off(change.get().await.unwrap_or_default()).await,
            Some(change) = keep_awake.next() => awake.set(change.get().await.unwrap_or(false)).await,
            Some(server) = awake_server.next() => awake.server_changed(server.as_ref()).await,
            Some(signal) = mic_requests.next() => {
                if let (Some(mics), Ok(args)) = (mics.as_mut(), signal.args()) {
                    mics.start(link.clone(), args.device_id.to_owned());
                }
            }
            Some(signal) = camera_requests.next() => {
                if let (Some(cameras), Ok(args)) = (cameras.as_mut(), signal.args()) {
                    cameras.start(link.clone(), args.device_id.to_owned(), args.front);
                }
            }
            Some(signal) = sound_requests.next() => {
                if let (Some(sounds), Ok(args)) = (sounds.as_mut(), signal.args()) {
                    sounds.start(link.clone(), args.device_id.to_owned());
                }
            }
            Some(_) = device_info.next() => {
                if let Some(speakers) = speakers.as_mut() {
                    speakers.refresh().await;
                }
            }
            // A restarted daemon starts with no capabilities, no status and no phone's input; a stopped one keeps
            // nothing awake.
            Some(owner) = daemon_owner.next() => {
                let point = |dx, dy| screen_target.point(dx, dy);
                input_ended(None, &mut remote_input, &mut input, &mut held, point)?;
                touch_ended(None, &mut remote_touch, &mut touchpad);
                match owner {
                    Some(_) => report(&link, &can, volume.as_ref(), &system).await,
                    None => awake.set(false).await,
                }
            }
            _ = terminate.recv() => return Ok(()),
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
    }
}

/// Resolves when a package upgrade replaced this program's file, so the service manager restarts it into the new one.
#[cfg(target_os = "linux")]
async fn replaced() {
    use rustix::fs::inotify;
    let deleted =
        || std::fs::read_link("/proc/self/exe").is_ok_and(|exe| exe.to_string_lossy().ends_with(" (deleted)"));
    // Replacing or removing the file lowers its link count, which inotify reports as ATTRIB.
    let watch = || -> std::io::Result<_> {
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)?;
        inotify::add_watch(&fd, std::fs::read_link("/proc/self/exe")?, inotify::WatchFlags::ATTRIB)?;
        // Sound for OwnedFd, whose descriptor never changes; `register` would need unsafe, which the workspace forbids.
        #[allow(deprecated)]
        tokio::io::unix::AsyncFd::new(fd)
    };
    let fd = match watch() {
        Ok(fd) => fd,
        Err(error) => {
            log::warn!("cannot watch the program file for upgrades: {error}");
            return std::future::pending().await;
        }
    };
    let mut buf = [0u8; 1024];
    loop {
        if deleted() {
            return;
        }
        let Ok(mut ready) = fd.readable().await else {
            return std::future::pending().await;
        };
        while rustix::io::read(fd.get_ref(), &mut buf).is_ok() {}
        ready.clear_ready();
    }
}
