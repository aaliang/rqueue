//! Loopback delivery benchmark. See README for measurement boundaries.
use clap::Parser;
use rqueue::protocol::Frame;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{
    alloc::System,
    io::{self, BufReader, Read, Write},
    net::TcpStream,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[global_allocator]
static ALLOC: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Parser)]
struct Args {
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
    let runtime;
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
    let topic = args.topic_id.map_or(*b"perf", u32::to_be_bytes);
    subscriber.write_all(Frame::subscribe(&topic)?.bytes())?;
    let probe = Frame::notify(&topic, b"ready")?;
    subscriber.write_all(probe.bytes())?;
    let mut echo = vec![0; probe.bytes().len()];
    subscriber.read_exact(&mut echo)?;
    assert_eq!(echo, probe.bytes()[..]);
    let mut reader = BufReader::with_capacity(65536, subscriber);
    let mut publisher = TcpStream::connect(address)?;
    publisher.set_nodelay(true)?;
    publisher.set_write_timeout(Some(TIMEOUT))?;
    let mut packet = Frame::notify(&topic, &vec![1; args.size])?.bytes().to_vec();
    let mut received = vec![0; packet.len()];
    let mut latency = Vec::with_capacity(count);
    let (progress, wait) = mpsc::sync_channel(1);
    let (go, ready) = mpsc::sync_channel::<Instant>(1);
    let window = args.window;
    let sender = thread::spawn(move || -> io::Result<()> {
        let start = ready.recv().unwrap();
        for i in 0..count {
            if window != 0 && i != 0 && i % window == 0 {
                wait.recv_timeout(TIMEOUT).map_err(io::Error::other)?;
            }
            packet[8..16].copy_from_slice(&(i as u64).to_be_bytes());
            packet[16..24].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_be_bytes());
            publisher.write_all(&packet)?;
        }
        Ok(())
    });
    let region = Region::new(ALLOC);
    let start = Instant::now();
    go.send(start).unwrap();
    for i in 0..count {
        reader
            .read_exact(&mut received)
            .map_err(|e| io::Error::new(e.kind(), format!("delivered {i}/{count}: {e}")))?;
        let now = start.elapsed().as_nanos() as u64;
        assert_eq!(
            u16::from_be_bytes(received[..2].try_into().unwrap()) as usize,
            received.len() - 3
        );
        assert_eq!(&received[2..4], &[7, 4]);
        assert_eq!(received[4..8], topic);
        assert_eq!(
            u64::from_be_bytes(received[8..16].try_into().unwrap()),
            i as u64
        );
        latency.push(now - u64::from_be_bytes(received[16..24].try_into().unwrap()));
        if window != 0 && i + 1 < count && (i + 1) % window == 0 {
            progress.send(()).map_err(io::Error::other)?;
        }
    }
    let elapsed = start.elapsed();
    let stats = region.change();
    sender.join().unwrap()?;
    latency.sort_unstable();
    let us = |p: usize| latency[(p * count).div_ceil(1000) - 1] as f64 / 1000.0;
    print!(
        "delivered={count} msg/s={:.0} us p50={:.1} p99={:.1} p99.9={:.1}",
        count as f64 / elapsed.as_secs_f64(),
        us(500),
        us(990),
        us(999)
    );
    if args.addr.is_none() {
        print!(
            " alloc/msg={:.4} realloc/msg={:.4} allocated_B/msg={:.1}",
            stats.allocations as f64 / count as f64,
            stats.reallocations as f64 / count as f64,
            stats.bytes_allocated as f64 / count as f64
        );
    }
    println!();
    Ok(())
}
