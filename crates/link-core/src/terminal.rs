//! The phone's side of Andromeda Terminal: the desktop's `term-stream` carries andromeda-ptyd holder frames, and
//! [`Viewer`] turns them into events, keeping each viewed session's screen so an app draws whole screens.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use crate::wire::RecvStream;
use andromeda_ptyd_proto::frame::Screen;
use andromeda_ptyd_proto::proto::{ClientMsg, DecodeError, HolderMsg, VERSION, split_frame};

/// ptyd has viewers (`View`, `Frame`) from protocol 3; its `MIN_VERSION` is the floor for windows, not for viewers.
const VIEWER_VERSION: u32 = 3;

/// A desktop's `term-stream` as a transfer event carries it: whoever handles the event takes it once.
#[derive(Clone)]
pub struct TermStream(Arc<StdMutex<Option<RecvStream>>>);

impl TermStream {
    pub(crate) fn new(recv: RecvStream) -> Self {
        Self(Arc::new(StdMutex::new(Some(recv))))
    }

    pub fn take(&self) -> Option<RecvStream> {
        self.0.lock().ok()?.take()
    }
}

impl std::fmt::Debug for TermStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TermStream")
    }
}

impl PartialEq for TermStream {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for TermStream {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// ptyd speaks `version` with this phone; the phone may now send `Watch`, `View` and `SpawnView`.
    Ready { version: u32 },
    /// ptyd speaks only `min..=version`; this phone needs `phone` (viewers from protocol 3, at most its own).
    Mismatch { version: u32, min: u32, phone: u32 },
    /// Session `id`'s whole screen after a frame; its ack is in the same [`Output`].
    Screen { id: u64, screen: Screen },
    /// Any other holder message a viewer gets.
    Holder(HolderMsg),
}

#[derive(Debug, Default, PartialEq)]
pub struct Output {
    pub events: Vec<Event>,
    /// Frames for `term-up`, in order.
    pub send: Vec<ClientMsg>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ViewerError {
    #[error("ptyd frame: {0:?}")]
    Decode(DecodeError),
    #[error("frame {seq} of session {id} needs base {base}, the screen is at {applied}")]
    Base { id: u64, seq: u64, base: u64, applied: u64 },
}

struct Applied {
    screen: Screen,
    seq: u64,
}

/// One `term-stream`'s state. Sans I/O: feed it the stream's bytes, send what it returns.
#[derive(Default)]
pub struct Viewer {
    buf: Vec<u8>,
    version: Option<u32>,
    screens: HashMap<u64, Applied>,
}

impl Viewer {
    /// Takes the next bytes of the stream. An error ends the stream: the desktop sent what ptyd never sends.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Output, ViewerError> {
        self.buf.extend_from_slice(bytes);
        let mut out = Output::default();
        let mut used = 0;
        while let Some((tag, payload, len)) = split_frame(&self.buf[used..]).map_err(ViewerError::Decode)? {
            let message =
                HolderMsg::decode_for(tag, payload, self.version.unwrap_or(VERSION)).map_err(ViewerError::Decode)?;
            used += len;
            self.on_message(message, &mut out)?;
        }
        self.buf.drain(..used);
        Ok(out)
    }

