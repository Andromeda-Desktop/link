//! Mirroring the phone's screen: the streams' framing on both ends. See "Mirroring" in `ARCHITECTURE.md`.
//!
//! The first stream carries every unit, or only the sound when the desktop takes [`MIRROR_STREAMS`]. Then each
//! keyframe opens a new video stream at a higher send priority and ends the one before, so a backlog lost to a slow
//! link is dropped with its stream instead of holding the newer video behind it.

use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Monotonic GOP sequence across streams so a replacement stream's first keyframe (e.g. after switching monitors)
/// never has a lower sequence number than the stream it replaced.
static NEXT_GOP: AtomicU64 = AtomicU64::new(1);
/// Brief head start for the `main` (`gop: None`) stream header to register on the peer before opening the first GOP
/// stream, avoiding an accept-order race even with older peers.
const MAIN_HEAD_START: Duration = Duration::from_millis(20);

#[cfg(doc)]
use link_proto::message::MIRROR_STREAMS;
use link_proto::message::{Codec, MAX_MIRROR_UNIT, MIRROR_AUDIO, MIRROR_END, MIRROR_KEYFRAME, Message, MirrorData};
use tokio::sync::{Mutex, mpsc, watch};

use crate::Error;
use crate::control::{Tap, write_frame};
use crate::session::SessionHandle;
use crate::wire::{Connection, MIRROR_PRIORITY, RecvStream, SendStream};

/// Length, presentation time, flags.
const UNIT_HEADER: usize = 4 + 8 + 1;
/// A finished video stream not acknowledged by then is reset, so its queued bytes are dropped.
const RETIRE_GRACE: Duration = Duration::from_millis(250);
/// Units each stream's reader holds ahead of the consumer.
const READ_AHEAD: usize = 8;
/// How long the end of the first stream waits for each unit still on the video stream.
const DRAIN: Duration = Duration::from_millis(500);

/// What a video stream shows: the phone's screen (`mirror-data`) or a camera as a webcam (`camera-data`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoKind {
    Mirror,
    Camera,
}

impl VideoKind {
    pub fn header(self, data: MirrorData) -> Message {
        match self {
            Self::Mirror => Message::MirrorData(data),
            Self::Camera => Message::CameraData(data),
        }
    }
}

/// One H.264 access unit in Annex B form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub pts_us: u64,
    /// [`link_proto::message::MIRROR_KEYFRAME`], [`link_proto::message::MIRROR_CONFIG`].
    pub flags: u8,
    pub data: Vec<u8>,
}

/// The phone's end. Sound and video may be sent at once from different tasks.
pub struct MirrorSender {
    connection: Connection,
    tap: Option<Tap>,
    kind: VideoKind,
    width: u32,
    height: u32,
    codec: Option<Codec>,
    main: Mutex<SendStream>,
    /// None when everything goes on the first stream.
    video: Option<Mutex<Video>>,
    /// Keyframes begun, plus one for [`MirrorSender::finish`]: a video write blocked by flow control gives way to
    /// either, which resets its stream.
    keys: watch::Sender<u64>,
    opened_at: Instant,
    finished: AtomicBool,
    live: bool,
}

impl Drop for MirrorSender {
    fn drop(&mut self) {
        if self.live {
            self.connection.bound_send(false);
        }
    }
}

#[derive(Default)]
struct Video {
    stream: Option<SendStream>,
    /// The `keys` count of the keyframe that opened `stream`.
    gop: u64,
}

impl MirrorSender {
    /// Opens the first stream of video in `codec` (H.264 when None); with `streams`, each keyframe opens a video stream
    /// of its own.
    pub async fn open(
        session: &SessionHandle,
        kind: VideoKind,
        width: u32,
        height: u32,
        codec: Option<Codec>,
        streams: bool,
    ) -> Result<Self, Error> {
        Self::start(session.connection().clone(), session.tap().cloned(), kind, width, height, codec, streams).await
    }

    /// Opens a stream of sound only, Opus units under `header` (`speaker-data` or `mic-data`), at the mirror's
    /// priority.
    pub async fn open_sound(session: &SessionHandle, header: Message) -> Result<Self, Error> {
        let connection = session.connection().clone();
        let tap = session.tap().cloned();
        let main = open_stream(&connection, tap.as_ref(), header).await?;
        main.set_priority(MIRROR_PRIORITY);
        Ok(Self {
            codec: None,
            connection,
            tap,
            kind: VideoKind::Mirror,
            width: 0,
            height: 0,
            main: Mutex::new(main),
            video: None,
            keys: watch::Sender::new(0),
            opened_at: Instant::now(),
            finished: AtomicBool::new(false),
            live: false,
        })
    }

