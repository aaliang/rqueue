# rqueue

An experimental, single-node TCP pub/sub broker in Rust. Publications go to every currently subscribed connection, including the publisher if subscribed. No storage, replay, delivery acknowledgments, or competing consumers.

## Run

With a current stable Rust toolchain:

```sh
cargo test --locked --all-targets
cargo build --locked --release --bins
./target/release/server
# In another terminal, subscribe, publish, and verify the echo:
./target/release/client
```

The server defaults to `127.0.0.1:6567`. Use `--host`, `--port` and `--threads` to change the bind address, port and Tokio worker count. The demo and benchmark use the default address. Unlike the original server, this binds to loopback by default. There is no authentication, encryption, connection limit, idle timeout or subscription quota. Keep it on a trusted network.

## Delivery and overload

Each connection has one reader and one writer. One broker task processes commands in order per connection, with no promised ordering between publishers beyond the order the broker receives them. Subscribers see matching publications in broker order. A subscribe followed by a publish on the same connection needs no sleep. Across connections, wait for a visible synchronization message if subscription readiness matters.

The broker input queue holds 4,096 commands. A full queue slows readers. Each outbound queue holds 1,024 frames. If a subscriber's queue fills, the broker disconnects it rather than holding up other subscribers. Connection termination (including read EOF) discards pending output and clears subscriptions. These are queue limits, not a global memory bound.

Publication routing looks up a borrowed topic slice and shares the original `Bytes` frame across subscribers. This avoids copying the payload per subscriber, not all allocations or kernel copies.

## Original binary protocol

TCP frames consist of a two-byte big-endian unsigned payload length, a one-byte type, then exactly that many payload bytes. Topics are arbitrary bytes up to 255 bytes. Payloads are limited to 2,048 bytes excluding the header. The old implementation counted the header against its buffer, so use at most 2,045 payload bytes when talking to an original server.

| Type | Payload | Effect |
|---|---|---|
| 1 SUBSCRIBE | topic | Add one subscription; duplicates have no effect |
| 2 REMOVE | topic | Remove one subscription |
| 5 DEREGISTER | empty | Remove all subscriptions, keeping the connection open |
| 7 NOTIFICATION | one-byte topic length, topic, content | Forward the complete frame unchanged to subscribers |

Invalid types or lengths close the connection. The server sends no control replies. The Rust API has changed; compatibility targets the documented wire format, not the old crate API. Historical clients: [Go](https://github.com/aaliang/rqueue-go), [Python](https://github.com/aaliang/rqueue-python), [Node.js](https://github.com/aaliang/rqueue-nodejs).

## Delivery latency and allocation profiling

```sh
cargo build --locked --release --bin server --example profile
# Embedded broker: allocation counts over the delivery interval
./target/release/examples/profile --size 2000 --count 200000
# For timing, run ./target/release/server separately, then:
./target/release/examples/profile --addr 127.0.0.1:6567 --count 1000000 --window 500
./target/release/examples/profile --addr 127.0.0.1:6567 --count 1000000 --window 0
```

Use an isolated server. The driver verifies subscription readiness, then checks the header, topic and sequence of every delivery. The default window pauses the sending thread after each 500 messages until the receiving thread catches up; zero removes pacing. A disconnect fails the run rather than counting writes as deliveries. Use `--size 64` for small messages.

Latency runs from just before the publisher writes to completion of the subscriber's frame read, including queueing. It does not include time paused between windows. Throughput includes those pauses. Compare multiple runs at identical settings. This is one publisher and one subscriber, not a fixed-rate latency test.

Embedded allocation counts include the broker, Tokio, and driver in the same process. Frame and sample buffers are allocated before timing; startup/teardown activity can still contribute. Allocated bytes are cumulative, not peak memory. `--addr` keeps allocator instrumentation out of the broker and omits allocation results.

## Fan-out and runtime comparisons

```sh
cargo build --release --locked --bin server --examples
./target/release/server --current-thread
# In another terminal:
./target/release/examples/fanout --subscribers 1000 --size 64 --count 1000
```

Compare `--current-thread` (routing and I/O on the same thread), `--threads 1` (one worker plus the routing thread) and the default pool. No runtime flag changes the protocol. Each active decoder can cache up to two spare receive buffers, each at most 32 KiB, trading retained memory for fewer allocations. Buffers still referenced by deliveries are not overwritten.

`fanout` waits for a private echo per connection before timing. It checks topic, payload length and sequence on each subscriber. Every `--window` publications (default 250), the publisher waits for the slowest reader. The reported delivery rate counts all copies, not just publications. Compare equal delivery totals by setting `--count` to 100000, 10000 and 1000 for 10, 100 and 1000 subscribers respectively. Check file descriptor limits on both processes; repeated high-connection tests can exhaust local ephemeral ports.

To drive independent topics, run concurrent `profile --addr 127.0.0.1:6567` processes with a different `--topic-id` integer per pair. Use wall time for the entire group to compute aggregate throughput. Separate servers with distinct ports are a comparison for partitioning, not an implementation of in-process sharding.

## Local throughput check

With a fresh release server running, start `./target/release/sink`, wait for `Ready`, then run `./target/release/pusher` in another terminal. Run only one pair at a time.

The sink checks the topic, length and sequence number of six million 2,000-byte messages. It measures from the first received message. Every 500 messages it publishes progress on `bench.progress` before the pusher sends the next batch. This is application-level pacing, not a broker acknowledgment. The result measures one local publisher/subscriber pair, not unpaced peak throughput or a like-for-like comparison to the 2016 benchmark.
