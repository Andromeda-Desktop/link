//! The phone's terminal, as the app drives it: tunnels andromeda-ptyd frames through `term-up` and the `term-stream`.

use std::time::Duration;

use andromeda_ptyd_proto::proto::{ClientMsg, HolderMsg, VERSION, WinSize};
use anyhow::{Context, bail};
use link_core::control::read_frame;
use link_core::identity::DeviceId;
use link_core::phone::{Phone, Session};
use link_core::proto::CloseCode;
use link_core::proto::message::{Envelope, Message, TermStream, TermUp};
use link_core::terminal::{Event, Viewer};
use serde_json::json;
use tokio::sync::mpsc;

/// What the run sends after `Hello`.
pub enum Plan {
    /// Starts `argv` as a phone tab.
    Spawn(Vec<String>),
    /// Sends one frame a viewer may not send (`TakeSize`), then spawns `argv`: the desktop must drop only the first.
    Refused(Vec<String>),
}

/// Prints each event of the desktop's ptyd stream as a JSON line (screens as their row text), acks every frame, and stops
/// at `Exited`, a `term-closed`, or after `seconds`.
pub async fn run(mut phone: Phone, id: DeviceId, plan: Plan, seconds: u64) -> anyhow::Result<()> {
    let Session { connection, control, .. } = phone.connect(&id).await.context("connecting")?;
    let (reader, mut control) = control.split();
    let (inbox_tx, mut inbox) = mpsc::channel(64);
    tokio::spawn(reader.pump(inbox_tx));
    let size = WinSize { cols: 80, rows: 24, xpixel: 0, ypixel: 0 };
    let mut up = vec![ClientMsg::Hello { version: VERSION }];
    let argv = match plan {
        Plan::Spawn(argv) => argv,
        Plan::Refused(argv) => {
            up.push(ClientMsg::TakeSize { id: 1, size });
            argv
        }
    };
    up.push(ClientMsg::SpawnView { req: 1, size, cwd: "/".into(), argv, env: Vec::new(), workspace: 0 });
    for message in up {
        control.send(Message::TermUp(TermUp { frame: message.encode() })).await?;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut stream = tokio::select! {
        stream = connection.accept_uni() => stream?,
        closed = closed(&mut inbox, None) => {
            println!("{}", json!({ "kind": "term-closed", "reason": closed? }));
            connection.close(CloseCode::Done);
            phone.finish().await;
            return Ok(());
        }
        () = tokio::time::sleep_until(deadline) => bail!("no term-stream within {seconds} s"),
    };
    let header = read_frame(&mut stream, None).await?;
    let Message::TermStream(TermStream { conn }) = header.message else {
        bail!("the stream starts with {}", header.message.kind());
    };
    let mut viewer = Viewer::default();
    loop {
        let chunk = tokio::select! {
            chunk = stream.read_chunk(64 * 1024) => chunk?,
            closed = closed(&mut inbox, Some(conn)) => {
                println!("{}", json!({ "kind": "term-closed", "reason": closed? }));
                break;
            }
            () = tokio::time::sleep_until(deadline) => break,
        };
        let Some(chunk) = chunk else {
            // The control stream is not ordered with this one: the reason can come after the stream ends.
            tokio::select! {
                closed = closed(&mut inbox, Some(conn)) => {
                    println!("{}", json!({ "kind": "term-closed", "reason": closed? }));
                }
                () = tokio::time::sleep_until(deadline) => {}
            }
            break;
        };
        let out = viewer.push(&chunk)?;
        for message in out.send {
            control.send(Message::TermUp(TermUp { frame: message.encode() })).await?;
        }
        for event in out.events {
            let line = match &event {
                Event::Ready { version } => json!({ "kind": "ready", "version": version }),
                Event::Mismatch { version, min, phone } => {
                    json!({ "kind": "mismatch", "version": version, "min": min, "phone": phone })
                }
                Event::Screen { id, screen } => {
                    let rows: Vec<String> = screen
                        .lines
                        .iter()
                        .map(|line| line.runs.iter().map(|run| run.text.as_str()).collect())
                        .collect();
                    json!({ "kind": "screen", "id": id, "rows": rows })
                }
                Event::Holder(HolderMsg::SpawnedView { req, id }) => {
                    json!({ "kind": "spawned-view", "req": req, "id": id })
                }
                Event::Holder(HolderMsg::Viewing { id, .. }) => json!({ "kind": "viewing", "id": id }),
                Event::Holder(HolderMsg::Exited { id, status }) => {
                    json!({ "kind": "exited", "id": id, "status": status })
                }
                Event::Holder(other) => json!({ "kind": "other", "debug": format!("{other:?}") }),
            };
            println!("{line}");
            if matches!(event, Event::Holder(HolderMsg::Exited { .. })) {
                connection.close(CloseCode::Done);
                phone.finish().await;
                return Ok(());
            }
        }
    }
    connection.close(CloseCode::Done);
    phone.finish().await;
    Ok(())
}

/// Waits for the desktop's `term-closed` for `conn` (any, when None) and gives its reason; other messages pass.
async fn closed(inbox: &mut mpsc::Receiver<Envelope>, conn: Option<u64>) -> anyhow::Result<String> {
    loop {
        let envelope = inbox.recv().await.context("the control stream ended")?;
        if let Message::TermClosed(closed) = envelope.message
            && conn.is_none_or(|conn| conn == closed.conn)
        {
            return Ok(format!("{:?}", closed.reason).to_lowercase());
        }
    }
}
