//! Andromeda Terminal for the app: what it sends to a desktop's andromeda-ptyd, and the screens and events of the
//! desktop's `term-stream`, decoded by [`link_core::terminal::Viewer`].

use super::*;
use andromeda_ptyd_proto::frame;
use andromeda_ptyd_proto::proto::{ChatBody, ClientMsg, HolderMsg, LastCommand, SizeOwner, VERSION, WinSize};
use andromeda_ptyd_proto::{proto, status};
use link_core::terminal::{Event, Viewer};

/// What the app sends to the desktop's andromeda-ptyd (its PROTOCOL.md has each one's meaning). A `Hello` opens a
/// new connection and replaces the last one; the rest need the connection a [`LinkEvent::TerminalStream`] names.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum TermSend {
    Hello,
    Watch,
    View {
        session_id: u64,
    },
    Unview {
        session_id: u64,
    },
    Input {
        session_id: u64,
        bytes: Vec<u8>,
    },
    History {
        session_id: u64,
        from: u64,
        count: u32,
    },
    Key {
        session_id: u64,
        key: u16,
        mods: u16,
        action: u8,
        text: String,
    },
    Mouse {
        session_id: u64,
        action: u8,
        button: u8,
        mods: u16,
        x: f32,
        y: f32,
    },
    Paste {
        session_id: u64,
        text: Vec<u8>,
        force: bool,
    },
    SpawnView {
        req: u32,
        cols: u16,
        rows: u16,
        cwd: String,
        argv: Vec<String>,
        env: Vec<String>,
        workspace: u64,
    },
    Close {
        session_id: u64,
    },
    AnswerAsk {
        session_id: u64,
        n: u64,
        choice: u32,
    },
    /// Phone layout: the session takes this grid until the desktop window acts or `ReleaseSize`.
    TakeSize {
        session_id: u64,
        cols: u16,
        rows: u16,
    },
    ReleaseSize {
        session_id: u64,
    },
}

/// Who sets a session's size, as this phone sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermSizeOwner {
    Window,
    You,
    /// Another viewer (another phone).
    Viewer,
}

impl From<SizeOwner> for TermSizeOwner {
    fn from(owner: SizeOwner) -> Self {
        match owner {
            SizeOwner::Window => TermSizeOwner::Window,
            SizeOwner::You => TermSizeOwner::You,
            SizeOwner::Viewer => TermSizeOwner::Viewer,
        }
    }
}

impl From<TermSend> for ClientMsg {
    fn from(send: TermSend) -> Self {
        match send {
            TermSend::Hello => ClientMsg::Hello { version: VERSION },
            TermSend::Watch => ClientMsg::Watch,
            TermSend::View { session_id } => ClientMsg::View { id: session_id },
            TermSend::Unview { session_id } => ClientMsg::Unview { id: session_id },
            TermSend::Input { session_id, bytes } => ClientMsg::Input { id: session_id, bytes },
            TermSend::History { session_id, from, count } => ClientMsg::History { id: session_id, from, count },
            TermSend::Key { session_id, key, mods, action, text } => {
                ClientMsg::Key { id: session_id, key, mods, action, text }
            }
            TermSend::Mouse { session_id, action, button, mods, x, y } => {
                ClientMsg::Mouse { id: session_id, action, button, mods, x, y }
            }
            TermSend::Paste { session_id, text, force } => ClientMsg::Paste { id: session_id, text, force },
            TermSend::SpawnView { req, cols, rows, cwd, argv, env, workspace } => ClientMsg::SpawnView {
                req,
                size: WinSize { cols, rows, xpixel: 0, ypixel: 0 },
                cwd,
                argv,
                env,
                workspace,
            },
            TermSend::Close { session_id } => ClientMsg::Close { id: session_id },
            TermSend::AnswerAsk { session_id, n, choice } => ClientMsg::AnswerAsk { id: session_id, n, choice },
            TermSend::TakeSize { session_id, cols, rows } => {
                ClientMsg::TakeSize { id: session_id, size: WinSize { cols, rows, xpixel: 0, ypixel: 0 } }
            }
            TermSend::ReleaseSize { session_id } => ClientMsg::ReleaseSize { id: session_id },
        }
    }
}