    async fn start(
        connection: Connection,
        tap: Option<Tap>,
        kind: VideoKind,
        width: u32,
        height: u32,
        codec: Option<Codec>,
        streams: bool,
    ) -> Result<Self, Error> {
        let header = MirrorData { width, height, gop: None, codec };
        let main = open_stream(&connection, tap.as_ref(), kind.header(header)).await?;
        main.set_priority(MIRROR_PRIORITY);
        Ok(Self {
            codec,
            connection,
            tap,
            kind,
            width,
            height,
            main: Mutex::new(main),
            video: streams.then(|| Mutex::new(Video::default())),
            keys: watch::Sender::new(0),
            opened_at: Instant::now(),
            finished: AtomicBool::new(false),
            live: false,
        })
    }

    /// Keeps the picture current on a slow link: [`MirrorSender::send`] waits while about 200 ms of it is on the way.
    #[must_use]
    pub fn live(mut self) -> Self {
        self.live = true;
        self.connection.bound_send(true);
        self
    }

    /// Cancels any video write currently blocked by flow control so its GOP stream resets immediately and a newer
    /// keyframe waiting to be sent takes over without waiting for the stalled stream to drain.
    pub fn preempt_gop(&self) {
        self.keys.send_modify(|keys| *keys += 1);
    }

    /// Returns once the unit is queued; video before the first keyframe, or of a GOP a newer keyframe ends, is
    /// dropped.
    pub async fn send(&self, unit: &Unit) -> Result<(), Error> {
        if self.finished.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        // Again on each keyframe: the sender this one replaced may have been dropped after `live`.
        if self.live && unit.flags & MIRROR_KEYFRAME != 0 {
            self.connection.bound_send(true);
        }
        let Some(video) = self.video.as_ref().filter(|_| unit.flags & MIRROR_AUDIO == 0) else {
            return write_unit(&mut *self.main.lock().await, unit).await;
        };
        let mut seq = 0;
        if unit.flags & MIRROR_KEYFRAME != 0 {
            let next = NEXT_GOP.fetch_add(1, Ordering::Relaxed);
            self.keys.send_modify(|keys| {
                *keys = (*keys + 1).max(next);
                seq = *keys;
            });
        }
        let mut keys = self.keys.subscribe();
        let mut video = video.lock().await;
        if seq != 0 {
            if video.gop == 0
                && let Some(wait) = MAIN_HEAD_START.checked_sub(self.opened_at.elapsed())
            {
                tokio::time::sleep(wait).await;
            }
            if let Some(old) = video.stream.take() {
                retire(old);
            }
            if seq < *keys.borrow() {
                return Ok(());
            }
            video.gop = seq;
            let header = MirrorData { width: self.width, height: self.height, gop: Some(seq), codec: self.codec };
            let stream = open_stream(&self.connection, self.tap.as_ref(), self.kind.header(header)).await?;
            stream.set_priority(i32::try_from(seq).unwrap_or(MIRROR_PRIORITY - 1).min(MIRROR_PRIORITY - 1));
            video.stream = Some(stream);
        }
        let gop = video.gop;
        let Some(stream) = video.stream.as_mut() else { return Ok(()) };
        let written = tokio::select! {
            biased;
            written = write_unit(stream, unit) => Some(written),
            _ = keys.wait_for(|keys| *keys > gop) => None,
        };
        if let Some(written) = written {
            return written;
        }
        if let Some(mut stream) = video.stream.take() {
            stream.reset(0);
        }
        if self.finished.load(Ordering::Relaxed) { Err(Error::Stopped) } else { Ok(()) }
    }

    pub async fn finish(&self) {
        self.finished.store(true, Ordering::Relaxed);
        self.keys.send_modify(|keys| *keys += 1);
        if let Some(video) = &self.video
            && let Some(mut stream) = video.lock().await.stream.take()
        {
            drop(stream.finish());
        }
        if let Err(error) = self.main.lock().await.finish() {
            log::debug!("finishing the mirror stream: {error}");
        }
    }
}

