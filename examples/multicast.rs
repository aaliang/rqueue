//! Loopback-only UDP fan-out. See README for pacing and measurement boundaries.
use clap::{Parser, ValueEnum};
use cpu_time::ThreadTime;
use mio::{Events, Interest, Poll, Token};
use rqueue::protocol::Frame;
use socket2::{Domain, Socket, Type};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{
    alloc::System,
    io,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[global_allocator]
static ALLOC: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 192, 0, 1);
const TOPIC: &[u8] = b"load";
const DRAIN: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Transport {
    Unicast,
    Multicast,
}

#[derive(Parser)]
struct Args {
    #[arg(long, value_enum, default_value = "multicast")]
    transport: Transport,
    #[arg(long, default_value_t = 10)]
    subscribers: usize,
    #[arg(long, default_value_t = 1000)]
    count: usize,
    /// Content bytes, including an eight-byte sequence and eight-byte timestamp.
    #[arg(long, default_value_t = 64)]
    size: usize,
    /// Publications per barrier; zero disables pacing.
    #[arg(long, default_value_t = 32)]
    window: usize,
    /// Continue after this many milliseconds if a window loses deliveries.
    #[arg(long, default_value_t = 100)]
    timeout_ms: u64,
}

fn send(socket: &UdpSocket, destinations: &[SocketAddr], packet: &[u8]) -> io::Result<()> {
    for addr in destinations {
        if socket.send_to(packet, addr)? != packet.len() {
            return Err(io::Error::other("short datagram send"));
        }
    }
    Ok(())
}

struct Receipts {
    latencies: Vec<u64>,
    highest: Vec<usize>,
    remaining: Vec<usize>,
    window: usize,
    duplicates: usize,
    reordered: usize,
}

impl Receipts {
    fn new(subscribers: usize, count: usize, window: usize) -> Self {
        Self {
            latencies: vec![u64::MAX; subscribers * count],
            highest: vec![0; subscribers],
            remaining: (0..count)
                .step_by(window)
                .map(|i| subscribers * window.min(count - i))
                .collect(),
            window,
            duplicates: 0,
            reordered: 0,
        }
    }

    // Only the last unique delivery can release a window's barrier.
    fn record(&mut self, id: usize, seq: usize, latency: u64) -> Option<usize> {
        let slot = &mut self.latencies[seq * self.highest.len() + id];
        if *slot != u64::MAX {
            self.duplicates += 1;
            return None;
        }
        *slot = latency;
        self.reordered += usize::from(seq < self.highest[id]);
        self.highest[id] = self.highest[id].max(seq);
        let w = seq / self.window;
        self.remaining[w] -= 1;
        (self.remaining[w] == 0).then_some(w)
    }
}

struct Endpoints {
    publisher: UdpSocket,
    destinations: Vec<SocketAddr>,
    readers: Vec<mio::net::UdpSocket>,
}

fn setup(poll: &Poll, subscribers: usize, multicast: bool) -> io::Result<Endpoints> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    socket.bind(&SocketAddr::from((LOCAL, 0)).into())?;
    if multicast {
        socket.set_multicast_if_v4(&LOCAL)?;
        socket.set_multicast_loop_v4(true)?;
        socket.set_multicast_ttl_v4(0)?;
    }
    let publisher = UdpSocket::from(socket);
    publisher.set_write_timeout(Some(Duration::from_secs(5)))?;
    let source = publisher.local_addr()?;
    let mut destinations = Vec::new();
    let mut sockets = Vec::new();
    let mut port = 0;
    for id in 0..subscribers {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        if multicast {
            socket.set_reuse_address(true)?;
            #[cfg(target_vendor = "apple")]
            socket.set_reuse_port(true)?;
            socket.bind(&SocketAddr::from((GROUP, port)).into())?;
            socket.join_multicast_v4(&GROUP, &LOCAL)?;
        } else {
            socket.bind(&SocketAddr::from((LOCAL, 0)).into())?;
        }
        let rx = UdpSocket::from(socket);
        if !multicast || id == 0 {
            let address = rx.local_addr()?;
            destinations.push(address);
            port = address.port();
        }
        sockets.push(rx);
    }

    let probe = Frame::notify(TOPIC, b"ready")?;
    send(&publisher, &destinations, probe.bytes())?;
    let mut readers = Vec::with_capacity(subscribers);
    let mut buf = [0; 64];
    for (id, rx) in sockets.into_iter().enumerate() {
        rx.set_read_timeout(Some(Duration::from_secs(2)))?;
        let (n, from) = rx
            .recv_from(&mut buf)
            .map_err(|e| io::Error::new(e.kind(), format!("subscriber {id} readiness: {e}")))?;
        if from != source || buf[..n] != probe.bytes()[..] {
            return Err(io::Error::other("invalid readiness probe"));
        }
        rx.set_nonblocking(true)?;
        let mut reader = mio::net::UdpSocket::from_std(rx);
        poll.registry()
            .register(&mut reader, Token(id), Interest::READABLE)?;
        readers.push(reader);
    }
    Ok(Endpoints {
        publisher,
        destinations,
        readers,
    })
}

