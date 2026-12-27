# How rqueue delivers a publication

`main` runs one TCP broker. The design favors ordered delivery to active subscribers, bounded queues, and shared payloads. See the [wire format](README.md#original-binary-protocol) and [measurements](BENCHMARKS.md).

## The TCP path on main

1. A connection reader uses the [decoder](src/protocol.rs) to validate and separate frames from the byte stream. A read can contain part of a frame or several frames. When the decoder needs fresh space, it can retain two spare buffers of up to 32 KiB each. It reclaims storage only when outstanding frames no longer need it.
2. The reader submits commands to a 4,096-entry channel. A full channel pauses readers. One [broker](src/lib.rs) owns the subscription table, so routing requires no shared map lock. Commands from a connection stay in order. Across publishers, the order is the order the broker processes them, not a global clock order.
3. A notification looks up its exact topic using borrowed bytes. For every matching connection, the broker queues a reference to the same encoded `Bytes` frame. This avoids copying the payload per subscriber, not the work of visiting each subscriber or copying data into sockets.
4. A writer drains up to 32 ready frames without waiting for a full batch. Vectored writes submit slices together and advance past partial writes. If a subscriber's 1,024-frame outbox fills, the broker disconnects that subscriber rather than blocking all publishers.

Read EOF also ends the connection, discards pending output and removes subscriptions. A successful publisher write is not confirmation of subscriber delivery. Queue limits are per channel, not a process memory limit: connections, topics and subscriptions have no global quota.

The default runtime runs socket work on Tokio workers. `--threads 1` still separates the worker from the routing thread. `--current-thread` runs both on one thread. Scheduling changes how many frames are ready when a writer wakes; no runtime wins every workload.

## Experiments, not server features

**Subscriber-first routing** groups up to 32 consecutive ready notifications from the same publisher on the same topic and visits each subscriber once per group. Control commands and publisher or topic changes break groups. Self-subscriptions use the single-publication path so a publisher disconnected by its own full outbox cannot continue publishing from the batch. The experiment keeps frame-based queue limits.

**Direct UDP** bypasses the broker. Unicast sends a datagram to each receiver; multicast sends one to a group. Replication moves into the OS or network. A receiver can miss, duplicate or reorder messages. The benchmarks use sequence numbers to measure these effects and a local barrier to pace sends, not a delivery guarantee.

## Proposed designs

A hybrid broker could accept publications and manage subscriptions over TCP while sending selected topics over multicast. It would need explicit best-effort semantics, group discovery, pacing, loss reporting and a network that supports multicast. TCP authorization alone cannot restrict multicast reception.

A shared ring could store each publication once with independent subscriber cursors. Before replacing outboxes, define what happens when a writer still references a slot needed by the next publication, and whether lagging readers are disconnected or allowed to skip. Neither design is implemented on `main`.