/// Why a desktop's ptyd connection ended; a new `Hello` opens another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermEnd {
    /// The desktop has no Andromeda Terminal running.
    Unavailable,
    Ended,
    /// The desktop took back the terminal permission.
    Revoked,
}

impl From<message::TermEnd> for TermEnd {
    fn from(end: message::TermEnd) -> Self {
        match end {
            message::TermEnd::Unavailable => Self::Unavailable,
            message::TermEnd::Ended => Self::Ended,
            message::TermEnd::Revoked => Self::Revoked,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermColor {
    Default,
    Palette { index: u8 },
    Rgb { r: u8, g: u8, b: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermRunKind {
    /// One cell per character.
    Narrow,
    /// Two cells per character.
    Wide,
    /// The whole text is one grapheme in one cell.
    Cluster,
    /// The whole text is one grapheme in two cells.
    WideCluster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermSemantic {
    Output,
    /// Typed by the user at a prompt.
    Input,
    Prompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermRowPrompt {
    None,
    Prompt,
    Continuation,
}

/// Cells that share a style; `flags` are ptyd's `frame::flag` bits (bold 1, italic 2, faint 4, blink 8, inverse 16,
/// invisible 32, strikethrough 64, overline 128, underline style 0-5 in bits 8-10).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermRun {
    pub fg: TermColor,
    pub bg: TermColor,
    pub underline: TermColor,
    pub flags: u16,
    pub kind: TermRunKind,
    pub semantic: TermSemantic,
    pub text: String,
}

/// One row: runs from column 0 (blank after the last); `wrap` when its text goes on in the next row; `command` the
/// prompt mark a [`TermCommand::prompt`] names.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermLine {
    pub wrap: bool,
    pub prompt: TermRowPrompt,
    pub runs: Vec<TermRun>,
    pub command: Option<u64>,
}

/// `shape`: 0 bar, 1 block, 2 underline, 3 hollow block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TermCursor {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    pub shape: u8,
}

/// A session's whole screen; `lines` has `rows` entries. `alt`: a full-screen program's screen.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermScreen {
    pub cols: u16,
    pub rows: u16,
    pub cursor: TermCursor,
    pub title: String,
    pub alt: bool,
    pub lines: Vec<TermLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermWorkspace {
    pub id: u64,
    pub name: String,
    pub root: String,
    pub symbol: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermLastCommand {
    None,
    Running,
    Done { exit: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermAskKind {
    Permission,
    Question,
    Auth,
}

/// A program's OSC 7501 state; `progress` is a percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermState {
    Idle,
    Working { progress: Option<u8> },
    Blocked { kind: Option<TermAskKind>, progress: Option<u8> },
    Done,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermStatus {
    pub state: TermState,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

/// `program`: the foreground process name, empty until seen; `attached`: a desktop window shows it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermSession {
    pub id: u64,
    pub workspace: u64,
    pub attached: bool,
    pub program: String,
    pub cwd: String,
    pub command: TermLastCommand,
    pub status: Option<TermStatus>,
}

/// An ended command: `n` counts from 1; `prompt` is the [`TermLine::command`] of the row it was typed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TermCommand {
    pub n: u64,
    pub prompt: Option<u64>,
    pub exit: i32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermToolState {
    Running,
    Ok,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TermAskState {
    Open,
    /// A viewer picked this choice.
    Answered {
        choice: u32,
    },
    /// Answered in the terminal, cancelled, timed out, or the session ended.
    Elsewhere,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TermChatBody {
    User { text: String },
    Text { text: String, done: bool },
    Tool { tool: String, object: String, state: TermToolState, duration_ms: u64 },
    Ask { tool: String, object: String, detail: String, choices: Vec<String>, state: TermAskState },
    TurnEnd,
}

/// A chat item; one with a number the app has replaces it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TermChatItem {
    pub n: u64,
    pub body: TermChatBody,
}

/// One event of a desktop's ptyd connection.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TermEvent {
    /// ptyd speaks `version` with this phone; send `Watch`, `View` and `SpawnView` from now on.
    Ready {
        version: u32,
    },
    /// ptyd speaks only `min..=version`; this app speaks `phone`.
    Mismatch {
        version: u32,
        min: u32,
        phone: u32,
    },
    /// The whole table after each change; drop one with an older `seq`.
    Workspaces {
        seq: u64,
        workspaces: Vec<TermWorkspace>,
        sessions: Vec<TermSession>,
    },
    Viewing {
        session_id: u64,
        cols: u16,
        rows: u16,
        owner: TermSizeOwner,
    },
    /// A `View` that cannot apply, or the end of a view.
    ViewFailed {
        session_id: u64,
    },
    Screen {
        session_id: u64,
        screen: TermScreen,
    },
    SizeChanged {
        session_id: u64,
        cols: u16,
        rows: u16,
        owner: TermSizeOwner,
    },
    /// The pty's input queue was full: `len` bytes were not typed.
    InputDropped {
        session_id: u64,
        len: u32,
    },
    /// `status` is the raw wait status.
    Exited {
        session_id: u64,
        status: i32,
    },
    SpawnedView {
        req: u32,
        session_id: u64,
    },
    SpawnFailed {
        req: u32,
        message: String,
    },
    /// Scrollback rows from `from`; `total` rows exist now.
    History {
        session_id: u64,
        from: u64,
        total: u64,
        lines: Vec<TermLine>,
    },
    /// A paste with a newline was not sent; send it again with `force` once the user agrees.
    PasteUnsafe {
        session_id: u64,
    },
    CommandDone {
        session_id: u64,
        exit: i32,
        duration_ms: u64,
    },
    /// Ended commands, oldest first, that this connection has not got yet.
    Commands {
        session_id: u64,
        list: Vec<TermCommand>,
    },
    /// Chat items changed since the last `Chat`, oldest first.
    Chat {
        session_id: u64,
        items: Vec<TermChatItem>,
    },
}

/// A desktop's ptyd connection, from [`LinkEvent::TerminalStream`]. It acks each screen itself.
#[derive(uniffi::Object)]
pub struct Terminal {
    runtime: tokio::runtime::Handle,
    client: Client,
    desktop: DeviceId,
    state: Arc<Mutex<(link_core::wire::RecvStream, Viewer)>>,
}

impl Terminal {
    pub(super) fn new(
        runtime: &tokio::runtime::Handle,
        client: &Client,
        desktop: DeviceId,
        recv: link_core::wire::RecvStream,
    ) -> Self {
        Self {
            runtime: runtime.clone(),
            client: client.clone(),
            desktop,
            state: Arc::new(Mutex::new((recv, Viewer::default()))),
        }
    }
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Terminal")
    }
}

#[uniffi::export]
impl Terminal {
    /// The next events, at least one; None once the stream ended or broke, after which a
    /// [`LinkEvent::TerminalClosed`] for its connection follows.
    pub async fn next(&self) -> Option<Vec<TermEvent>> {
        let (state, client, desktop) = (self.state.clone(), self.client.clone(), self.desktop.clone());
        let read = async move {
            let mut state = state.lock().await;
            let (recv, viewer) = &mut *state;
            loop {
                let chunk = match recv.read_chunk(64 * 1024).await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => return None,
                    Err(error) => {
                        log::info!("{desktop}: term-stream: {error}");
                        return None;
                    }
                };
                let out = match viewer.push(&chunk) {
                    Ok(out) => out,
                    Err(error) => {
                        log::warn!("{desktop}: term-stream: {error}");
                        recv.stop(CloseCode::ProtocolError as u32);
                        return None;
                    }
                };
                for message in out.send {
                    let up = Message::TermUp(message::TermUp { frame: message.encode() });
                    if let Err(error) = client.send(desktop.clone(), up).await {
                        log::info!("{desktop}: term-up: {error}");
                        return None;
                    }
                }
                let events: Vec<TermEvent> =
                    out.events.into_iter().filter_map(|event| event_of(&desktop, event)).collect();
                if !events.is_empty() {
                    return Some(events);
                }
            }
        };
        self.runtime.spawn(read).await.ok()?
    }
}

fn event_of(desktop: &DeviceId, event: Event) -> Option<TermEvent> {
    Some(match event {
        Event::Ready { version } => TermEvent::Ready { version },
        Event::Mismatch { version, min, phone } => TermEvent::Mismatch { version, min, phone },
        Event::Screen { id, screen } => TermEvent::Screen { session_id: id, screen: screen_of(screen) },
        Event::Holder(message) => match message {
            HolderMsg::Workspaces { seq, workspaces, sessions } => TermEvent::Workspaces {
                seq,
                workspaces: workspaces
                    .into_iter()
                    .map(|w| TermWorkspace { id: w.id, name: w.name, root: w.root, symbol: w.symbol })
                    .collect(),
                sessions: sessions.into_iter().map(session_of).collect(),
            },
            HolderMsg::Viewing { id, size, owner } => {
                TermEvent::Viewing { session_id: id, cols: size.cols, rows: size.rows, owner: owner.into() }
            }
            HolderMsg::ViewFailed { id } => TermEvent::ViewFailed { session_id: id },
            HolderMsg::SizeChanged { id, size, owner } => {
                TermEvent::SizeChanged { session_id: id, cols: size.cols, rows: size.rows, owner: owner.into() }
            }
            HolderMsg::InputDropped { id, len } => TermEvent::InputDropped { session_id: id, len },
            HolderMsg::Exited { id, status } => TermEvent::Exited { session_id: id, status },
            HolderMsg::SpawnedView { req, id } => TermEvent::SpawnedView { req, session_id: id },
            HolderMsg::SpawnFailed { req, message } => TermEvent::SpawnFailed { req, message },
            HolderMsg::History { id, from, total, lines } => {
                TermEvent::History { session_id: id, from, total, lines: lines.into_iter().map(line_of).collect() }
            }
            HolderMsg::PasteUnsafe { id } => TermEvent::PasteUnsafe { session_id: id },
            HolderMsg::CommandDone { id, exit, duration_ms } => {
                TermEvent::CommandDone { session_id: id, exit, duration_ms }
            }
            HolderMsg::Commands { id, list } => TermEvent::Commands {
                session_id: id,
                list: list
                    .into_iter()
                    .map(|c| TermCommand { n: c.n, prompt: c.prompt, exit: c.exit, duration_ms: c.duration_ms })
                    .collect(),
            },
            HolderMsg::Chat { id, items } => TermEvent::Chat {
                session_id: id,
                items: items.into_iter().map(|item| TermChatItem { n: item.n, body: chat_of(item.body) }).collect(),
            },
            // The Viewer turns these into Ready, Mismatch and Screen.
            HolderMsg::Version { .. } | HolderMsg::Frame { .. } => return None,
            // For a window, the watcher or an agent adapter; ptyd sends none of them to a viewer.
            HolderMsg::Spawned { .. }
            | HolderMsg::Attached { .. }
            | HolderMsg::AttachFailed { .. }
            | HolderMsg::Output { .. }
            | HolderMsg::WantSnapshot { .. }
            | HolderMsg::Orphans { .. }
            | HolderMsg::WorkspacePut { .. }
            | HolderMsg::AskAnswer { .. }
            | HolderMsg::AskDone
            | HolderMsg::Posted => {
                log::debug!("{desktop}: term-stream: skipped a holder message for another client");
                return None;
            }
        },
    })
}

fn color_of(color: frame::Color) -> TermColor {
    match color {
        frame::Color::Default => TermColor::Default,
        frame::Color::Palette(index) => TermColor::Palette { index },
        frame::Color::Rgb(r, g, b) => TermColor::Rgb { r, g, b },
    }
}

fn line_of(line: frame::Line) -> TermLine {
    TermLine {
        wrap: line.wrap,
        prompt: match line.prompt {
            frame::RowPrompt::None => TermRowPrompt::None,
            frame::RowPrompt::Prompt => TermRowPrompt::Prompt,
            frame::RowPrompt::Continuation => TermRowPrompt::Continuation,
        },
        runs: line
            .runs
            .into_iter()
            .map(|run| TermRun {
                fg: color_of(run.style.fg),
                bg: color_of(run.style.bg),
                underline: color_of(run.style.underline),
                flags: run.style.flags,
                kind: match run.kind {
                    frame::RunKind::Narrow => TermRunKind::Narrow,
                    frame::RunKind::Wide => TermRunKind::Wide,
                    frame::RunKind::Cluster => TermRunKind::Cluster,
                    frame::RunKind::WideCluster => TermRunKind::WideCluster,
                },
                semantic: match run.semantic {
                    frame::Semantic::Output => TermSemantic::Output,
                    frame::Semantic::Input => TermSemantic::Input,
                    frame::Semantic::Prompt => TermSemantic::Prompt,
                },
                text: run.text,
            })
            .collect(),
        command: line.command,
    }
}

fn screen_of(screen: frame::Screen) -> TermScreen {
    TermScreen {
        cols: screen.cols,
        rows: screen.rows,
        cursor: TermCursor {
            x: screen.cursor.x,
            y: screen.cursor.y,
            visible: screen.cursor.visible,
            shape: screen.cursor.shape,
        },
        title: screen.title,
        alt: screen.alt,
        lines: screen.lines.into_iter().map(line_of).collect(),
    }
}

fn session_of(session: proto::SessionInfo) -> TermSession {
    TermSession {
        id: session.id,
        workspace: session.workspace,
        attached: session.attached,
        program: session.program,
        cwd: session.cwd,
        command: match session.command {
            LastCommand::None => TermLastCommand::None,
            LastCommand::Running => TermLastCommand::Running,
            LastCommand::Done(exit) => TermLastCommand::Done { exit },
        },
        status: session.status.map(|status| TermStatus {
            state: match status.state {
                status::State::Idle => TermState::Idle,
                status::State::Working { progress } => TermState::Working { progress },
                status::State::Blocked { kind, progress } => TermState::Blocked {
                    kind: kind.map(|kind| match kind {
                        status::Kind::Permission => TermAskKind::Permission,
                        status::Kind::Question => TermAskKind::Question,
                        status::Kind::Auth => TermAskKind::Auth,
                    }),
                    progress,
                },
                status::State::Done => TermState::Done,
                status::State::Error => TermState::Error,
            },
            app: status.app,
            title: status.title,
            msg: status.msg,
        }),
    }
}

fn chat_of(body: ChatBody) -> TermChatBody {
    let tool_state = |state| match state {
        proto::ToolState::Running => TermToolState::Running,
        proto::ToolState::Ok => TermToolState::Ok,
        proto::ToolState::Failed => TermToolState::Failed,
    };
    match body {
        ChatBody::User { text } => TermChatBody::User { text },
        ChatBody::Text { text, done } => TermChatBody::Text { text, done },
        ChatBody::Tool { tool, object, state, duration_ms } => {
            TermChatBody::Tool { tool, object, state: tool_state(state), duration_ms }
        }
        ChatBody::Ask { tool, object, detail, choices, state } => TermChatBody::Ask {
            tool,
            object,
            detail,
            choices,
            state: match state {
                proto::AskState::Open => TermAskState::Open,
                proto::AskState::Answered(choice) => TermAskState::Answered { choice },
                proto::AskState::Elsewhere => TermAskState::Elsewhere,
            },
        },
        ChatBody::TurnEnd => TermChatBody::TurnEnd,
    }
}
