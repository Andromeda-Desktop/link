//! Input through libei, on the socket a `RemoteDesktop` portal session gives (GNOME, KDE).

use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use anyhow::Context as _;
use futures_util::StreamExt;
use reis::event::{Device, DeviceCapability, EiEvent, Region};
use reis::{ei, tokio::EiConvertEventStream};
use xkbcommon::xkb;

use super::{Action, keysym};

/// The EIS server's keymap, to find the key and level that type a keysym.
struct Keymap {
    keymap: xkb::Keymap,
    shift: Option<u32>,
}

impl Keymap {
    fn load(fd: &OwnedFd) -> anyhow::Result<Self> {
        let mut text = String::new();
        std::fs::File::from(fd.try_clone()?).read_to_string(&mut text)?;
        let text = text.trim_end_matches('\0').to_owned();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
                .context("the EIS keymap does not compile")?;
        let mut found = Self { keymap, shift: None };
        found.shift = found.find(xkb::Keysym::Shift_L.raw()).map(|(code, _)| code);
        Ok(found)
    }

    /// The xkb keycode and level, 0 or 1, that type `keysym` in the first layout.
    fn find(&self, keysym: u32) -> Option<(u32, u32)> {
        let (min, max) = (self.keymap.min_keycode().raw(), self.keymap.max_keycode().raw());
        (0..=1).find_map(|level| {
            (min..=max)
                .find(|code| {
                    self.keymap
                        .key_get_syms_by_level(xkb::Keycode::new(*code), 0, level)
                        .iter()
                        .any(|sym| sym.raw() == keysym)
                })
                .map(|code| (code, level))
        })
    }
}

pub struct Ei {
    connection: reis::event::Connection,
    events: EiConvertEventStream,
    /// Devices the server resumed, so events may be sent on them.
    devices: Vec<Device>,
    keymap: Option<Keymap>,
    sequence: u32,
}

impl Ei {
    pub async fn connect(socket: OwnedFd) -> anyhow::Result<Self> {
        let context = ei::Context::new(UnixStream::from(socket))?;
        let (connection, events) =
            context.handshake_tokio("andromeda-link-session", ei::handshake::ContextType::Sender).await?;
        Ok(Self { connection, events, devices: Vec::new(), keymap: None, sequence: 0 })
    }

    /// Handles the server's next event: seats to bind, devices to emulate on.
    pub async fn pump(&mut self) -> anyhow::Result<()> {
        let event = self.events.next().await.context("the EIS server closed the connection")??;
        match event {
            EiEvent::SeatAdded(added) => {
                // The screen view points absolutely; the trackpad moves relatively.
                let wanted = DeviceCapability::Pointer
                    | DeviceCapability::PointerAbsolute
                    | DeviceCapability::Keyboard
                    | DeviceCapability::Button
                    | DeviceCapability::Scroll
                    | DeviceCapability::Text;
                added.seat.bind_capabilities(wanted);
            }
            EiEvent::DeviceAdded(added) => {
                if let Some(keymap) = added.device.keymap() {
                    match Keymap::load(&keymap.fd) {
                        Ok(keymap) => self.keymap = Some(keymap),
                        Err(error) => log::warn!("{error:#}"),
                    }
                }
            }
            EiEvent::DeviceResumed(resumed) => {
                resumed.device.device().start_emulating(resumed.serial, self.sequence);
                self.sequence = self.sequence.wrapping_add(1);
                self.devices.push(resumed.device);
            }
            EiEvent::DevicePaused(paused) => self.devices.retain(|device| *device != paused.device),
            EiEvent::DeviceRemoved(removed) => self.devices.retain(|device| *device != removed.device),
            EiEvent::Disconnected(disconnected) => {
                anyhow::bail!("the EIS server disconnected: {:?}", disconnected.reason)
            }
            _ => {}
        }
        self.connection.flush()?;
        Ok(())
    }

    pub fn flush(&mut self) -> anyhow::Result<()> {
        self.connection.flush()?;
        Ok(())
    }

    pub fn queue(&mut self, action: Action) {
        match action {
            Action::Move(dx, dy) => {
                #[expect(clippy::cast_possible_truncation, reason = "libei takes f32 pixels")]
                self.on::<ei::Pointer>(|pointer| pointer.motion_relative(dx as f32, dy as f32));
            }
            Action::Point(point) => {
                let regions = self
                    .devices
                    .iter()
                    .filter(|device| device.interface::<ei::PointerAbsolute>().is_some())
                    .flat_map(Device::regions);
                let (x, y) = place(&point, regions);
                #[expect(clippy::cast_possible_truncation, reason = "libei takes f32 pixels")]
                self.on::<ei::PointerAbsolute>(|pointer| pointer.motion_absolute(x as f32, y as f32));
            }
            Action::Scroll(dx, dy) => {
                #[expect(clippy::cast_possible_truncation, reason = "libei takes f32 pixels")]
                self.on::<ei::Scroll>(|scroll| scroll.scroll(dx as f32, dy as f32));
            }
            Action::Button { code, pressed } => self.button(code, pressed),
            Action::Click(code) => {
                self.button(code, true);
                self.button(code, false);
            }
            Action::Key(keysym) => self.key(keysym),
            // ei_text types any character; keys type only what the server's keymap has.
            Action::Text(text) if self.has::<ei::Text>() => self.on::<ei::Text>(|sender| sender.utf8(&text)),
            Action::Text(text) => {
                for keysym in text.chars().filter_map(keysym) {
                    self.key(keysym);
                }
            }
            Action::Shortcut(modifiers, keysym) => {
                let codes: Vec<u32> = modifiers
                    .iter()
                    .filter_map(|modifier| self.keymap.as_ref().and_then(|keymap| keymap.find(modifier.keysym())))
                    .map(|(code, _)| code)
                    .collect();
                self.on::<ei::Keyboard>(|keyboard| {
                    for code in &codes {
                        keyboard.key(code - 8, ei::keyboard::KeyState::Press);
                    }
                });
                self.key(keysym);
                self.on::<ei::Keyboard>(|keyboard| {
                    for code in codes.iter().rev() {
                        keyboard.key(code - 8, ei::keyboard::KeyState::Released);
                    }
                });
            }
        }
    }

