//! When to read Tailscale, and which port to open (docs/mobile-spec.md 5.2, 5.4, 5.5): only what
//! to do, never doing it.

use std::time::Duration;

use super::Link;

/// A request with another `Host` has Tailscale read at most this often: the PC may have a new name.
pub(super) const HOST_READ_EVERY: Duration = Duration::from_secs(30);
/// How long the port of before is tried: the backend before this one can still hold it, and the
/// way leads there.
const PORT_PATIENCE: Duration = Duration::from_secs(15);

/// How long after a reading the next one is due. `None`: there is nothing to read for.
/// `way_left`: the phone link is off, and a way of ours is or may still be open.
pub(super) fn read_every(enabled: bool, way_left: bool, link: Link, card: bool) -> Option<Duration> {
    let secs = match (enabled, card) {
        (false, _) if !way_left => return None,
        (true, true) if link == Link::Ready => 30,
        (_, true) => 3,
        // Waiting for a command the user runs, or to be private again.
        (true, false) if matches!(link, Link::PortMoved | Link::Public) => 60,
        _ => 10 * 60,
    };
    Some(Duration::from_secs(secs))
}

/// Which port to try to open next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortStep {
    Try(u16),
    /// Whatever port is free: 0.
    Free,
}

/// `waited`: since the first try. `failed`: the port of the last try, if one was made.
pub(super) fn port_step(served: Option<u16>, port: u16, waited: Duration, failed: Option<u16>) -> PortStep {
    // Where the way leads.
    let first = served.unwrap_or(port);
    match failed {
        None => PortStep::Try(first),
        Some(_) if waited < PORT_PATIENCE => PortStep::Try(first),
        Some(failed) if failed == first && port != first => PortStep::Try(port),
        Some(_) => PortStep::Free,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailscale_is_read_as_often_as_it_matters() {
        let every = |enabled, left, link, card| read_every(enabled, left, link, card).map(|d| d.as_secs());
        assert_eq!(every(true, false, Link::NoRoute, true), Some(3));
        assert_eq!(every(true, false, Link::Public, true), Some(3));
        assert_eq!(every(true, false, Link::Ready, true), Some(30));
        for link in [Link::Ready, Link::NoRoute, Link::Unknown, Link::Missing] {
            assert_eq!(every(true, false, link, false), Some(600), "{link:?}");
        }
        assert_eq!(every(true, false, Link::PortMoved, false), Some(60));
        assert_eq!(every(true, false, Link::Public, false), Some(60));
        assert_eq!(every(false, true, Link::Checking, false), Some(600));
        assert_eq!(every(false, true, Link::Checking, true), Some(3));
        assert_eq!(every(false, false, Link::Checking, true), None);
    }

    /// 2a.10: fifteen seconds for the port the way leads to, then another.
    #[test]
    fn the_port_the_way_leads_to_is_tried_for_fifteen_seconds() {
        use PortStep::*;
        let ms = Duration::from_millis;
        assert_eq!(port_step(None, 7879, ms(0), None), Try(7879));
        assert_eq!(port_step(None, 7879, ms(14_999), Some(7879)), Try(7879));
        assert_eq!(port_step(None, 7879, ms(15_000), Some(7879)), Free);
        assert_eq!(port_step(Some(7879), 50001, ms(0), None), Try(7879));
        assert_eq!(port_step(Some(7879), 50001, ms(9_000), Some(7879)), Try(7879));
        assert_eq!(port_step(Some(7879), 50001, ms(15_000), Some(7879)), Try(50001), "as last time");
        assert_eq!(port_step(Some(7879), 50001, ms(15_100), Some(50001)), Free);
        assert_eq!(port_step(Some(7879), 7879, ms(15_000), Some(7879)), Free);
        assert_eq!(port_step(None, 7879, ms(60_000), None), Try(7879), "asleep before the first try");
    }
}
