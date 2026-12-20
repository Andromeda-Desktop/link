//! The Mac's state for phones and the commands they send. Public APIs give the battery (`IOKit` power sources), locked
//! (`CGSession`), idle (`CGEventSource`), sleep and display sleep (`pmset`). Lock presses the Lock Screen shortcut,
//! which needs the Accessibility permission. The built-in display's brightness has no public API; it goes through
//! the private `DisplayServices` framework, loaded at run time, so a macOS without it only loses brightness. Focus
//! and the power mode have neither, so they stay out.

#![allow(unsafe_code, reason = "FFI to macOS frameworks")]
#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::unused_self,
    reason = "the Linux backend's interface, whose calls wait"
)]

use std::time::Duration;

use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType, CGSessionCopyCurrentDictionary};
use objc2_io_kit::{IOPSCopyPowerSourcesInfo, IOPSCopyPowerSourcesList, IOPSGetPowerSourceDescription};

/// `IOKit` and `CGSession` send changes only to a run loop, so the battery, locked and idle are read this often.
const READ_EVERY: Duration = Duration::from_secs(2);

/// No input for this long makes the Mac idle.
const IDLE_AFTER_SECONDS: f64 = 300.0;

/// The fields of `desktop-status` after volume and mute; `None` for what this desktop cannot tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub battery: Option<(u8, bool)>,
    pub brightness: Option<u8>,
    pub locked: Option<bool>,
    pub idle: Option<bool>,
    pub dnd: Option<bool>,
    pub profile: Option<String>,
    pub screen_off: Option<bool>,
}

/// What [`System::changed`] compares: battery, locked, idle, brightness.
type Seen = (Option<(u8, bool)>, bool, bool, Option<u8>);

pub struct System {
    seen: Seen,
    tick: tokio::time::Interval,
}

impl System {
    pub fn connect() -> Self {
        let mut tick = tokio::time::interval(READ_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self { seen: seen(), tick }
    }

    /// What phones can ask of this desktop, as `SetSessionCapabilities` lists it.
    pub fn capabilities(&self) -> Vec<&'static str> {
        let mut can = vec!["suspend", "screen-off"];
        if crate::input::mac::trusted() {
            can.push("lock");
        }
        if self.seen.3.is_some() {
            can.push("brightness");
        }
        can
    }

    pub async fn read(&self) -> State {
        let (battery, locked, idle, brightness) = self.seen;
        State { battery, brightness, locked: Some(locked), idle: Some(idle), ..State::default() }
    }

    /// Waits for a change to the battery, locked, idle or brightness.
    pub async fn changed(&mut self) {
        loop {
            self.tick.tick().await;
            let now = seen();
            if now != self.seen {
                self.seen = now;
                return;
            }
        }
    }

    /// Carries out a phone's command other than volume and mute; the error is for the user.
    pub async fn run(&mut self, command: &str, value: u32) -> Result<(), String> {
        match command {
            "set-brightness" => {
                display::set_brightness(u8::try_from(value.min(100)).unwrap_or(100))?;
                self.seen.3 = display::brightness();
                Ok(())
            }
            "suspend" => pmset("sleepnow", "Sleeping").await,
            "screen-off" => pmset("displaysleepnow", "Screen off").await,
            "lock" => crate::input::mac::lock_screen().map_err(|error| format!("Lock failed: {error:#}")),
            other => Err(format!("{other} is not a command this Mac takes")),
        }
    }
}

async fn pmset(argument: &str, what: &str) -> Result<(), String> {
    let output = tokio::process::Command::new("/usr/bin/pmset")
        .arg(argument)
        .output()
        .await
        .map_err(|error| format!("{what} failed: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed: {}", String::from_utf8_lossy(&output.stderr).trim()))
    }
}

fn seen() -> Seen {
    (battery(), locked(), idle(), display::brightness())
}

/// The built-in display's brightness through `DisplayServices`, as the brightness keys set it.
mod display {
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::OnceLock;

    use objc2_core_graphics::{CGDirectDisplayID, CGDisplayIsBuiltin, CGGetOnlineDisplayList};

    const FRAMEWORK: &std::ffi::CStr = c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices";
    const RTLD_LAZY: c_int = 1;

    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type Get = unsafe extern "C" fn(CGDirectDisplayID, *mut f32) -> c_int;
    type Set = unsafe extern "C" fn(CGDirectDisplayID, f32) -> c_int;

