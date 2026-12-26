//! Tests of what a phone's session leaves behind, however it ends.

use link_core::proto::message::{Call, CallState, Message, Presenting};

use super::testing::{Rig, events, players};
use super::{CARRIED_FOR, Event, Feature, Request};

fn call(state: CallState) -> Message {
    Message::Call(Call { state, number: Some("123".to_owned()), name: None, app: None })
}

/// The phone is in a call and presents.
async fn busy(rig: &mut Rig) {
    let id = rig.id.clone();
    rig.hub.on_message(id.clone(), call(CallState::Active)).await;
    rig.hub.on_message(id, Message::Presenting(Presenting { on: true })).await;
    assert!(rig.hub.snapshots.borrow().keep_awake);
    assert!(matches!(players(rig)[..], [Request::PauseAll]));
    events(rig);
}

/// Nothing of the phone's session is left, and the desktop heard that its call and its input are over.
fn assert_ended(rig: &mut Rig) {
    let hub = &rig.hub;
    assert!(!hub.snapshots.borrow().keep_awake, "the desktop may go idle again");
    assert!(hub.in_call.is_empty() && hub.presenting.is_empty() && hub.carried.is_empty());
    assert!(hub.status.is_empty() && hub.features.is_empty() && hub.sharing.is_empty());
    assert!(matches!(players(rig)[..], [Request::ResumePaused]), "the players go on");
    let events = events(rig);
    let idle = |event: &&Event| matches!(event, Event::Call { call, .. } if call.state == CallState::Idle);
    assert_eq!(events.iter().filter(idle).count(), 1, "the shell drops the call: {events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::RemoteInputEnded { .. })), "{events:?}");
}

#[tokio::test]
async fn a_disconnect_ends_the_phones_call_and_presenter() {
    let mut rig = Rig::new("disconnect");
    let phone = rig.connect().await;
    busy(&mut rig).await;
    rig.hub.disconnected(rig.id.clone(), phone.stable_id).await;
    assert_ended(&mut rig);
}

#[tokio::test]
async fn unpairing_on_the_desktop_ends_what_the_session_held() {
    let mut rig = Rig::new("unpair");
    let _phone = rig.connect().await;
    busy(&mut rig).await;
    assert!(rig.hub.unpair(&rig.id.clone()).await);
    assert_ended(&mut rig);
}

#[tokio::test]
async fn unpairing_on_the_phone_ends_what_the_session_held() {
    let mut rig = Rig::new("unpaired");
    let _phone = rig.connect().await;
    busy(&mut rig).await;
    rig.hub.unpaired(rig.id.clone()).await;
    assert_ended(&mut rig);
}

/// The old session's end comes after the new one took its place and changes nothing. A call and a presenter that the
/// phone reports again go on without the players starting in between; ones it does not report end after a while.
#[tokio::test]
async fn a_replaced_sessions_call_ends_unless_the_phone_reports_it_again() {
    let mut rig = Rig::new("replaced");
    let id = rig.id.clone();
    let older = rig.connect().await;
    busy(&mut rig).await;
    let _newer = rig.connect().await;
    let closed = older.connection.closed().await;
    assert!(matches!(closed, link_core::Error::Closed(super::CloseCode::Done)), "{closed:?}");
    rig.hub.disconnected(id.clone(), older.stable_id).await;
    rig.hub.on_message(id.clone(), call(CallState::Active)).await;
    rig.hub.on_message(id.clone(), Message::Presenting(Presenting { on: true })).await;
    tokio::time::pause();
    tokio::time::advance(CARRIED_FOR).await;
    rig.hub.expire_carried().await;
    assert!(rig.hub.in_call.contains(&id) && rig.hub.presenting.contains(&id));
    assert!(players(&mut rig).is_empty(), "the players stay paused throughout");
    tokio::time::resume();

    let _newest = rig.connect().await;
    tokio::time::pause();
    tokio::time::advance(CARRIED_FOR).await;
    rig.hub.expire_carried().await;
    assert!(!rig.hub.snapshots.borrow().keep_awake);
    assert!(rig.hub.in_call.is_empty() && rig.hub.carried.is_empty());
    assert!(matches!(players(&mut rig)[..], [Request::ResumePaused]));
}

/// Input that the phone holds down is let go when the grant goes, since its release is dropped from then on.
#[tokio::test]
async fn taking_the_input_grant_away_ends_the_phones_input() {
    let mut rig = Rig::new("input");
    let id = rig.id.clone();
    let _phone = rig.connect().await;
    let input = Feature::Input.as_str();
    assert!(rig.hub.set_grant(&id, input, true).await);
    assert!(!events(&mut rig).iter().any(|event| matches!(event, Event::RemoteInputEnded { .. })));
    assert!(rig.hub.set_grant(&id, input, false).await);
    assert!(events(&mut rig).iter().any(|event| matches!(event, Event::RemoteInputEnded { .. })));
}
