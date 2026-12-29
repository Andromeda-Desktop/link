//! How often a stranger on the network may put a question before the user, by address.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use tokio::time::Instant;

/// Offers one address may show within [`WINDOW`] without a yes: enough to send again after a mistaken no.
const QUESTIONS: u32 = 3;
const WINDOW: Duration = Duration::from_secs(120);

/// Each address that asked: how often, and since when.
#[derive(Default)]
pub struct Asking(HashMap<IpAddr, (u32, Instant)>);

impl Asking {
    /// Counts an offer from `sender`; false when it is to be refused unseen.
    pub fn may_ask(&mut self, sender: IpAddr) -> bool {
        let now = Instant::now();
        self.0.retain(|_, (_, since)| now < *since + WINDOW);
        let (asked, _) = self.0.entry(sender).or_insert((0, now));
        *asked = asked.saturating_add(1);
        *asked <= QUESTIONS
    }

    /// The user said yes to `sender`, whose next offers count anew.
    pub fn accepted(&mut self, sender: IpAddr) {
        self.0.remove(&sender);
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{Asking, IpAddr, WINDOW};

    #[tokio::test(start_paused = true)]
    async fn an_address_asks_three_times_until_the_user_says_yes_or_the_window_ends() {
        let (one, other) = (IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V4(Ipv4Addr::BROADCAST));
        let mut asking = Asking::default();
        assert_eq!((0..5).filter(|_| asking.may_ask(one)).count(), 3);
        assert!(asking.may_ask(other), "one address holds back no other");
        asking.accepted(one);
        assert_eq!((0..5).filter(|_| asking.may_ask(one)).count(), 3);
        tokio::time::advance(WINDOW).await;
        assert!(asking.may_ask(one));
    }
}
