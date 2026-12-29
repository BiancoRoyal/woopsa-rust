//! What a server allows its clients on the way to the object model.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Limits that protect a server from clients that take too much, for
/// [`serve_http_with`](super::serve_http_with) and `serve_tls_with`.
/// [`SubscriptionConfig`](super::SubscriptionConfig) has those for
/// subscriptions.
///
/// ```
/// let mut limits = woopsa::server::ServerLimits::default();
/// limits.max_connections = 200;
/// limits.max_connections_per_address = 20;
/// ```
///
/// `Duration::MAX` means no limit. The file `docs/LIMITS.md` suggests values
/// and gives the reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerLimits {
    /// Connections at the same time; further ones are closed at once. Clients
    /// with subscriptions often need two. Each connection takes one of the open
    /// files that the operating system allows, so stay well below that number
    /// (`ulimit -n`). Default: 10 000.
    pub max_connections: usize,
    /// The same for each IP address, so that a single client cannot take the
    /// connections of all others. Behind a reverse proxy all clients have the
    /// same address. With IPv6 a computer can have many addresses, then only
    /// `max_connections` holds. Default: 10 000.
    pub max_connections_per_address: usize,
    /// How long a client may take to send the header of its next request;
    /// connections without use are closed then, too. A TLS handshake has the
    /// same time, but at most 10 s. Must be longer than clients keep unused
    /// connections, for `WoopsaClient` 15 s, or some of their commands fail.
    /// Default: 30 s.
    pub header_timeout: Duration,
    /// How long a client may take to send the body of a request. Default: 60 s.
    pub body_timeout: Duration,
    /// How long a client may accept nothing of an answer. Linux notices slow
    /// progress late, so less than the default is only for fast networks.
    /// Default: 60 s.
    pub write_timeout: Duration,
    /// Bytes of the body of a request. Default: 2 MiB.
    pub max_request_size: usize,
}

impl Default for ServerLimits {
    fn default() -> Self {
        ServerLimits {
            max_connections: 10_000,
            max_connections_per_address: 10_000,
            header_timeout: Duration::from_secs(30),
            body_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(60),
            max_request_size: 2 * 1024 * 1024,
        }
    }
}

/// Connections that are open at the moment.
#[derive(Default)]
struct Open {
    all: usize,
    by_address: HashMap<IpAddr, usize>,
}

/// Counts the connections of one server.
#[derive(Clone)]
pub(super) struct Places {
    open: Arc<Mutex<Open>>,
    max: usize,
    max_per_address: usize,
}

/// Occupied until it is dropped.
pub(super) struct Place {
    open: Arc<Mutex<Open>>,
    address: IpAddr,
}

impl Places {
    pub(super) fn new(limits: &ServerLimits) -> Self {
        Places {
            open: Arc::default(),
            max: limits.max_connections,
            max_per_address: limits.max_connections_per_address,
        }
    }

    pub(super) fn take(&self, address: IpAddr) -> Option<Place> {
        // An IPv4 client of an IPv6 listener is the same client.
        let address = address.to_canonical();
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let of_address = open.by_address.get(&address).copied().unwrap_or(0);
        if open.all >= self.max || of_address >= self.max_per_address {
            return None;
        }
        open.all += 1;
        open.by_address.insert(address, of_address + 1);
        Some(Place {
            open: Arc::clone(&self.open),
            address,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.all -= 1;
        if let Some(count) = open.by_address.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                open.by_address.remove(&self.address);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_address_takes_the_places_of_others() {
        let limits = ServerLimits {
            max_connections: 4,
            max_connections_per_address: 2,
            ..ServerLimits::default()
        };
        let places = Places::new(&limits);
        let take = |address: &str| places.take(address.parse().unwrap());
        let first = [take("10.0.0.1"), take("::ffff:10.0.0.1")];
        assert!(first.iter().all(Option::is_some));
        assert!(take("10.0.0.1").is_none());
        let others = [take("10.0.0.2"), take("fd00::1")];
        assert!(others.iter().all(Option::is_some));
        assert!(take("10.0.0.3").is_none(), "all places are taken");
        drop(first);
        assert!(take("10.0.0.1").is_some());
        drop(others);
        let open = places.open.lock().unwrap();
        assert_eq!((open.all, open.by_address.len()), (0, 0));
    }
}
