# Subscriber-first routing benchmarks

**Phase 1 result:** Subscriber-first routing substantially improved high fan-out on macOS. The Linux ARM64 VM showed much smaller and less consistent changes. Both variants isolated the intentionally stalled reader in the overload test. This is branch work, not released performance.

## Setup

- Baseline: `main` at [`7805953`](https://github.com/aaliang/rqueue/commit/7805953f62392fdc4073d13cc496cc0e7d568b77), with publication-first routing. Candidate: `perf/subscriber-first`, which groups up to 32 already-queued publications from the same publisher and topic. Neither build waits for a batch to fill.
- Client and server ran as separate processes on loopback with the default Tokio worker pool. macOS was the ARM64 host; Linux was an ARM64 Docker Desktop VM on that host, not a native Linux machine. Both environments reported 15 logical CPUs. Each pair used the same toolchain and driver on its platform.
- One publisher and 1,000 subscribers unless noted. A delivery is one copy of a publication to one subscriber. The driver verifies subscription readiness and every delivery's topic, length, and sequence. It waits for all subscribers after each window.

## Throughput and latency

In each cell, **baseline → subscriber-first**. Rates and p99 values are medians across runs. Latency is measured from just before the publisher writes to completion of frame decoding on the client. First and last refer to the earliest and latest delivery of each publication; spread is their difference for that publication.

| Platform | Payload | Publications/run | Window | Paired runs | Deliveries/s | First p99 (ms) | Last p99 (ms) | Spread p99 (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| macOS | 64 B | 1,000 | 250 | 3 | 0.30M → 8.28M | 377 → 28.5 | 1,006 → 31.9 | 732 → 6.2 |
| macOS | 2,000 B | 1,000 | 250 | 3 | 0.29M → 0.65M | 279 → 326 | 1,021 → 659 | 811 → 625 |
| macOS | 64 B | 250 | 1 | 3 | 0.285M → 0.282M | 0.914 → 0.866 | 4.17 → 3.98 | 3.48 → 3.48 |
| Linux VM | 64 B | 1,000 | 250 | 3 | 3.13M → 2.70M | 118 → 103 | 120 → 104 | 6.0 → 5.0 |
| Linux VM | 64 B | 5,000 | 250 | 5 | 2.45M → 2.62M | 121 → 124 | 123 → 125 | 4.85 → 4.84 |
| Linux VM | 2,000 B | 1,000 | 250 | 3 | 2.79M → 3.06M | 105 → 98.5 | 107 → 99.8 | 6.86 → 8.30 |
| Linux VM | 64 B | 250 | 1 | 3 | 0.99M → 1.03M | 0.129 → 0.119 | 1.43 → 1.44 | 1.34 → 1.34 |

To reproduce, build the server at each revision (`cargo build --locked --release --bin server`), then run each build separately with no runtime flags. Build the benchmark driver from this branch (`cargo build --locked --release --example fanout`) and use the same driver for both servers:

```sh
./target/release/examples/fanout --addr 127.0.0.1:6567 \
  --subscribers 1000 --size 64 --count 1000 --window 250 --latency
```

Alternate the order of the server builds across runs. Use the table's payload, publication count, and window for the other cases. A macOS setup attempt hit local ephemeral port exhaustion; the last sparse pair was rerun after ports cleared.

## Linux VM writer batches

Separate instrumented builds counted the size of each `recv_many` batch in subscriber writers. These are batches handed to the socket writer, not kernel syscall counts. Readiness probes were subtracted and frame totals were checked against the client's verified counts. The workload used a 250-publication window and five paired runs per payload; no subscribers were disconnected. Values are medians of the per-run metrics.

| Payload | Publications/run | Mean frames/batch | Single-frame batches | Deliveries/s |
|---|---:|---:|---:|---:|
| 64 B | 5,000 | 1.93 → 2.02 | 89.0% → 88.5% | 2.29M → 2.42M |
| 2,000 B | 2,500 | 2.22 → 2.61 | 84.1% → 82.3% | 2.55M → 2.59M |

The candidate still sent most writer batches one frame at a time. The throughput differences were small relative to run-to-run variation. These diagnostic runs did not enable `--latency` and should not be pooled with the latency results above.

## Linux VM overload isolation

Five paired runs sent 6,000 publications of 2,000 bytes. The publisher waited every 64 publications for 32 healthy subscribers. Two additional readers on the same topic used 16 KiB requested TCP receive buffers. One stopped reading after its readiness probe. The other resumed after publication 768, caught up while the publisher paused, and then joined the healthy readers' pacing barrier.

- In all ten runs, only the reader that stayed stalled was disconnected for a full outbox. The first rejected sequence (zero-based) was 2,211–2,240 on the baseline (median 2,231) and 2,220–2,240 on the candidate (median 2,235).
- The 32 healthy readers verified all 192,000 deliveries per run. The recovering reader verified all 6,000. The stalled reader received an ordered prefix and an EOF partway through the next frame, consistent with the broker aborting the connection.

This checks one paused-reader and one indefinitely stalled-reader scenario, not all borderline slow consumers or mixed-topic workloads. Before merging, repeat on native Linux and instrument both the broker's group sizes and the writers' batch sizes to distinguish small input groups from batches that are drained before they can accumulate.