async fn open_stream(connection: &Connection, tap: Option<&Tap>, header: Message) -> Result<SendStream, Error> {
    let mut send = connection.open_uni().await?;
    write_frame(&mut send, header, tap).await?;
    Ok(send)
}

async fn write_unit(send: &mut SendStream, unit: &Unit) -> Result<(), Error> {
    let len = u32::try_from(unit.data.len()).ok().filter(|len| *len as usize <= MAX_MIRROR_UNIT);
    let len = len.ok_or(Error::Unexpected("oversized mirror unit"))?;
    let mut header = [0; UNIT_HEADER];
    header[..4].copy_from_slice(&len.to_be_bytes());
    header[4..12].copy_from_slice(&unit.pts_us.to_be_bytes());
    header[12] = unit.flags;
    send.write_all(&header).await?;
    send.write_all(&unit.data).await
}

/// Finishes a superseded video stream, and resets it unless the desktop has all of it soon.
fn retire(mut stream: SendStream) {
    drop(stream.finish());
    tokio::spawn(async move {
        if tokio::time::timeout(RETIRE_GRACE, stream.stopped()).await.is_err() {
            stream.reset(0);
        }
    });
}

async fn read_unit(recv: &mut RecvStream) -> Result<Option<Unit>, Error> {
    let mut header = [0; UNIT_HEADER];
    match recv.read_exact(&mut header).await {
        Ok(()) => {}
        Err(Error::StreamEnded) => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len > MAX_MIRROR_UNIT {
        return Err(Error::Unexpected("oversized mirror unit"));
    }
    let mut pts = [0; 8];
    pts.copy_from_slice(&header[4..12]);
    let mut data = vec![0; len];
    recv.read_exact(&mut data).await?;
    // Only the daemon ends the viewer's stream.
    Ok(Some(Unit { pts_us: u64::from_be_bytes(pts), flags: header[12] & !MIRROR_END, data }))
}

type Units = mpsc::Receiver<Result<Unit, Error>>;

/// Reads a stream's units into a channel; dropping the channel's receiver stops the stream (`STOP_SENDING`).
fn reader(mut recv: RecvStream) -> Units {
    let (tx, rx) = mpsc::channel(READ_AHEAD);
    tokio::spawn(async move {
        loop {
            let unit = tokio::select! {
                () = tx.closed() => break recv.stop(0),
                unit = read_unit(&mut recv) => unit,
            };
            let last = !matches!(unit, Ok(Some(_)));
            let Some(unit) = unit.transpose() else { break };
            if tx.send(unit).await.is_err() {
                break recv.stop(0);
            }
            if last {
                break;
            }
        }
    });
    rx
}

/// The newest video stream not yet read; a newer one stops it, so a reader that falls behind skips to fresh video.
#[derive(Default)]
struct Pending {
    slot: StdMutex<Option<(u64, RecvStream)>>,
    ready: tokio::sync::Notify,
    closed: AtomicBool,
}

impl Pending {
    fn take(&self) -> Option<(u64, RecvStream)> {
        self.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }

    async fn next(&self) -> (u64, RecvStream) {
        loop {
            if let Some(part) = self.take().filter(|_| !self.closed.load(Ordering::Relaxed)) {
                return part;
            }
            self.ready.notified().await;
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        if let Some((_, mut recv)) = self.take() {
            recv.stop(0);
        }
    }
}

/// Where the transfer actor hands a mirror's later video streams.
pub(crate) struct MirrorParts(Arc<Pending>);

impl MirrorParts {
    pub(crate) fn add(&self, gop: u64, mut recv: RecvStream) {
        if self.is_closed() {
            recv.stop(0);
            return;
        }
        let mut slot = self.0.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = match slot.take() {
            Some((held, older)) if held > gop => {
                *slot = Some((held, older));
                Some((gop, recv))
            }
            held => {
                *slot = Some((gop, recv));
                held
            }
        };
        drop(slot);
        if let Some((stale, mut recv)) = stale {
            log::debug!("stopping mirror video stream {stale}: a newer one waits");
            recv.stop(0);
        }
        self.0.ready.notify_one();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Relaxed)
    }
}

/// The desktop's end, after the transfer actor read the first stream's header: that stream's units merged with
/// those of the newest video stream. An older video stream is stopped, and a reset one only ends its own video.
pub struct MirrorReceiver {
    pub width: u32,
    pub height: u32,
    /// H.264 when None.
    pub codec: Option<Codec>,
    main: Units,
    video: Option<Units>,
    /// A newer video stream, read once the current one has nothing ready.
    next: Option<Units>,
    gop: u64,
    parts: Arc<Pending>,
    /// The first stream ended; what the video stream still has comes first.
    ended: bool,
}

impl MirrorReceiver {
    pub(crate) fn new(recv: RecvStream, header: &MirrorData) -> (Self, MirrorParts) {
        let parts = Arc::new(Pending::default());
        let receiver = Self {
            width: header.width,
            height: header.height,
            codec: header.codec,
            main: reader(recv),
            video: None,
            next: None,
            gop: 0,
            parts: parts.clone(),
            ended: false,
        };
        (receiver, MirrorParts(parts))
    }

    /// The end of a `speaker-data` or `mic-data` stream: sound only, so no video streams join it.
    pub(crate) fn sound(recv: RecvStream) -> Self {
        Self::new(recv, &MirrorData { width: 0, height: 0, gop: None, codec: None }).0
    }

    /// The next unit, or None once the phone finished the first stream and the video stream's tail is read.
    /// Cancel-safe.
    pub async fn next(&mut self) -> Result<Option<Unit>, Error> {
        loop {
            if self.next.is_some() {
                if let Some(Ok(Ok(unit))) = self.video.as_mut().map(mpsc::Receiver::try_recv) {
                    return Ok(Some(unit));
                }
                self.video = self.next.take();
            }
            if self.ended {
                let Some(units) = self.video.as_mut() else { return Ok(None) };
                match tokio::time::timeout(DRAIN, units.recv()).await {
                    Ok(Some(Ok(unit))) => return Ok(Some(unit)),
                    _ => self.video = None,
                }
                continue;
            }
            tokio::select! {
                unit = recv_some(&mut self.video) => match unit {
                    Some(Ok(unit)) => return Ok(Some(unit)),
                    Some(Err(error)) => {
                        log::debug!("mirror video stream {} ended: {error}", self.gop);
                        self.video = None;
                    }
                    None => self.video = None,
                },
                unit = self.main.recv() => match unit {
                    Some(unit) => return unit.map(Some),
                    None => self.ended = true,
                },
                (gop, mut recv) = self.parts.next() => {
                    if gop > self.gop {
                        self.gop = gop;
                        self.next = Some(reader(recv));
                    } else {
                        log::debug!("stopping mirror video stream {gop}: {} is newer", self.gop);
                        recv.stop(0);
                    }
                }
            }
        }
    }

    pub fn stop(&mut self) {
        self.main.close();
        self.parts.close();
        self.video = None;
        self.next = None;
    }
}

impl Drop for MirrorReceiver {
    fn drop(&mut self) {
        self.parts.close();
    }
}

/// The channel's next item; pending forever without a channel.
async fn recv_some(units: &mut Option<Units>) -> Option<Result<Unit, Error>> {
    match units {
        Some(units) => units.recv().await,
        None => std::future::pending().await,
    }
}

/// A peer's mirror as a transfer event carries it: whoever handles the event takes it once.
#[derive(Clone)]
pub struct MirrorStream(Arc<StdMutex<Option<MirrorReceiver>>>);

impl MirrorStream {
    pub(crate) fn new(receiver: MirrorReceiver) -> Self {
        Self(Arc::new(StdMutex::new(Some(receiver))))
    }

    pub fn take(&self) -> Option<MirrorReceiver> {
        self.0.lock().ok()?.take()
    }
}

impl std::fmt::Debug for MirrorStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MirrorStream")
    }
}