    struct Api {
        get: Get,
        set: Set,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: a system framework path and symbol names, all NUL-terminated; the handle is never closed.
            unsafe {
                let handle = dlopen(FRAMEWORK.as_ptr(), RTLD_LAZY);
                if handle.is_null() {
                    return None;
                }
                let get = dlsym(handle, c"DisplayServicesGetBrightness".as_ptr());
                let set = dlsym(handle, c"DisplayServicesSetBrightness".as_ptr());
                if get.is_null() || set.is_null() {
                    return None;
                }
                Some(Api {
                    get: std::mem::transmute::<*mut c_void, Get>(get),
                    set: std::mem::transmute::<*mut c_void, Set>(set),
                })
            }
        })
        .as_ref()
    }

    /// The built-in panel; an external display's brightness lives in the display itself (DDC), out of reach here.
    fn builtin() -> Option<CGDirectDisplayID> {
        const MAX: u32 = 16;
        let mut displays = [0 as CGDirectDisplayID; MAX as usize];
        let mut count = 0u32;
        // SAFETY: the buffer holds `MAX` ids and `count` receives how many were written.
        let error = unsafe { CGGetOnlineDisplayList(MAX, displays.as_mut_ptr(), &raw mut count) };
        if error.0 != 0 {
            return None;
        }
        displays.into_iter().take(count as usize).find(|&display| CGDisplayIsBuiltin(display))
    }

    /// The built-in display's brightness in percent; None without one or without the framework.
    pub fn brightness() -> Option<u8> {
        let (api, display) = (api()?, builtin()?);
        let mut level = 0f32;
        // SAFETY: `get` is DisplayServicesGetBrightness, which writes one float.
        if unsafe { (api.get)(display, &raw mut level) } != 0 {
            return None;
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0 to 100 first")]
        Some((level.clamp(0.0, 1.0) * 100.0).round() as u8)
    }

    pub fn set_brightness(percent: u8) -> Result<(), String> {
        let (Some(api), Some(display)) = (api(), builtin()) else {
            return Err("No built-in display on this Mac".to_owned());
        };
        // SAFETY: `set` is DisplayServicesSetBrightness, which takes a level from 0 to 1.
        match unsafe { (api.set)(display, f32::from(percent.min(100)) / 100.0) } {
            0 => Ok(()),
            error => Err(format!("Brightness failed: error {error}")),
        }
    }
}

/// Whether the login window covers the session.
fn locked() -> bool {
    let Some(session) = CGSessionCopyCurrentDictionary() else { return false };
    // SAFETY: the session dictionary maps string keys to CF values.
    let session = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(session) };
    session
        .get(&CFString::from_static_str("CGSSessionScreenIsLocked"))
        .is_some_and(|value| value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool))
}

fn idle() -> bool {
    // kCGAnyInputEventType.
    let any_input = CGEventType(u32::MAX);
    CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::CombinedSessionState, any_input)
        >= IDLE_AFTER_SECONDS
}

/// The internal battery's (percent, charging or full), from `IOKit`'s power sources.
fn battery() -> Option<(u8, bool)> {
    let info = IOPSCopyPowerSourcesInfo()?;
    // SAFETY: `info` is the blob the list reads.
    let list = unsafe { IOPSCopyPowerSourcesList(Some(&info)) }?;
    // SAFETY: the list holds power source handles, which are CF types.
    let list = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(list) };
    (0..list.len()).find_map(|index| {
        let source = list.get(index)?;
        // SAFETY: `source` comes from `info`'s list.
        let description = unsafe { IOPSGetPowerSourceDescription(Some(&info), Some(&source)) }?;
        // SAFETY: a power source's description maps string keys to CF values.
        let description = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(description) };
        let value = |key: &'static str| description.get(&CFString::from_static_str(key));
        let flag =
            |key| value(key).is_some_and(|value| value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool));
        let number = |key| value(key)?.downcast_ref::<CFNumber>()?.as_i64();
        if value("Type")?.downcast_ref::<CFString>()?.to_string() != "InternalBattery" {
            return None;
        }
        let (current, max) = (number("Current Capacity")?, number("Max Capacity")?.max(1));
        let percent = u8::try_from((current * 100 / max).clamp(0, 100)).ok()?;
        Some((percent, flag("Is Charging") || flag("Is Charged")))
    })
}
