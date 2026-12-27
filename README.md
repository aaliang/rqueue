# rqueue

rqueue is a small, experimental TCP publish/subscribe broker written in Rust. It runs on one node and forwards each publication to every connection subscribed to its topic, including the publisher if subscribed. The focus is high throughput and low allocation overhead while keeping the original binary wire format.

Delivery is live only: no storage, replay, delivery acknowledgments, or competing consumers.

## Quick start

With a current stable Rust toolchain, from the repository root:

```sh
cargo build --locked --release --bins
./target/release/server
# In another terminal, subscribe, publish, and verify the echo:
./target/release/client
```

The server binds to `127.0.0.1:6567` by default. Use `--host` and `--port` to change the bind address, `--threads N` to set the Tokio worker count, or `--current-thread` to run routing and socket I/O on one thread. The demo client uses the default address. Run `cargo test --locked --all-targets` to check the build and tests.

**Keep it on loopback or a trusted private network.** There is no authentication, TLS, connection limit, idle timeout, or subscription quota.

## Routing and backpressure

One broker task owns the subscription table. It handles commands in order per connection, and subscribers see matching publications in broker order. A subscribe followed by a publish on the same connection needs no sleep. Across connections, wait for a visible synchronization message if subscription readiness matters.

The broker input queue holds 4,096 commands. A full queue slows readers. Each subscriber's outbound queue holds 1,024 frames. When the broker tries to enqueue to a full outbox, it disconnects that subscriber rather than stalling others. Connection termination (including read EOF) discards pending output and clears subscriptions. These limits bound queues, not total process memory.

Routing looks up topics without allocating a key and shares the encoded `Bytes` frame across subscribers without copying its payload. Subscriber writers use vectored I/O for up to 32 ready frames at a time. On `main`, each decoder can also keep up to two spare receive buffers (up to 32 KiB each) to reuse once outstanding frames release them. This reduces allocation pressure but does not make delivery allocation-free.

## Original binary protocol

TCP frames consist of a two-byte big-endian unsigned payload length, a one-byte type, then exactly that many payload bytes. Topics are arbitrary bytes up to 255 bytes. Payloads are limited to 2,048 bytes excluding the header. The old implementation counted the header against its buffer, so use at most 2,045 payload bytes when talking to an original server.

| Type | Payload | Effect |
|---|---|---|
| 1 SUBSCRIBE | topic | Add one subscription; duplicates have no effect |
| 2 REMOVE | topic | Remove one subscription |
| 5 DEREGISTER | empty | Remove all subscriptions, keeping the connection open |
| 7 NOTIFICATION | one-byte topic length, topic, content | Forward the complete frame unchanged to subscribers |