fn main() -> io::Result<()> {
    let args = Args::parse();
    let Args {
        subscribers,
        count,
        size,
        ..
    } = args;
    if subscribers == 0
        || count == 0
        || !(16..=2040).contains(&size)
        || args.timeout_ms == 0
        || subscribers.checked_mul(count).is_none()
    {
        return Err(io::Error::other(
            "use positive subscribers/count/timeout and size 16..=2040",
        ));
    }
    let window = if args.window == 0 {
        count
    } else {
        args.window.min(count)
    };
    let multicast = args.transport == Transport::Multicast;
    let mut poll = Poll::new()?;
    let Endpoints {
        publisher,
        destinations,
        readers,
    } = setup(&poll, subscribers, multicast)?;
    let source = publisher.local_addr()?;
    let mut events = Events::with_capacity(subscribers);
    let mut packet = Frame::notify(TOPIC, &vec![1; size])?.bytes().to_vec();
    let header = packet[..8].to_vec();
    let mut buf = vec![0; packet.len() + 1];
    let mut receipts = Receipts::new(subscribers, count, window);
    let (ack, progress) = mpsc::sync_channel(count.div_ceil(window));
    let (go, ready) = mpsc::sync_channel::<Instant>(1);
    let sends = count * destinations.len();
    let sender = thread::spawn(move || -> io::Result<_> {
        let start = ready.recv().unwrap();
        let cpu = ThreadTime::now();
        let mut timeouts = 0;
        for seq in 0..count {
            if seq > 0 && seq % window == 0 {
                let deadline = Instant::now() + Duration::from_millis(args.timeout_ms);
                loop {
                    match progress.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(w) if w == seq / window - 1 => break,
                        Ok(_) => continue,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            timeouts += 1;
                            break;
                        }
                        Err(e) => return Err(io::Error::other(e)),
                    }
                }
            }
            packet[8..16].copy_from_slice(&(seq as u64).to_be_bytes());
            packet[16..24].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_be_bytes());
            send(&publisher, &destinations, &packet)?;
        }
        Ok((start.elapsed(), cpu.elapsed(), timeouts))
    });
    let region = Region::new(ALLOC);
    let cpu = ThreadTime::now();
    let start = Instant::now();
    go.send(start).unwrap();
    let mut last = Duration::ZERO;
    loop {
        let draining = sender.is_finished();
        poll.poll(&mut events, Some(DRAIN))?;
        if events.is_empty() && draining {
            break;
        }
        for event in &events {
            let id = event.token().0;
            loop {
                let (n, from) = match readers[id].recv_from(&mut buf) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    result => result?,
                };
                last = start.elapsed();
                if from != source || n != size + 8 || buf[..8] != header {
                    return Err(io::Error::other("unexpected datagram"));
                }
                let seq = u64::from_be_bytes(buf[8..16].try_into().unwrap());
                let sent = u64::from_be_bytes(buf[16..24].try_into().unwrap());
                if seq >= count as u64 || sent > last.as_nanos() as u64 {
                    return Err(io::Error::other("invalid sequence or timestamp"));
                }
                if let Some(w) = receipts.record(id, seq as usize, last.as_nanos() as u64 - sent) {
                    let _ = ack.try_send(w);
                }
            }
        }
    }
    let receiver_cpu = cpu.elapsed();
    let (sent, sender_cpu, timeouts) = sender.join().unwrap()?;
    let stats = region.change();
    let elapsed = last.max(sent).as_secs_f64();
    let expected = count * subscribers;
    receipts.latencies.retain(|&n| n != u64::MAX);
    let verified = receipts.latencies.len();
    let mode = if multicast { "multicast" } else { "unicast" };
    println!(
        "transport={mode} subscribers={subscribers} bytes={size} sends={sends} published/s={:.0} deliveries/s={:.0} verified={verified} lost={} duplicates={} reordered={} window_timeouts={timeouts}",
        count as f64 / elapsed,
        verified as f64 / elapsed,
        expected - verified,
        receipts.duplicates,
        receipts.reordered
    );
    if verified == 0 {
        return Err(io::Error::other("no verified deliveries"));
    }
    receipts.latencies.sort_unstable();
    let us = |p: usize| receipts.latencies[(p * verified).div_ceil(1000) - 1] as f64 / 1000.0;
    println!(
        "us p50={:.1} p95={:.1} p99={:.1} p99.9={:.1} sender_cpu_ns/pub={:.0} receiver_cpu_ns/delivery={:.0} allocations={} reallocations={} allocated_B={}",
        us(500),
        us(950),
        us(990),
        us(999),
        sender_cpu.as_nanos() as f64 / count as f64,
        receiver_cpu.as_nanos() as f64 / verified as f64,
        stats.allocations,
        stats.reallocations,
        stats.bytes_allocated
    );
    Ok(())
}

#[test]
fn only_unique_deliveries_release_barriers() {
    let mut r = Receipts::new(2, 3, 2);
    assert_eq!(r.record(0, 1, 0), None);
    assert_eq!(r.record(0, 1, 1), None);
    assert_eq!(r.record(1, 0, 2), None);
    assert_eq!(r.record(0, 0, 3), None);
    assert_eq!(r.record(1, 2, 4), None);
    assert_eq!(r.record(0, 2, 5), Some(1));
    assert_eq!(r.remaining, [1, 0]);
    assert_eq!(r.record(1, 1, 6), Some(0));
    assert_eq!((r.duplicates, r.reordered), (1, 2));
    assert_eq!(r.latencies, [3, 2, 0, 6, 5, 4]);
}