impl PartialEq for MirrorStream {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for MirrorStream {}

#[cfg(test)]
mod tests {
    use link_proto::message::Envelope;

    use super::*;
    use crate::control::read_frame;
    use crate::identity::Identity;
    use crate::transport::{STREAM_WINDOW, connected};

    fn unit(pts_us: u64, flags: u8) -> Unit {
        Unit { pts_us, flags, data: pts_us.to_be_bytes().to_vec() }
    }

    async fn open(phone: &Connection, gop: Option<u64>) -> Result<SendStream, Error> {
        let mut send = phone.open_uni().await?;
        write_frame(&mut send, Message::MirrorData(MirrorData { width: 16, height: 16, gop, codec: None }), None)
            .await?;
        Ok(send)
    }

    async fn accept(desktop: &Connection) -> Result<(RecvStream, MirrorData), Error> {
        let mut recv = desktop.accept_uni().await?;
        let Envelope { message: Message::MirrorData(header), .. } = read_frame(&mut recv, None).await? else {
            return Err(Error::Unexpected("no mirror-data header"));
        };
        Ok((recv, header))
    }

    async fn pair() -> Result<(Connection, Connection), Error> {
        let (phone, desktop) = connected(&Identity::generate()?, &Identity::generate()?).await?;
        Ok((phone.into(), desktop.into()))
    }

