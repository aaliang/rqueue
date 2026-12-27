# rqueue measurements

These are local experiments, not capacity guarantees. A publication delivered to 1,000 subscribers counts as 1,000 deliveries. Compare rows within a workload: pacing, subscriber count, runtime, and client design all matter. See the [TCP profiling commands](README.md#delivery-latency-and-allocation-profiling).

## TCP development history

| Change | What we observed | Decision |
|---|---|---|
| Tokio rewrite | The paced six-million-message check verified 301,916 messages/s with 2,000-byte content. | Keep as a correctness and throughput check, not a comparison with 2016. |
| Vectored writes and decoder changes | In three paced one-million-message trials, throughput went from 308k to 505k messages/s and p99 from 611 to 99 µs. | Drain up to 32 ready frames per subscriber write batch. These changes shipped together; the comparison does not isolate either one. |
| Receive-buffer reuse | In-process allocation calls per message fell from 0.0747 without spares to 0.0017, 0.0006 and about 0.0001 with one, two and four spares respectively. Throughput gains varied. | Keep two spares, trading some allocation pressure for less retained memory than four. |
| Drain 32 broker commands without changing routing order | Paced one-to-one throughput fell from 402k to 394k messages/s; 100-subscriber throughput rose from 5.53M to 5.87M deliveries/s. | Reverted. This is distinct from batching socket writes. |
| Runtime scheduling | At 1,000 subscribers, 64 bytes and window 250, macOS median deliveries/s were 0.26M default, 5.00M with one worker, 7.48M on one thread. The default won the unpaced 2,000-byte one-to-one comparison. | Keep `--current-thread` optional. |

## Subscriber-first TCP routing

[Experiment and reproduction steps](https://github.com/aaliang/rqueue/blob/569a50ae9efb25e6f4a869d823b23e4a0f0274db/BENCHMARKS.md) against `7805953`. With 1,000 subscribers, 64-byte content, window 250 and the default runtime, grouping ready publications for each subscriber gave different results by platform:

| Loopback environment | Median verified deliveries/s, baseline → grouped | p99 to last subscriber |
|---|---:|---:|
| macOS ARM64, three pairs of 1,000 publications | 0.30M → 8.28M | 1,006 → 31.9 ms |
| Linux ARM64 Docker VM, five pairs of 5,000 publications | 2.45M → 2.62M | 123 → 125 ms |

The shorter Linux comparison went the other way (3.13M → 2.70M). In separate Linux instrumentation, most writer batches still held one frame. Only the deliberately stalled reader hit the outbox limit in ten overload runs. Keep this branch separate pending mixed-load and native Linux checks.

## Direct transport experiments

Use [the transport snapshot](https://github.com/aaliang/rqueue/tree/9edfed42bac25067d356e806818b4b7a1c5d74ec), not `main`. The commands below assume a separate checkout of that revision. Results are three-run macOS ARM64 loopback medians.

```sh
cargo build --locked --release --example profile --example multicast --example fanout --bin server
for mode in tcp udp rqueue; do
  ./target/release/examples/profile --transport "$mode" --count 100000 --window 500 --size 64
done
```

One-to-one, 100,000 publications per run. Change `--size` to 1200 for the second column. Allocation calls cover both ends and, for rqueue, the embedded broker. They exclude kernel memory and preallocated sample buffers.

| Path | 64 B deliveries/s | 1,200 B deliveries/s | 64 B p99 | Allocation calls/run, 64 B / 1,200 B |
|---|---:|---:|---:|---:|
| Direct TCP | 468,660 | 443,968 | 29.2 µs | 5 / 5 |
| Direct UDP | 464,298 | 400,232 | 65.0 µs | 5 / 5 |
| rqueue TCP | 445,150 | 369,144 | 77.3 µs | 16 / 24 |

Direct UDP did not beat direct TCP in these paced throughput runs. No UDP loss was observed here; that changed under unpaced fan-out.

### Fan-out

```sh
for mode in unicast multicast; do
  ./target/release/examples/multicast --transport "$mode" --subscribers 1000 --count 1000 --size 64 --window 32
done
# Start ./target/release/server separately with default settings for the TCP reference.
./target/release/examples/fanout --subscribers 1000 --count 1000 --size 64 --window 32
```

Verified deliveries/s for 64-byte content and a 32-publication window. UDP uses one polling thread for all receiving sockets. TCP uses Tokio readers and a separate broker with the default worker pool, not subscriber-first routing. These are different end-to-end setups, not a ranking of protocols.

| Subscribers | Publications/run | UDP unicast | UDP multicast | rqueue TCP |
|---:|---:|---:|---:|---:|
| 1 | 100,000 | 308k | 263k | 299k |
| 10 | 10,000 | 316k | 1.02M | 1.76M |
| 100 | 1,000 | 310k | 1.25M | 3.19M |
| 1,000 | 1,000 | 314k | 1.07M | 97k |

At 1,000 subscribers, multicast reduced sender-thread CPU per publication from 3,127 µs to 4.14 µs, but p99 delivery latency increased from 3.46 to 32.8 ms. The OS still replicated datagrams locally. Thread CPU does not capture all that work. All paced deliveries were verified.

In a separate multicast sweep at 1,000 subscribers, window 8 delivered 947k/s at 8.92 ms p99 without observed loss. With `--window 0`, median loss was 42.6% (range 34–66%). Delivery rates count unique arrivals and percentiles exclude missing packets. Never compare send rates alone. The pacing barrier is local benchmark coordination, not a multicast acknowledgment protocol.

## Open comparison: Core NATS

No NATS throughput results yet. Compare a single Core NATS server without JetStream to rqueue TCP, not to the direct UDP driver. Match connected subscribers, one exact subject, payload size, send window, readiness, hardware and CPU budget. Count verified unique deliveries, gaps, slow-consumer errors and disconnects. Report latency and CPU separately for the server and clients. A run that drops messages is not equivalent to a loss-free run.
