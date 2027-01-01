//! The desktop side of browsing a phone: requests to it, paired with its answers by `req`. A listing follows the
//! phone's cursors to the end; a read gathers its `fs-data` frames; a write or delete takes one `fs-entries`.
//! At most [`MAX_IN_FLIGHT`] requests per phone are out at once; the rest wait their turn in order.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use link_core::browse::MAX_IN_FLIGHT;
use link_core::identity::DeviceId;
use link_core::proto::message::{
    FsDelete, FsEntry, FsList, FsRead, FsRefusal, FsStat, FsThumb, FsWrite, MAX_FS_READ, Message, PhotosPage,
    PhotosRecent, RecentPhoto, TextPartThumb,
};
use tokio::sync::oneshot;
use tokio::time::Instant;

/// A phone slower than this for one answer, or one page, fails the request.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
/// A delete in Photos may wait for the user to confirm Android's trash prompt on the phone.
const DELETE_TIMEOUT: Duration = Duration::from_secs(60);
/// Entries one listing gathers before it fails, so a hostile phone cannot grow it without bound.
const MAX_ENTRIES: usize = 16 * 1024;

pub enum Request {
    List {
        path: String,
    },
    Stat {
        path: String,
    },
    Read {
        path: String,
        offset: u64,
        len: u32,
    },
    Thumb {
        path: String,
        px: u16,
    },
    /// An MMS image part as a PNG; needs `feature:texts-mms`.
    TextPart {
        part: u64,
        px: u16,
    },
    Write {
        path: String,
        offset: u64,
        data: Vec<u8>,
    },
    Delete {
        path: String,
    },
    /// The newest photos, needing `feature:photos-recent` there; a page needs `feature:photos-page` too.
    Recent {
        count: u16,
        page: Option<PhotosPage>,
    },
    /// One entry of a listing, standing in for `Stat` with a phone from before it.
    Find {
        parent: String,
        name: String,
    },
}

impl Request {
    /// Whether it changes the phone's storage, which needs `feature:fs-write` there and the Files grant here.
    /// The path it is about, when it is about one.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::List { path }
            | Self::Stat { path }
            | Self::Read { path, .. }
            | Self::Thumb { path, .. }
            | Self::Write { path, .. }
            | Self::Delete { path } => Some(path),
            Self::TextPart { .. } | Self::Recent { .. } | Self::Find { .. } => None,
        }
    }

    pub fn writes(&self) -> bool {
        matches!(self, Self::Write { .. } | Self::Delete { .. })
    }

    /// Whether it moves file contents or pictures, which Bluetooth carries too slowly: photos and file reads.
    pub fn bulk(&self) -> bool {
        matches!(
            self,
            Self::Read { .. } | Self::Thumb { .. } | Self::TextPart { .. } | Self::Write { .. } | Self::Recent { .. }
        )
    }

    /// What a phone from before `fs-stat` understands: a stat lists the parent, a thumbnail has no stand-in.
    pub fn for_older_phone(self) -> Result<Self, Failure> {
        match self {
            Self::Stat { path } => {
                let (parent, name) = path.rsplit_once('/').ok_or(Failure::Refused(FsRefusal::NotFound))?;
                let parent = if parent.is_empty() { "/" } else { parent };
                Ok(Self::Find { parent: parent.to_owned(), name: name.to_owned() })
            }
            Self::Thumb { .. } | Self::Recent { .. } => Err(Failure::Refused(FsRefusal::NotFound)),
            other => Ok(other),
        }
    }
}