    fn button(&self, code: u32, pressed: bool) {
        let state = if pressed { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
        self.on::<ei::Button>(|button| button.button(code, state));
    }

    fn key(&self, keysym: u32) {
        let Some((code, level)) = self.keymap.as_ref().and_then(|keymap| keymap.find(keysym)) else {
            log::warn!("keysym 0x{keysym:x} is not in the session's keymap, and its EIS server has no ei_text");
            return;
        };
        let shift = self.keymap.as_ref().and_then(|keymap| keymap.shift).filter(|_| level == 1);
        // libei's key codes are evdev codes, xkb's minus 8.
        self.on::<ei::Keyboard>(|keyboard| {
            if let Some(shift) = shift {
                keyboard.key(shift - 8, ei::keyboard::KeyState::Press);
            }
            keyboard.key(code - 8, ei::keyboard::KeyState::Press);
            keyboard.key(code - 8, ei::keyboard::KeyState::Released);
            if let Some(shift) = shift {
                keyboard.key(shift - 8, ei::keyboard::KeyState::Released);
            }
        });
    }

    fn has<T: ei::Interface>(&self) -> bool {
        self.devices.iter().any(|device| device.interface::<T>().is_some())
    }

    /// Sends `emit` on the first resumed device with interface `T`, then ends the frame.
    fn on<T: ei::Interface>(&self, emit: impl FnOnce(&T)) {
        let Some((device, interface)) =
            self.devices.iter().find_map(|device| device.interface::<T>().map(|interface| (device, interface)))
        else {
            log::debug!("no resumed EIS device has {}", T::NAME);
            return;
        };
        emit(&interface);
        device.device().frame(self.connection.serial(), monotonic_micros());
    }
}

/// Where `point` lands in absolute pointer coordinates. The region whose `mapping_id` names the shown output wins:
/// a server may use another space than the portal's layout (Andromeda uses Xwayland's, which starts at 0).
fn place<'a>(point: &super::Point, mut regions: impl Iterator<Item = &'a Region>) -> (f64, f64) {
    let region =
        point.output.as_deref().and_then(|output| regions.find(|region| region.mapping_id.as_deref() == Some(output)));
    let (x, y, width, height) = region.map_or_else(
        || {
            let (x, y, width, height) = point.rect;
            (f64::from(x), f64::from(y), f64::from(width), f64::from(height))
        },
        |region| (f64::from(region.x), f64::from(region.y), f64::from(region.width), f64::from(region.height)),
    );
    (x + point.x * width, y + point.y * height)
}

/// `CLOCK_MONOTONIC` in microseconds, the clock libei's frame timestamps use.
fn monotonic_micros() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec).unwrap_or(0) * 1_000_000 + u64::try_from(now.tv_nsec).unwrap_or(0) / 1000
}

#[cfg(test)]
mod tests {
    use reis::event::Region;

    use super::{super::Point, place};

    fn region(name: &str, x: u32, width: u32, height: u32) -> Region {
        Region { x, y: 0, width, height, scale: 1.0, mapping_id: Some(name.to_owned()) }
    }

    fn point(output: &str, rect: (i32, i32, i32, i32), x: f64, y: f64) -> Point {
        Point { output: Some(output.to_owned()), rect, x, y }
    }

    #[test]
    fn a_point_lands_in_the_region_of_its_output_not_at_its_layout_position() {
        // The layout starts at x 1920, and the server's regions start at 0.
        let regions = [region("DP-2", 0, 2560, 1440), region("eDP-1", 2560, 1920, 1080)];
        let on_monitor = point("DP-2", (1920, 0, 2560, 1440), 0.5, 0.5);
        assert_eq!(place(&on_monitor, regions.iter()), (1280.0, 720.0));
        let on_panel = point("eDP-1", (4480, 0, 1920, 1080), 0.5, 0.5);
        assert_eq!(place(&on_panel, regions.iter()), (3520.0, 540.0));
        let unnamed = point("HDMI-A-1", (100, 0, 1000, 500), 0.5, 0.5);
        assert_eq!(place(&unnamed, regions.iter()), (600.0, 250.0));
    }
}
