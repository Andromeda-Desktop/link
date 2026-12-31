//! One connection of andromeda-link-touchpad.socket: a touchpad while it lasts, fed only by the person at the screen.

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::os::fd::AsFd;

    let stdin = std::io::stdin();
    let asks = rustix::net::sockopt::socket_peercred(stdin.as_fd())?.uid.as_raw();
    if !at_the_screen(asks) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "not the person at the screen"));
    }
    let mut pad = link_touchpad::device::Touchpad::open()?;
    rustix::io::write(&stdin, &[link_touchpad::READY])?; // the socket is stdin; stdout goes to the journal
    let mut from = stdin.lock();
    while let Some(contacts) = link_touchpad::read(&mut from)? {
        // After "Switch user" the device would otherwise move the pointer of whoever is in front.
        let allowed = at_the_screen(asks);
        pad.touch(if allowed { &contacts } else { &[] })?;
    }
    Ok(())
}

/// Whether `uid` has the session in front on seat0, by logind's own record (what `sd_seat_get_active` reads).
#[cfg(target_os = "linux")]
fn at_the_screen(uid: u32) -> bool {
    std::fs::read_to_string("/run/systemd/seats/seat0").is_ok_and(|seat| active_uid(&seat) == Some(uid))
}

#[cfg(target_os = "linux")]
fn active_uid(seat: &str) -> Option<u32> {
    seat.lines().find_map(|line| line.strip_prefix("ACTIVE_UID=")?.parse().ok())
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn the_person_at_the_screen_is_the_one_logind_names() {
        assert_eq!(super::active_uid("IS_SEAT0=1\nACTIVE=c2\nACTIVE_UID=1000\nSESSIONS=c1 c2\n"), Some(1000));
        assert_eq!(super::active_uid("IS_SEAT0=1\nSESSIONS=\n"), None);
    }
}