#[derive(Debug)]
pub enum Answer {
    Entries(Vec<FsEntry>),
    Data(Vec<u8>),
    /// The total comes with a paged answer only.
    Photos {
        photos: Vec<RecentPhoto>,
        total: Option<u32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Refused(FsRefusal),
    NotConnected,
    TimedOut,
    /// The phone answered against the protocol: a listing too long, a read longer than asked.
    Malformed,
}

/// Whether `message` answers a browse request.
pub fn is_answer(message: &Message) -> bool {
    matches!(message, Message::FsEntries(_) | Message::FsData(_) | Message::FsError(_) | Message::PhotosList(_))
}

pub type Reply = oneshot::Sender<Result<Answer, Failure>>;

enum Step {
    Next(FsList),
    Done,
    Fail(Failure),
    Wait,
}

struct Pending {
    device: DeviceId,
    path: String,
    /// The one entry a `Find` keeps.
    pick: Option<String>,
    gathered: Gathered,
    reply: Reply,
    /// The message that asks the phone for this request's current page, kept to ask again after `busy`.
    ask: Message,
    /// When the phone must have answered; `None` while the request waits its turn.
    deadline: Option<Instant>,
}

enum Gathered {
    Entries(Vec<FsEntry>),
    Data { data: Vec<u8>, want: usize },
    Photos { count: usize, photos: Vec<RecentPhoto>, total: Option<u32> },
}

/// A message the hub sends to `device` for request `req`; when the send fails it calls [`Browsing::fail`].
pub struct Outgoing {
    pub req: u64,
    pub device: DeviceId,
    pub message: Message,
}

#[derive(Default)]
pub struct Browsing {
    next: u64,
    pending: HashMap<u64, Pending>,
    /// Requests waiting for a free slot on their phone, oldest first.
    waiting: VecDeque<u64>,
    /// Messages to send, taken by [`Browsing::take_outgoing`].
    outgoing: Vec<Outgoing>,
}

impl Browsing {
    /// Registers `request`; its message joins the outgoing ones once its phone has a free slot.
    pub fn start(&mut self, device: DeviceId, request: Request, reply: Reply) {
        self.next += 1;
        let req = self.next;
        let mut pick = None;
        let (path, gathered, message) = match request {
            Request::List { path } => {
                let message = Message::FsList(FsList { req, path: path.clone(), cursor: None });
                (path, Gathered::Entries(Vec::new()), message)
            }
            Request::Stat { path } => {
                let message = Message::FsStat(FsStat { req, path: path.clone() });
                (path, Gathered::Entries(Vec::new()), message)
            }
            Request::Read { path, offset, len } => {
                let message = Message::FsRead(FsRead { req, path: path.clone(), offset, len });
                (path, Gathered::Data { data: Vec::new(), want: len as usize }, message)
            }
            Request::Find { parent, name } => {
                pick = Some(name);
                let message = Message::FsList(FsList { req, path: parent.clone(), cursor: None });
                (parent, Gathered::Entries(Vec::new()), message)
            }
            Request::Write { path, offset, data } => {
                let message = Message::FsWrite(FsWrite { req, path: path.clone(), offset, data });
                (path, Gathered::Entries(Vec::new()), message)
            }
            Request::Delete { path } => {
                let message = Message::FsDelete(FsDelete { req, path: path.clone() });
                (path, Gathered::Entries(Vec::new()), message)
            }
            Request::Recent { count, page } => {
                let message = Message::PhotosRecent(PhotosRecent { req, count, page });
                (
                    String::new(),
                    Gathered::Photos { count: usize::from(count), photos: Vec::new(), total: None },
                    message,
                )
            }
            Request::Thumb { path, px } => {
                let message = Message::FsThumb(FsThumb { req, path: path.clone(), px });
                (path, Gathered::Data { data: Vec::new(), want: MAX_FS_READ as usize }, message)
            }
            Request::TextPart { part, px } => {
                let message = Message::TextPartThumb(TextPartThumb { req, part, px });
                (String::new(), Gathered::Data { data: Vec::new(), want: MAX_FS_READ as usize }, message)
            }
        };
        self.pending.insert(req, Pending { device, path, pick, gathered, reply, ask: message, deadline: None });
        self.waiting.push_back(req);
        self.pump();
    }

    /// The messages to send now, in order.
    pub fn take_outgoing(&mut self) -> Vec<Outgoing> {
        std::mem::take(&mut self.outgoing)
    }

    pub fn fail(&mut self, req: u64, failure: Failure) {
        if let Some(pending) = self.pending.remove(&req) {
            self.waiting.retain(|waiting| *waiting != req);
            drop(pending.reply.send(Err(failure)));
        }
        self.pump();
    }

