//! The phone's fingers on their way to a touchpad of the system. `/dev/uinput` makes any input device, a keyboard too,
//! so no user program may open it: the root service `andromeda-link-touchpad` holds it, makes one touchpad for each
//! connection and takes nothing but the fingers that are down. What it reads here is from any program of the person at
//! the screen.
#![cfg(target_os = "linux")]

pub mod device;

/// Where the service listens (andromeda-link-touchpad.socket).
pub const SOCKET: &str = "/run/andromeda-link-touchpad.sock";
/// Fingers in a frame: link-proto's `MAX_TOUCH_CONTACTS`.
pub const SLOTS: usize = 5;
/// The only byte the service sends, once: the touchpad is there.
pub const READY: u8 = 1;
/// The id, x and y of one finger.
const CONTACT_BYTES: usize = 9;

/// Every finger that is down now, as (id, x, y) in 1/100 mm.
pub type Contacts = Vec<(u8, u32, u32)>;

/// A frame on the wire: the number of fingers, then each one.
pub fn encode(contacts: &[(u8, u32, u32)]) -> Vec<u8> {
    let contacts = &contacts[..contacts.len().min(SLOTS)];
    let mut out = Vec::with_capacity(1 + contacts.len() * CONTACT_BYTES);
    out.push(u8::try_from(contacts.len()).unwrap_or(0));
    for &(id, x, y) in contacts {
        out.push(id);
        out.extend(x.to_le_bytes());
        out.extend(y.to_le_bytes());
    }
    out
}

/// The next frame, or None when the other side has gone. A count past [`SLOTS`] is an error: nothing after it can be
/// read as a frame.
pub fn read(from: &mut impl std::io::Read) -> std::io::Result<Option<Contacts>> {
    let mut count = [0_u8];
    if from.read(&mut count)? == 0 {
        return Ok(None);
    }
    let count = usize::from(count[0]);
    if count > SLOTS {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too many fingers"));
    }
    let mut bytes = [0_u8; SLOTS * CONTACT_BYTES];
    from.read_exact(&mut bytes[..count * CONTACT_BYTES])?;
    let number = |at: &[u8]| at.try_into().map_or(0, u32::from_le_bytes);
    Ok(Some(
        bytes[..count * CONTACT_BYTES]
            .as_chunks::<CONTACT_BYTES>()
            .0
            .iter()
            .map(|one| (one[0], number(&one[1..5]), number(&one[5..9])))
            .collect(),
    ))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failed step fails the test")]
mod tests {
    use super::{SLOTS, encode, read};

    #[test]
    fn a_frame_comes_back_as_it_went() {
        let two = [(3, 100, 200), (7, u32::MAX, 0)];
        let mut wire = encode(&two);
        wire.extend(encode(&[]));
        let mut from = wire.as_slice();
        assert_eq!(read(&mut from).unwrap(), Some(two.to_vec()));
        assert_eq!(read(&mut from).unwrap(), Some(vec![]));
        assert_eq!(read(&mut from).unwrap(), None);
        assert_eq!(encode(&[(1, 2, 3); 9]).len(), encode(&[(1, 2, 3); SLOTS]).len());
    }

    #[test]
    fn a_frame_that_is_none_ends_the_connection() {
        assert!(read(&mut [6_u8, 0, 0].as_slice()).is_err());
        assert!(read(&mut [2_u8, 0, 0].as_slice()).is_err());
    }
}
