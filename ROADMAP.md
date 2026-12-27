# Roadmap

The goal is a small, high-throughput Rust messaging engine with predictable memory use and low tail latency. Zero steady-state application allocations on the delivery path is a target, not a claim. See [architecture](ARCHITECTURE.md) and [benchmark evidence](BENCHMARKS.md).

| Phase | Status | Next decision |
|---|---|---|
| 1. TCP routing | Buffer reuse and runtime controls on `main`; subscriber-first routing measured separately | Check mixed publishers, subscription churn, fairness, writer batch sizes and slow consumers on native Linux before changing routing. |
| 2. Transports | Direct TCP, UDP and multicast measured on an experimental branch | Compare brokered TCP with Core NATS and a ZeroMQ proxy. Test rate-paced TCP ingress to multicast egress on a supported network, measuring loss as well as latency. |
| 3. Memory | Planned | Compare shared ring cursors with per-subscriber outboxes. Require safe buffer reuse and explicit handling of readers that fall behind. |
| 4. Multicore | Planned | Profile independent topics before sharding. Measure CPU per delivery and cross-core overhead as well as throughput. |
| 5. Hardening | Planned | Define resource limits, slow-consumer metrics, security boundaries and repeatable regression checks before recommending wider deployment. |

For now, persistence, replay, clustering, consensus, exactly-once delivery and a custom reliable UDP protocol are out of scope. Experiments do not change the wire contract or imply a release date.