    fn in_flight(&self, device: &DeviceId) -> usize {
        self.pending.values().filter(|pending| pending.deadline.is_some() && pending.device == *device).count()
    }

    /// Sends each waiting request whose phone has a free slot.
    fn pump(&mut self) {
        let mut index = 0;
        while let Some(&req) = self.waiting.get(index) {
            let Some(device) = self.pending.get(&req).map(|pending| pending.device.clone()) else {
                self.waiting.remove(index);
                continue;
            };
            if self.in_flight(&device) >= MAX_IN_FLIGHT {
                index += 1;
                continue;
            }
            self.waiting.remove(index);
            if let Some(pending) = self.pending.get_mut(&req) {
                let wait = if matches!(pending.ask, Message::FsDelete(_)) { DELETE_TIMEOUT } else { ANSWER_TIMEOUT };
                pending.deadline = Some(Instant::now() + wait);
                self.outgoing.push(Outgoing { req, device, message: pending.ask.clone() });
            }
        }
    }

    /// Takes one answer from `from`; the next page of a listing, or a request that may go now, joins the outgoing ones.
    pub fn on_answer(&mut self, from: &DeviceId, answer: Message) {
        let req = match &answer {
            Message::FsEntries(page) => page.req,
            Message::FsData(data) => data.req,
            Message::PhotosList(list) => list.req,
            Message::FsError(error) => error.req,
            _ => return,
        };
        if !self.pending.get(&req).is_some_and(|pending| pending.device == *from && pending.deadline.is_some()) {
            return;
        }
        // The phone counts a request until it has cleaned up after it, so `busy` can follow a free slot: ask again
        // once another request of this phone is answered.
        let busy = matches!(&answer, Message::FsError(error) if error.reason == FsRefusal::Busy);
        let others = self.in_flight(from) > 1;
        let Some(pending) = self.pending.get_mut(&req) else { return };
        if busy && others {
            pending.deadline = None;
            self.waiting.push_front(req);
            return;
        }
        pending.deadline = Some(Instant::now() + ANSWER_TIMEOUT);
        let step = match (answer, &mut pending.gathered) {
            (Message::FsError(error), _) => Step::Fail(Failure::Refused(error.reason)),
            (Message::FsEntries(page), Gathered::Entries(entries)) => {
                entries.extend(page.entries);
                match page.next {
                    _ if entries.len() > MAX_ENTRIES => Step::Fail(Failure::Malformed),
                    Some(cursor) => Step::Next(FsList { req, path: pending.path.clone(), cursor: Some(cursor) }),
                    None => Step::Done,
                }
            }
            (Message::PhotosList(list), Gathered::Photos { photos, total, .. }) => {
                *photos = list.photos;
                *total = list.total;
                Step::Done
            }
            (Message::FsData(chunk), Gathered::Data { data, want }) => {
                data.extend_from_slice(&chunk.data);
                if data.len() > *want {
                    Step::Fail(Failure::Malformed)
                } else if chunk.last {
                    Step::Done
                } else {
                    Step::Wait
                }
            }
            _ => Step::Fail(Failure::Malformed),
        };
        match step {
            Step::Next(list) => {
                if let Some(pending) = self.pending.get_mut(&req) {
                    pending.ask = Message::FsList(list);
                    self.outgoing.push(Outgoing { req, device: from.clone(), message: pending.ask.clone() });
                }
            }
            Step::Done => self.finish(req),
            Step::Fail(failure) => self.fail(req, failure),
            Step::Wait => {}
        }
    }

    fn finish(&mut self, req: u64) {
        let Some(pending) = self.pending.remove(&req) else { return };
        let answer = match (pending.gathered, pending.pick) {
            (Gathered::Entries(entries), Some(name)) => match entries.into_iter().find(|entry| entry.name == name) {
                Some(entry) => Ok(Answer::Entries(vec![entry])),
                None => Err(Failure::Refused(FsRefusal::NotFound)),
            },
            (Gathered::Entries(entries), None) => Ok(Answer::Entries(entries)),
            (Gathered::Data { data, .. }, _) => Ok(Answer::Data(data)),
            (Gathered::Photos { count, mut photos, total }, _) => {
                photos.sort_by_key(|photo| std::cmp::Reverse(photo.added));
                photos.truncate(count);
                Ok(Answer::Photos { photos, total })
            }
        };
        drop(pending.reply.send(answer));
        self.pump();
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.values().filter_map(|pending| pending.deadline).min()
    }

