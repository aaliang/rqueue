//! Loopback delivery benchmark. See README for measurement boundaries.
use clap::{Parser, ValueEnum};
use rqueue::protocol::Frame;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{
    alloc::System,
    io::{self, BufReader, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[global_allocator]
static ALLOC: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Transport {
    Rqueue,
    Tcp,
    Udp,
}

#[derive(Parser)]
struct Args {
    /// Direct loopback sockets or a brokered TCP pair.
    #[arg(long, value_enum, default_value = "rqueue")]
    transport: Transport,
    #[arg(long, default_value_t = 200_000)]
    count: usize,
    /// Content bytes, including sequence and timestamp (16..=2040).
    #[arg(long, default_value_t = 2000)]
    size: usize,
    /// Deliveries per batch; 0 means unpaced.
    #[arg(long, default_value_t = 500)]
    window: usize,
    /// Run against an external server instead of measuring in-process allocations.
    #[arg(long)]
    addr: Option<std::net::SocketAddr>,
    /// Give concurrent benchmark pairs independent four-byte topics.
    #[arg(long)]
    topic_id: Option<u32>,
}

const TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> io::Result<()> {
    let args = Args::parse();
    let count = args.count;
    assert!(count > 0, "count must be positive");
    assert!((16..=2040).contains(&args.size));
    if args.transport != Transport::Rqueue && args.addr.is_some() {
        return Err(io::Error::other("--addr requires --transport rqueue"));
    }
    let topic = args.topic_id.map_or(*b"perf", u32::to_be_bytes);
    let packet = Frame::notify(&topic, &vec![1; args.size])?.bytes().to_vec();
    if args.transport == Transport::Udp {
        let rx = UdpSocket::bind("127.0.0.1:0")?;
        let tx = UdpSocket::bind("127.0.0.1:0")?;
        tx.connect(rx.local_addr()?)?;
        rx.connect(tx.local_addr()?)?;
        tx.set_write_timeout(Some(TIMEOUT))?;
        rx.set_read_timeout(Some(Duration::from_millis(100)))?;
        return measure(
            &args,
            packet,
            move |buf| {
                if tx.send(buf)? != buf.len() {
                    return Err(io::Error::other("short datagram send"));
                }
                Ok(())
            },
            |buf| rx.recv(buf),
        );
    }
    let runtime;
    let (subscriber, mut publisher) = if args.transport == Transport::Tcp {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let publisher = TcpStream::connect(listener.local_addr()?)?;
        (listener.accept()?.0, publisher)
    } else {
        let address = match args.addr {
            Some(addr) => addr,
            None => {
                runtime = tokio::runtime::Runtime::new()?;
                let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
                let addr = listener.local_addr()?;
                runtime.spawn(rqueue::serve(listener));
                addr
            }
        };
        let mut subscriber = TcpStream::connect(address)?;
        subscriber.set_read_timeout(Some(TIMEOUT))?;
        subscriber.write_all(Frame::subscribe(&topic)?.bytes())?;
        let probe = Frame::notify(&topic, b"ready")?;
        subscriber.write_all(probe.bytes())?;
        let mut echo = vec![0; probe.bytes().len()];
        subscriber.read_exact(&mut echo)?;
        assert_eq!(echo, probe.bytes()[..]);
        (subscriber, TcpStream::connect(address)?)
    };
    subscriber.set_read_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::with_capacity(65536, subscriber);
    publisher.set_nodelay(true)?;
    publisher.set_write_timeout(Some(TIMEOUT))?;
    measure(
        &args,
        packet,
        move |buf| publisher.write_all(buf),
        |buf| {
            reader.read_exact(buf)?;
            Ok(buf.len())
        },
    )
}

fn measure(
    args: &Args,
    mut packet: Vec<u8>,
    mut send: impl FnMut(&[u8]) -> io::Result<()> + Send + 'static,
    mut receive: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<()> {
    let count = args.count;
    let udp = args.transport == Transport::Udp;
    let header = packet[..8].to_vec();
    let len = packet.len();
    let mut received = vec![0; len + usize::from(udp)];
    let mut seen = vec![false; if udp { count } else { 0 }];
    let mut duplicates = 0;
    let mut reordered = 0;
    let mut highest = 0;
    let mut latency = Vec::with_capacity(count);
    let (progress, wait) = mpsc::sync_channel(1);
    let (go, ready) = mpsc::sync_channel::<Instant>(1);
    let window = args.window;
    let sender = thread::spawn(move || -> io::Result<(Duration, usize)> {
        let mut timeouts = 0;
        let start = ready.recv().unwrap();
        for i in 0..count {
            if window != 0 && i != 0 && i % window == 0 {
                let limit = if udp {
                    Duration::from_millis(10)
                } else {
                    TIMEOUT
                };
                loop {
                    match wait.recv_timeout(limit) {
                        Ok(end) if end == i => break,
                        Ok(_) => continue,
                        Err(mpsc::RecvTimeoutError::Timeout) if udp => {
                            timeouts += 1;
                            break;
                        }
                        Err(e) => return Err(io::Error::other(e)),
                    }
                }
            }
            packet[8..16].copy_from_slice(&(i as u64).to_be_bytes());
            packet[16..24].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_be_bytes());
            send(&packet)?;
        }
        Ok((start.elapsed(), timeouts))
    });
    let region = Region::new(ALLOC);
    let start = Instant::now();
    go.send(start).unwrap();
    let mut last = Duration::ZERO;
    while udp || latency.len() < count {
        match receive(&mut received) {
            Ok(n) => assert_eq!(n, len),
            Err(e)
                if udp
                    && matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
            {
                if sender.is_finished() {
                    break;
                }
                continue;
            }
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("delivered {}/{count}: {e}", latency.len()),
                ));
            }
        }
        last = start.elapsed();
        assert_eq!(received[..8], header);
        let i = usize::try_from(u64::from_be_bytes(received[8..16].try_into().unwrap())).unwrap();
        assert!(i < count);
        if udp {
            if seen[i] {
                duplicates += 1;
                continue;
            }
            seen[i] = true;
            reordered += usize::from(i < highest);
            highest = highest.max(i);
        } else {
            assert_eq!(i, latency.len());
        }
        latency.push(
            last.as_nanos() as u64 - u64::from_be_bytes(received[16..24].try_into().unwrap()),
        );
        if window != 0 && i + 1 < count && (i + 1) % window == 0 {
            let _ = progress.try_send(i + 1);
        }
    }
    let (sent, timeouts) = sender.join().unwrap()?;
    let stats = region.change();
    let elapsed = last.max(sent);
    let delivered = latency.len();
    if delivered == 0 {
        return Err(io::Error::other("no deliveries"));
    }
    latency.sort_unstable();
    let us = |p: usize| latency[(p * delivered).div_ceil(1000) - 1] as f64 / 1000.0;
    print!(
        "delivered={delivered} msg/s={:.0} us p50={:.1} p95={:.1} p99={:.1} p99.9={:.1}",
        delivered as f64 / elapsed.as_secs_f64(),
        us(500),
        us(950),
        us(990),
        us(999)
    );
    if udp {
        print!(
            " lost={} duplicates={duplicates} reordered={reordered} window_timeouts={timeouts}",
            count - delivered
        );
    }
    if args.addr.is_none() {
        print!(
            " alloc/msg={:.4} realloc/msg={:.4} allocated_B/msg={:.1} allocations={}",
            stats.allocations as f64 / count as f64,
            stats.reallocations as f64 / count as f64,
            stats.bytes_allocated as f64 / count as f64,
            stats.allocations
        );
    }
    println!();
    Ok(())
}
