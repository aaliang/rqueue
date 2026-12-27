//! Measure verified deliveries, with a barrier at the slowest subscriber per window.
use clap::Parser;
use rqueue::protocol::{Decoder, Frame};
use std::{
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::mpsc, task::JoinSet, time::timeout};

#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "127.0.0.1:6567")]
    addr: SocketAddr,
    #[arg(long, default_value_t = 10)]
    subscribers: usize,
    #[arg(long, default_value_t = 1000)]
    count: usize,
    #[arg(long, default_value_t = 64)]
    size: usize,
    #[arg(long, default_value_t = 250)]
    window: usize,
    /// Record first and last delivery latency and spread for each publication.
    #[arg(long)]
    latency: bool,
}

const TOPIC: &[u8] = b"load";

#[tokio::main]
async fn main() -> io::Result<()> {
    let Args {
        addr,
        subscribers,
        count,
        size,
        window,
        latency,
    } = Args::parse();
    assert!(subscribers > 0 && count > 0 && window > 0 && (8..=2040).contains(&size));
    let clock = Instant::now();
    let mut readers = JoinSet::new();
    let (tx, mut rx) = mpsc::channel(subscribers);
    for id in 0..subscribers {
        let mut stream = TcpStream::connect(addr).await?;
        stream.set_nodelay(true)?;
        let private = (id as u64).to_be_bytes();
        stream.write_all(Frame::subscribe(TOPIC)?.bytes()).await?;
        stream
            .write_all(Frame::subscribe(&private)?.bytes())
            .await?;
        let probe = Frame::notify(&private, b"ready")?;
        stream.write_all(probe.bytes()).await?;
        let mut decoder = Decoder::default();
        let echo = timeout(Duration::from_secs(5), decoder.read(&mut stream))
            .await??
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        assert_eq!(echo.bytes(), probe.bytes());
        let tx = tx.clone();
        readers.spawn(async move {
            let mut arrivals = latency.then(|| Vec::with_capacity(count));
            for i in 0..count {
                let frame = decoder
                    .read(&mut stream)
                    .await?
                    .ok_or_else(|| io::Error::other(format!("subscriber {id} closed at {i}")))?;
                if let Some(arrivals) = &mut arrivals {
                    arrivals.push(clock.elapsed().as_nanos() as u64);
                }
                let (topic, data) = frame.notification().ok_or(io::ErrorKind::InvalidData)?;
                if topic != TOPIC || data.len() != size || data[..8] != (i as u64).to_be_bytes() {
                    return Err(io::Error::other(format!(
                        "subscriber {id} invalid frame {i}"
                    )));
                }
                if (i + 1) % window == 0 && i + 1 < count {
                    tx.send(()).await.unwrap();
                }
            }
            Ok::<_, io::Error>(arrivals)
        });
    }
    drop(tx);
    let mut publisher = TcpStream::connect(addr).await?;
    publisher.set_nodelay(true)?;
    let mut packet = Frame::notify(TOPIC, &vec![1; size])?.bytes().to_vec();
    let mut sent = latency.then(|| Vec::with_capacity(count));
    let start = Instant::now();
    for i in 0..count {
        if i != 0 && i % window == 0 {
            for _ in 0..subscribers {
                tokio::select! {
                    Some(done) = readers.join_next() => { done??; },
                    ack = timeout(Duration::from_secs(10),rx.recv()) => { ack?.ok_or(io::ErrorKind::UnexpectedEof)?; }
                }
            }
        }
        packet[8..16].copy_from_slice(&(i as u64).to_be_bytes());
        if let Some(sent) = &mut sent {
            sent.push(clock.elapsed().as_nanos() as u64);
        }
        publisher.write_all(&packet).await?;
    }
    let mut samples = Vec::new();
    while let Some(done) = timeout(Duration::from_secs(10), readers.join_next()).await? {
        if let Some(arrivals) = done?? {
            samples.push(arrivals);
        }
    }
    let rate = count as f64 / start.elapsed().as_secs_f64();
    println!(
        "subscribers={subscribers} bytes={size} published/s={rate:.0} deliveries/s={:.0} verified={}",
        rate * subscribers as f64,
        count * subscribers
    );
    if let Some(sent) = sent {
        assert_eq!(samples.len(), subscribers);
        report_latency(&sent, &samples);
    }
    Ok(())
}

fn report_latency(sent: &[u64], samples: &[Vec<u64>]) {
    let mut first = vec![u64::MAX; sent.len()];
    let mut last = vec![0; sent.len()];
    for arrivals in samples {
        for (i, &arrival) in arrivals.iter().enumerate() {
            let latency = arrival - sent[i];
            first[i] = first[i].min(latency);
            last[i] = last[i].max(latency);
        }
    }
    let mut spread: Vec<_> = first.iter().zip(&last).map(|(a, b)| b - a).collect();
    for (label, times) in [
        ("first", &mut first),
        ("last", &mut last),
        ("spread", &mut spread),
    ] {
        times.sort_unstable();
        let us = |p: usize| times[(p * times.len()).div_ceil(1000) - 1] as f64 / 1000.0;
        println!(
            "{label}_us p50={:.1} p99={:.1} p99.9={:.1}",
            us(500),
            us(990),
            us(999)
        );
    }
}
