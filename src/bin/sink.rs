#[path = "bench/common.rs"]
mod common;
use common::{COUNT, WINDOW, progress};
use rqueue::protocol::{Decoder, Frame};
use std::{io, time::Instant};
use tokio::{io::AsyncWriteExt, net::TcpStream};

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut stream = TcpStream::connect("127.0.0.1:6567").await?;
    let mut decoder = Decoder::default();
    stream.write_all(Frame::subscribe(&[3; 4])?.bytes()).await?;
    let probe = Frame::notify(&[3; 4], b"ready")?;
    stream.write_all(probe.bytes()).await?;
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = stream.split();
    let mut receive = async || {
        decoder
            .read(&mut reader)
            .await?
            .ok_or(io::Error::from(io::ErrorKind::UnexpectedEof))
    };
    if receive().await?.bytes() != probe.bytes() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    println!("Ready; start pusher");
    let mut start = None;
    for sequence in 0..COUNT {
        let frame = receive().await?;
        let started = start.get_or_insert_with(Instant::now);
        let Some(([3, 3, 3, 3], payload)) = frame.notification() else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        if payload.len() != 2000 || payload[..8] != sequence.to_be_bytes() {
            return Err(io::Error::other(format!(
                "bad frame at sequence {sequence}"
            )));
        }
        if (sequence + 1) % WINDOW == 0 {
            writer.write_all(progress(sequence + 1).bytes()).await?;
        }
        if (sequence + 1) % 100_000 == 0 {
            println!(
                "{} received, {:.0} msg/s",
                sequence + 1,
                (sequence + 1) as f64 / started.elapsed().as_secs_f64()
            );
        }
    }
    Ok(())
}
