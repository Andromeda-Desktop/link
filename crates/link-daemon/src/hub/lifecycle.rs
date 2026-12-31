//! Tests of what a phone's session leaves behind, however it ends, and of the pairing window.
#![expect(clippy::expect_used, reason = "a failed step fails the test")]

use link_core::identity::{DeviceId, Identity};
use link_core::proto::message::{BtPairing, Call, CallState, Message, Presenting};
use tokio::sync::oneshot;

use super::Waiting;
use super::testing::{Rig, events, players};
use super::{Admission, CARRIED_FOR, CloseCode, Command, Event, Feature, Instant, Parked, Request, SessionEvent};
use super::{Nearby, NearbyKind};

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
    assert!(matches!(closed, link_core::Error::Closed(CloseCode::Done)), "{closed:?}");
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

/// Work parked for the hotspot has only that session to move there, so it fails when the session ends.
#[tokio::test]
async fn a_disconnect_fails_what_waits_for_the_phones_hotspot() {
    let mut rig = Rig::new("waiting");
    let phone = rig.connect().await;
    let (reply, mut sent) = oneshot::channel();
    let (mirror, mut mirrored) = oneshot::channel();
    let ask = crate::mirror::Ask { codecs: Vec::new(), reply: mirror };
    for work in [Parked::Send { sources: Vec::new(), reply }, Parked::Mirror(ask)] {
        let deadline = Instant::now() + link_core::hotspot::UPGRADE_TIMEOUT;
        rig.hub.waiting.push(Waiting { peer: rig.id.clone(), work, deadline });
    }
    rig.hub.disconnected(rig.id.clone(), phone.stable_id).await;
    assert!(matches!(sent.try_recv(), Ok(Err(link_core::Error::NotConnected))), "the send still waits");
    assert!(matches!(mirrored.try_recv(), Ok(Err(crate::mirror::Failure::NotConnected))), "the mirror still waits");
    assert!(rig.hub.waiting.is_empty());
}

async fn reports(rig: &mut Rig, from: &DeviceId, passkey: u32) {
    let message = Message::BtPairing(BtPairing { passkey: Some(passkey) });
    rig.hub.on_session_event(SessionEvent::Message { from: from.clone(), message }).await;
}

async fn confirms(rig: &mut Rig, passkey: u32) -> bool {
    let (reply, answer) = oneshot::channel();
    rig.hub.handle(Command::ConfirmBtPairing { passkey, reply }).await;
    answer.await.expect("answered")
}

#[tokio::test]
async fn a_wrong_pairing_code_keeps_each_phones_report_and_a_few_end_it() {
    let mut rig = Rig::new("passkey");
    let _phone = rig.connect().await;
    let (first, second) = (rig.id.clone(), Identity::generate().expect("key").device_id());
    let session = rig.hub.sessions[&first].clone();
    rig.hub.sessions.insert(second.clone(), session);
    reports(&mut rig, &first, 111_111).await;
    reports(&mut rig, &second, 222_222).await;
    for _ in 0..40 {
        assert!(!confirms(&mut rig, 333_333).await, "the agent repeats its call while it waits");
    }
    assert!(confirms(&mut rig, 111_111).await, "a wrong code or the second phone took the first one's report");
    assert!(!confirms(&mut rig, 111_111).await, "a report counts once");
    assert!(confirms(&mut rig, 222_222).await);

    reports(&mut rig, &first, 111_111).await;
    for wrong in [1, 2, 3] {
        assert!(!confirms(&mut rig, wrong).await);
    }
    assert!(!confirms(&mut rig, 111_111).await, "the code can be guessed");

    reports(&mut rig, &first, 111_111).await;
    assert!(!confirms(&mut rig, 1).await && !confirms(&mut rig, 2).await);
    assert!(confirms(&mut rig, 111_111).await, "a new report starts over");

    reports(&mut rig, &first, 111_111).await;
    assert!(rig.hub.unpair(&first).await);
    assert!(!confirms(&mut rig, 111_111).await, "an unpaired phone's code still counts");
}

/// The API or a backend can end linkd without a signal, and the desktop still leaves the phone's network.
#[tokio::test]
async fn the_hub_leaves_the_phones_networks_when_the_rest_of_the_daemon_ends() {
    let mut rig = Rig::new("beside");
    rig.hub.nearby.insert(rig.id.clone(), Nearby::Joining { kind: NearbyKind::Group, asked: None });
    let ended = rig.hub.run_beside(async { Err(anyhow::anyhow!("the API stopped")) }).await;
    assert_eq!(ended.map_err(|error| error.to_string()), Err("the API stopped".to_owned()));
    assert!(rig.hub.nearby.is_empty(), "the hub was dropped without leaving");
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

/// A connection that has not guessed yet holds nothing, and only the open window's code pairs.
#[tokio::test]
async fn only_a_guess_takes_the_window_and_a_closed_one_pairs_nobody() {
    let mut rig = Rig::new("window");
    let phone = Identity::generate().expect("key");
    let id = phone.device_id();
    rig.hub.start_pairing().expect("window");
    let Admission::Pair(idle) = rig.hub.admit(phone.spki()) else { panic!("an open window admits") };
    let Admission::Pair(attempt) = rig.hub.admit(phone.spki()) else { panic!("an idle connection keeps nobody out") };
    assert_eq!(rig.hub.claim_window(attempt.window), Ok(()));
    assert_eq!(rig.hub.claim_window(idle.window), Err(CloseCode::Busy), "one guess per window");
    assert!(matches!(rig.hub.admit(phone.spki()), Admission::Reject(CloseCode::Busy)));

    rig.hub.close_window();
    assert!(!rig.hub.paired(phone.spki(), "late".to_owned(), attempt.window).await);
    assert!(rig.hub.store.peer(&id).is_none(), "a cancelled window stores nobody");
    rig.hub.start_pairing().expect("window");
    assert!(!rig.hub.paired(phone.spki(), "late".to_owned(), attempt.window).await, "nor does a newer window");
    assert!(events(&mut rig).is_empty());

    let Admission::Pair(attempt) = rig.hub.admit(phone.spki()) else { panic!("the new window admits") };
    assert!(rig.hub.paired(phone.spki(), "phone".to_owned(), attempt.window).await);
    assert!(rig.hub.store.peer(&id).is_some());
    assert!(matches!(events(&mut rig)[..], [Event::PairingFinished { .. }]));
}

/// A phone removed here while it was away pairs again at its first attempt; without that it is told it was unpaired.
#[tokio::test]
async fn a_phone_unpaired_while_away_may_use_the_open_window() {
    let mut rig = Rig::new("revoked");
    let id = rig.id.clone();
    let spki = rig.phone.spki().clone();
    assert!(rig.hub.unpair(&id).await);
    rig.hub.start_pairing().expect("window");
    assert!(matches!(rig.hub.admit(&spki), Admission::Session), "its hello says whether it pairs");
    let Admission::Pair(attempt) = rig.hub.readmit(&spki) else { panic!("the window takes it") };
    assert!(rig.hub.paired(&spki, "phone".to_owned(), attempt.window).await);
    assert!(matches!(rig.hub.admit(&spki), Admission::Session));
    assert!(!rig.hub.store.revoked.contains(&id));

    assert!(rig.hub.unpair(&id).await);
    rig.hub.start_pairing().expect("window");
    let phone = rig.connect().await;
    let closed = phone.connection.closed().await;
    assert!(matches!(closed, link_core::Error::Closed(CloseCode::Unpaired)), "{closed:?}");
    assert!(!rig.hub.sessions.contains_key(&id) && rig.hub.store.revoked.is_empty());
}
