//! The phone as a real touchpad: its raw finger contacts go to the root service that holds `/dev/uinput`
//! (andromeda-link-touchpad), which knows nothing but fingers.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub struct Touchpad {
    service: UnixStream,
    /// The phone whose fingers are down.
    phone: Option<String>,
}

impl Touchpad {
    /// Fails where the service is not installed, its socket is off, or it makes no touchpad: for a user who is not at
    /// the screen, or without `/dev/uinput`.
    pub fn open() -> std::io::Result<Self> {
        Self::with(UnixStream::connect(link_touchpad::SOCKET)?)
    }

    fn with(mut service: UnixStream) -> std::io::Result<Self> {
        // The kernel makes the device in some milliseconds; the first start loads its module too.
        service.set_read_timeout(Some(Duration::from_secs(2)))?;
        service.read_exact(&mut [0])?;
        // A frame is some fifty bytes: only a service that hangs fills the socket.
        service.set_write_timeout(Some(Duration::from_millis(200)))?;
        Ok(Self { service, phone: None })
    }

    pub fn touch(&mut self, phone: &str, contacts: &[(u8, u32, u32)]) -> std::io::Result<()> {
        self.phone = (!contacts.is_empty()).then(|| phone.to_owned());
        self.service.write_all(&link_touchpad::encode(contacts))
    }

    /// Lifts the fingers `phone` left down, or any phone's for None.
    pub fn lift(&mut self, phone: Option<&str>) -> std::io::Result<()> {
        match self.phone.take_if(|held_by| phone.is_none_or(|phone| held_by == phone)) {
            Some(_) => self.service.write_all(&link_touchpad::encode(&[])),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failed step fails the test")]
mod tests {
    use super::{Touchpad, UnixStream, Write};

    #[test]
    fn the_fingers_of_a_phone_that_goes_lift_and_another_phone_s_stay() {
        let (ours, mut service) = UnixStream::pair().unwrap();
        service.write_all(&[link_touchpad::READY]).unwrap();
        let mut pad = Touchpad::with(ours).unwrap();
        let mut next = || link_touchpad::read(&mut service).unwrap().unwrap();
        pad.touch("a", &[(1, 100, 200), (2, 300, 200)]).unwrap();
        assert_eq!(next().len(), 2);
        pad.lift(Some("b")).unwrap();
        pad.lift(Some("a")).unwrap();
        assert_eq!(next(), vec![], "one lift, for the phone that held the fingers");
        pad.lift(None).unwrap();
        pad.touch("b", &[(1, 100, 200)]).unwrap();
        assert_eq!(next().len(), 1, "nothing was left to lift");
        pad.lift(None).unwrap();
        assert_eq!(next(), vec![]);
    }

    #[test]
    fn a_service_that_ends_without_a_touchpad_is_none() {
        let (ours, service) = UnixStream::pair().unwrap();
        drop(service);
        assert!(Touchpad::with(ours).is_err());
    }
}
