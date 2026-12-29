# Limits

A server runs next to a machine for months. Limits make sure that one client,
by mistake or on purpose, cannot take memory, processor time or connections
from all others. Every limit has a default that works without any setting.

- **Closed network, known clients:** keep the defaults.
- **Other clients, or a small computer:** set at least the four limits in bold.

The suggested ranges are starting points, not requirements of WOOPSA. Values
outside of them work, but the reason given then no longer holds.

```rust
use std::time::Duration;
use woopsa::server::{ServerLimits, SubscriptionConfig};

// A small industrial PC: 4 processors, 4 GB of memory, 20 clients, no value
// larger than 4 MiB.
let mut limits = ServerLimits::default();
limits.max_connections = 200;
limits.max_connections_per_address = 20;

let mut subscriptions = SubscriptionConfig::default();
subscriptions.max_subscriptions = 5_000;
subscriptions.min_interval = Duration::from_millis(50);
subscriptions.max_memory = 64 * 1024 * 1024;
subscriptions.max_channel_memory = 8 * 1024 * 1024;
```

Hand them over with `serve_http_with` or `serve_tls_with`, and `build_router`.

## Connections and requests: `ServerLimits`

| Limit | Default | Suggested | Why |
|---|---|---|---|
| **`max_connections`** | 10 000 | 4 per client, at most half of the open files allowed | Each connection takes an open file. When none is left, the program cannot open its own files or devices either. |
| **`max_connections_per_address`** | 10 000 | 10 – 50 | Stops one client from taking all places. Behind a reverse proxy all clients share one address: use the value of `max_connections`. With IPv6 a computer can have many addresses; then only `max_connections` holds. |
| `max_request_size` | 2 MiB | 64 KiB – 16 MiB | Each request is held in memory completely. Commands are small; only large job orders or `JsonData` need more. |
| `header_timeout` | 30 s | 20 – 60 s | Closes silent connections; a TLS handshake has 10 s at most. Must be longer than clients keep unused connections (`WoopsaClient`: 15 s). Otherwise a command can meet a connection that is just being closed, and fails. |
| `body_timeout` | 60 s | 10 – 120 s | Ends requests that trickle in. Must suffice for the largest request over the slowest network. |
| `write_timeout` | 60 s | 30 – 120 s | Frees answers that nobody reads. Linux notices slow progress late, so less would cut off slow but working clients. |

The number of open files that the system allows: `ulimit -n` on Linux and
macOS. On macOS it is only 256 for programs that are not started from a
terminal which raises it.

## Subscriptions: `SubscriptionConfig`

| Limit | Default | Suggested | Why |
|---|---|---|---|
| **`max_subscriptions`** | 100 000 | the values that all clients watch, times 2 | Each one is read again and again. See the calculation below. |
| **`min_interval`** | 5 ms | 20 – 100 ms | Decides how often clients may have values read. A display needs no more than 50 ms; 5 ms is the least possible. |
| `max_channels` | 10 000 | 2 – 10 per client | A client needs one. Those of crashed clients remain until `channel_lifetime` has passed. |
| `max_memory` | 256 MiB | 1 – 5 % of the memory | For values that clients have not fetched yet. Beyond it new values are dropped and reported as lost, instead of the program running out of memory. |
| `max_channel_memory` | 32 MiB | an eighth of `max_memory`, at least twice the largest value | A client that fetches nothing then harms only itself. A value that does not fit never arrives. The list of all job orders is one value, too. |
| `channel_lifetime` | 20 min | 1 – 30 min | Longer than the network outages that clients should survive without a gap, but abandoned channels occupy memory for as long. |
| `wait_notification_timeout` | 5 s | 5 – 30 s | Longer means fewer requests while nothing changes. Must stay below the request timeout of the clients and of proxies. |

**Processor time:** the readings per second are at most `max_subscriptions`
divided by `min_interval`. On an Apple laptop one processor core managed 0.7 to
1.2 million readings of simple getters per second. 20 000 subscriptions at 20 ms
are one million, so they take about one core. Slow getters, for example of a
field bus, take longer: there the device sets the limit.

## Job orders: `JobManagement` (feature `machinery`)

| Limit | Default | Suggested | Why |
|---|---|---|---|
| `with_max_size` | 16 MiB | 1 – 32 MiB | All orders together, at most half of `max_channel_memory`. Clients read them in one answer, which must stay below their own limit. Beyond it new orders are refused. |

## Client: `WoopsaClient`

| Limit | Default | Suggested | Why |
|---|---|---|---|
| `with_request_timeout` | 60 s | 10 – 120 s | A server that hangs must not stop the client. Must be longer than `wait_notification_timeout` and the slowest method. |
| `with_max_response_size` | 64 MiB | 17 – 256 MiB | Protects the client from endless answers. Must exceed the largest single value, and 16 MiB for notifications. |
| `SubscriptionChannel::with_reconnect_timeout` | 60 s | 10 s – 10 min | How long an outage is bridged before the program is told. |

## Fixed limits

| Limit | Value | Why it cannot be changed |
|---|---|---|
| Answer of a `MultiRequest` | 16 MiB, later requests are not executed | A small request could otherwise ask for gigabytes. Split it into several. |
| Notifications in one answer | 1000, or 16 MiB; a larger single value is sent alone | The next request fetches the rest; nothing is lost. |
| Levels of a `JsonData` value | 100 written, 120 read | JSON parsers of other languages stop at about the same depth. |
| Comment of a command for a job order | the first 1 KiB is kept | Every comment is kept as long as its order. |