    fn on_message(&mut self, message: HolderMsg, out: &mut Output) -> Result<(), ViewerError> {
        match message {
            HolderMsg::Version { version, min } => {
                let common = version.min(VERSION);
                if common < min.max(VIEWER_VERSION) {
                    out.events.push(Event::Mismatch { version, min, phone: VERSION });
                } else {
                    self.version = Some(common);
                    out.events.push(Event::Ready { version: common });
                }
            }
            HolderMsg::Frame { id, frame } => {
                let applied = self.screens.entry(id).or_insert_with(|| Applied { screen: Screen::default(), seq: 0 });
                if !applied.screen.apply(&frame, applied.seq) {
                    return Err(ViewerError::Base { id, seq: frame.seq, base: frame.base, applied: applied.seq });
                }
                applied.seq = frame.seq;
                out.events.push(Event::Screen { id, screen: applied.screen.clone() });
                out.send.push(ClientMsg::FrameAck { id, seq: frame.seq });
            }
            HolderMsg::Viewing { id, .. } => {
                self.screens.insert(id, Applied { screen: Screen::default(), seq: 0 });
                out.events.push(Event::Holder(message));
            }
            HolderMsg::ViewFailed { id } | HolderMsg::Exited { id, .. } => {
                self.screens.remove(&id);
                out.events.push(Event::Holder(message));
            }
            other => out.events.push(Event::Holder(other)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use andromeda_ptyd_proto::frame::{Cursor, Frame, Line, Run, RunKind, Semantic, Style};
    use andromeda_ptyd_proto::proto::{SizeOwner, WinSize};

    fn screen(rows: &[&str]) -> Screen {
        let lines = rows
            .iter()
            .map(|text| Line {
                runs: vec![Run {
                    style: Style::default(),
                    kind: RunKind::Narrow,
                    semantic: Semantic::Output,
                    text: (*text).to_owned(),
                }],
                ..Line::default()
            })
            .collect();
        Screen {
            cols: 10,
            rows: rows.len().try_into().unwrap_or(u16::MAX),
            cursor: Cursor::default(),
            title: "t".into(),
            alt: false,
            lines,
        }
    }

    fn frame(id: u64, frame: Frame) -> Vec<u8> {
        HolderMsg::Frame { id, frame }.encode()
    }

    #[test]
    fn frames_build_the_screen_and_each_is_acked() -> Result<(), ViewerError> {
        let mut viewer = Viewer::default();
        let size = WinSize { cols: 10, rows: 2, xpixel: 0, ypixel: 0 };
        let mut bytes = HolderMsg::Version { version: VERSION, min: 2 }.encode();
        bytes.extend(HolderMsg::Viewing { id: 4, size, owner: SizeOwner::Window }.encode());
        let first = screen(&["a", "b"]);
        let second = screen(&["a", "c"]);
        bytes.extend(frame(4, first.diff(None, 1)));
        let diff = second.diff(Some((1, &first)), 2);
        assert_eq!(diff.lines.len(), 1);
        bytes.extend(frame(4, diff));
        // Split mid-frame: the viewer waits for the rest.
        let (head, tail) = bytes.split_at(bytes.len() - 3);
        let mut out = viewer.push(head)?;
        let rest = viewer.push(tail)?;
        out.events.extend(rest.events);
        out.send.extend(rest.send);
        assert_eq!(out.events[0], Event::Ready { version: VERSION });
        assert_eq!(out.events[2], Event::Screen { id: 4, screen: first });
        assert_eq!(out.events[3], Event::Screen { id: 4, screen: second });
        assert_eq!(out.send, vec![ClientMsg::FrameAck { id: 4, seq: 1 }, ClientMsg::FrameAck { id: 4, seq: 2 }]);
        Ok(())
    }

    #[test]
    fn a_frame_on_a_base_the_viewer_never_applied_ends_the_stream() -> Result<(), ViewerError> {
        let mut viewer = Viewer::default();
        let first = screen(&["a"]);
        viewer.push(&frame(1, first.diff(None, 1)))?;
        let stale = screen(&["b"]).diff(Some((7, &first)), 8);
        assert_eq!(viewer.push(&frame(1, stale)), Err(ViewerError::Base { id: 1, seq: 8, base: 7, applied: 1 }));
        Ok(())
    }

    #[test]
    fn a_holder_without_viewers_is_a_mismatch() -> Result<(), ViewerError> {
        let mut viewer = Viewer::default();
        let out = viewer.push(&HolderMsg::Version { version: 2, min: 2 }.encode())?;
        assert_eq!(out.events, vec![Event::Mismatch { version: 2, min: 2, phone: VERSION }]);
        Ok(())
    }

    #[test]
    fn a_holder_outside_our_range_is_a_mismatch() -> Result<(), ViewerError> {
        let mut viewer = Viewer::default();
        let out = viewer.push(&HolderMsg::Version { version: VERSION + 5, min: VERSION + 1 }.encode())?;
        assert_eq!(out.events, vec![Event::Mismatch { version: VERSION + 5, min: VERSION + 1, phone: VERSION }]);
        Ok(())
    }
}