Invalid types or lengths close the connection. The server sends no control replies. The Rust API has changed; compatibility targets the documented wire format, not the old crate API. Historical clients: [Go](https://github.com/aaliang/rqueue-go), [Python](https://github.com/aaliang/rqueue-python), [Node.js](https://github.com/aaliang/rqueue-nodejs).

## UDP fan-out experiment

`examples/multicast.rs` compares direct UDP unicast and IPv4 multicast on loopback. It does **not** change the TCP broker. The sender uses `127.0.0.1` and, for multicast, group `239.192.0.1` with an ephemeral port and TTL 0. Each subscriber owns a socket and must receive a probe before timing starts. The host must support multicast on loopback and allow enough open files for all sockets.

```sh
cargo build --locked --release --example multicast --example fanout --bin server
for mode in unicast multicast; do
  ./target/release/examples/multicast --transport "$mode" \
    --subscribers 1000 --count 1000 --size 64 --window 32
done
# TCP reference: start ./target/release/server in another terminal first.
./target/release/examples/fanout --subscribers 1000 --count 1000 --size 64 --window 32
```

- UDP sends the same notification format to each endpoint. `--size` is content bytes (16–2,040), including the sequence and timestamp. Multicast sends once per publication, not once per subscriber. A single polling thread reads all UDP sockets. TCP goes through the broker and uses Tokio readers, so the rates compare complete setups, not just protocols.
- Every `--window` publications, the sender waits for all unique deliveries in that window or `--timeout-ms` (default 100 ms), then continues without retransmission. This is benchmark pacing, not a multicast guarantee. Use `--window 0` to remove it. The receiver stops after an idle 100 ms poll following sender completion. `lost` counts missing subscriber/sequence pairs at that point. A timeout alone doesn't imply permanent loss.
- Rates exclude the final idle drain and count unique deliveries only. Latency runs from before the first send of each publication through receipt on each socket. Only received copies contribute percentiles. Sample storage costs eight bytes per expected delivery, allocated before timing. Allocation counters cover both threads, not kernel memory. Thread CPU excludes work performed elsewhere by the OS.

In three-run macOS ARM64 loopback medians with the settings above, UDP unicast delivered 314k/s and multicast 1.07M/s, with p99 latency of 3.46 ms and 32.80 ms respectively. Neither lost deliveries in these paced runs. In a separate multicast window sweep, `--window 8` delivered 947k/s at 8.92 ms p99 with no observed loss, while unpaced runs missed 34–66% of expected deliveries. These are local benchmark results, not a measure of physical network replication.

## Delivery latency and allocation profiling

On `perf/transports`, `profile` can compare direct loopback TCP and UDP with the embedded TCP broker. This is a benchmark option, not UDP support in the server. Direct modes bypass the broker and use the same notification frames (eight header/topic bytes in addition to `--size`).

```sh
cargo build --locked --release --example profile
for mode in tcp udp rqueue; do
  ./target/release/examples/profile --transport "$mode" --size 64 --count 100000 --window 500
done
```

UDP sends one frame per datagram. The driver counts unique sequences, duplicates, missing sequences and out-of-order arrivals (new sequences below the highest seen). A window ends when its final sequence arrives or the sender times out after 10 ms; `--window 0` disables that wait. The receiver drains until a 100 ms read timeout after sending finishes. Throughput counts unique deliveries through the later of the final send or receive, excluding the idle drain. Latency percentiles include only delivered messages. Allocation ratios divide by attempted messages and exclude kernel memory. Use `--addr` only with `rqueue` (the default).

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

The `fanout` tool and `--current-thread` mode are on `main` and are not in the `v0.2.0` tag. Build from `main` to reproduce this comparison:

```sh
cargo build --locked --release --bin server --example fanout --example profile
./target/release/server --current-thread
# In another terminal:
./target/release/examples/fanout --subscribers 1000 --size 64 --count 1000
```

`fanout` verifies readiness before timing, then checks topic, payload length, and sequence on every subscriber. Every `--window` publications (default 250), the publisher waits for the slowest reader. One publication to 1,000 subscribers counts as 1,000 deliveries. Check file descriptor limits on both processes; repeated high-connection tests can exhaust local ephemeral ports.

In three macOS loopback runs with 1,000 subscribers, 64-byte payloads, and one million verified deliveries per run, median delivery rates were **0.26M/s** with the default worker pool, **5.00M/s** with `--threads 1`, and **7.48M/s** with `--current-thread`. The client and server ran on the same machine. This is a high-fan-out comparison, not a general runtime ranking: for one publisher and one subscriber, the default pool had higher throughput than current-thread in the unpaced 2,000-byte test.

To drive independent topics, run concurrent `profile --addr 127.0.0.1:6567` processes with a different `--topic-id` integer per pair. Use wall time for the entire group to compute aggregate throughput. Separate servers with distinct ports are a comparison for partitioning, not an implementation of in-process sharding.

## Local throughput check

With a fresh release server running, start `./target/release/sink`, wait for `Ready`, then run `./target/release/pusher` in another terminal. Run only one pair at a time.

The sink checks the topic, length and sequence number of six million 2,000-byte messages. It measures from the first received message. Every 500 messages it publishes progress on `bench.progress` before the pusher sends the next batch. This is application-level pacing, not a broker acknowledgment. The result measures one local publisher/subscriber pair, not unpaced peak throughput or a like-for-like comparison to the 2016 benchmark.

## Project status

- [`v0.1.0`](https://github.com/aaliang/rqueue/tree/v0.1.0) preserves the original 2016 implementation.
- [`v0.2.0`](https://github.com/aaliang/rqueue/tree/v0.2.0) is the Tokio rewrite with bounded queues, shared frames, and vectored writes.
- `main` adds receive-buffer reuse, the opt-in single-threaded runtime, and fan-out benchmarks.

Next: test subscriber-first routing, which queues consecutive publications together for each subscriber so writers have more frames ready per write. The prototype showed promise on macOS, but it is not in `main` or a release. Before merging, verify ordering, slow-subscriber behavior, and tail latency under mixed workloads, including on Linux.