    pub fn expire(&mut self) {
        let now = Instant::now();
        let late: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.deadline.is_some_and(|deadline| deadline <= now))
            .map(|(req, _)| *req)
            .collect();
        for req in late {
            self.fail(req, Failure::TimedOut);
        }
    }

    pub fn disconnected(&mut self, device: &DeviceId) {
        let gone: Vec<u64> =
            self.pending.iter().filter(|(_, pending)| pending.device == *device).map(|(req, _)| *req).collect();
        for req in gone {
            self.fail(req, Failure::NotConnected);
        }
        self.outgoing.retain(|outgoing| outgoing.device != *device);
    }
}

#[cfg(test)]
mod tests {
    use link_core::identity::Identity;
    use link_core::proto::message::PhotosList;

    use super::*;

    #[test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    fn recent_photos_are_cut_to_the_count_and_sorted_newest_first() {
        let from = Identity::generate().expect("key").spki().device_id();
        let photo = |n: u64| RecentPhoto {
            path: format!("/Photos/A/{n}.jpg"),
            name: format!("{n}.jpg"),
            added: n,
            video: None,
        };
        let (reply, answer) = oneshot::channel();
        let mut browsing = Browsing::default();
        browsing.start(from.clone(), Request::Recent { count: 2, page: None }, reply);
        let [Outgoing { req, .. }] = <[Outgoing; 1]>::try_from(browsing.take_outgoing()).ok().expect("one ask");
        let list = PhotosList { req, photos: vec![photo(1), photo(5), photo(3), photo(4)], total: None };
        browsing.on_answer(&from, Message::PhotosList(list));
        assert!(browsing.take_outgoing().is_empty());
        let Ok(Answer::Photos { photos, .. }) = answer.blocking_recv().expect("answered") else { panic!("no photos") };
        assert_eq!(photos.iter().map(|photo| photo.added).collect::<Vec<_>>(), [5, 4]);
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    fn a_phone_gets_at_most_its_limit_and_busy_asks_again_after_the_next_answer() {
        let from = Identity::generate().expect("key").spki().device_id();
        let thumb = |n: usize| Request::Thumb { path: format!("/Photos/A/{n}.jpg"), px: 256 };
        let data =
            |req: u64| Message::FsData(link_core::proto::message::FsData { req, offset: 0, data: vec![1], last: true });
        let mut browsing = Browsing::default();
        let mut answers = Vec::new();
        for n in 0..MAX_IN_FLIGHT + 2 {
            let (reply, answer) = oneshot::channel();
            browsing.start(from.clone(), thumb(n), reply);
            answers.push(answer);
        }
        let sent: Vec<u64> = browsing.take_outgoing().iter().map(|outgoing| outgoing.req).collect();
        assert_eq!(sent.len(), MAX_IN_FLIGHT);

        browsing.on_answer(&from, data(sent[0]));
        let [ninth] = <[Outgoing; 1]>::try_from(browsing.take_outgoing()).ok().expect("the ninth goes");
        let busy = link_core::proto::message::FsError { req: ninth.req, reason: FsRefusal::Busy };
        browsing.on_answer(&from, Message::FsError(busy));
        assert!(browsing.take_outgoing().is_empty());

        browsing.on_answer(&from, data(sent[1]));
        let again: Vec<u64> = browsing.take_outgoing().iter().map(|outgoing| outgoing.req).collect();
        assert_eq!(again.first(), Some(&ninth.req), "the busy one asks again first");
        assert_eq!(again.len(), 2);
        for req in sent[2..].iter().chain(&again).copied() {
            browsing.on_answer(&from, data(req));
        }
        assert!(browsing.take_outgoing().is_empty());
        for answer in answers {
            assert!(matches!(answer.blocking_recv().expect("answered"), Ok(Answer::Data(_))));
        }
    }
}