    #[tokio::test]
    async fn the_newest_video_stream_wins_and_older_or_reset_ones_end_nothing() -> Result<(), Error> {
        let (phone, desktop) = pair().await?;
        let mut main = open(&phone, None).await?;
        let (recv, header) = accept(&desktop).await?;
        let (mut receiver, parts) = MirrorReceiver::new(recv, &header);

        let mut first = open(&phone, Some(1)).await?;
        write_unit(&mut first, &unit(1, MIRROR_KEYFRAME)).await?;
        let (recv, header) = accept(&desktop).await?;
        parts.add(header.gop.ok_or(Error::Unexpected("no gop"))?, recv);
        assert_eq!(receiver.next().await?, Some(unit(1, MIRROR_KEYFRAME)));

        first.reset(0);
        write_unit(&mut main, &unit(2, MIRROR_AUDIO)).await?;
        assert_eq!(receiver.next().await?, Some(unit(2, MIRROR_AUDIO)));

        let mut third = open(&phone, Some(3)).await?;
        let mut second = open(&phone, Some(2)).await?;
        write_unit(&mut third, &unit(3, MIRROR_KEYFRAME)).await?;
        write_unit(&mut second, &unit(4, MIRROR_KEYFRAME)).await?;
        for _ in 0..2 {
            let (recv, header) = accept(&desktop).await?;
            parts.add(header.gop.ok_or(Error::Unexpected("no gop"))?, recv);
        }
        assert_eq!(receiver.next().await?, Some(unit(3, MIRROR_KEYFRAME)));
        write_unit(&mut third, &unit(5, 0)).await?;
        assert_eq!(receiver.next().await?, Some(unit(5, 0)));
        main.finish()?;
        assert_eq!(receiver.next().await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn a_keyframe_resets_the_stream_whose_write_flow_control_holds() -> Result<(), Error> {
        let (phone, desktop) = pair().await?;
        let sender = MirrorSender::start(phone, None, VideoKind::Mirror, 16, 16, None, true).await?;
        let _main = accept(&desktop).await?;
        sender.send(&unit(1, MIRROR_KEYFRAME)).await?;
        let (mut old, _) = accept(&desktop).await?;

        // The desktop reads no further, so the unit that crosses its stream flow-control window waits.
        let backlog = Unit { pts_us: 2, flags: 0, data: vec![0; MAX_MIRROR_UNIT] };
        for _ in 1..STREAM_WINDOW as usize / MAX_MIRROR_UNIT {
            sender.send(&backlog).await?;
        }
        let mut blocked = std::pin::pin!(sender.send(&backlog));
        if tokio::time::timeout(Duration::from_millis(500), &mut blocked).await.is_ok() {
            return Err(Error::Unexpected("the backlog went past the flow-control window"));
        }
        let keyframe = unit(3, MIRROR_KEYFRAME);
        let sent =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(blocked, sender.send(&keyframe)) });
        let (backlog, keyframe) = sent.await.map_err(|_| Error::Unexpected("the keyframe waited on the backlog"))?;
        backlog?;
        keyframe?;

        while let Ok(Some(_)) = read_unit(&mut old).await {}
        assert!(old.was_reset().await, "the old stream was drained, not reset");
        let (mut new, header) = accept(&desktop).await?;
        assert!(header.gop.is_some_and(|gop| gop > 1));
        assert_eq!(read_unit(&mut new).await?, Some(unit(3, MIRROR_KEYFRAME)));
        sender.finish().await;
        assert_eq!(read_unit(&mut new).await?, None);
        Ok(())
    }
}
