#[path = "bench/common.rs"]
mod common;
use common::{COUNT, PROGRESS, WINDOW, progress};
use rqueue::protocol::{Decoder, Frame};
use std::{io, time::Duration};
use tokio::{io::AsyncWriteExt, net::TcpStream, time::timeout};

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut stream = TcpStream::connect("127.0.0.1:6567").await?;
    stream.set_nodelay(true)?;
    stream
        .write_all(Frame::subscribe(PROGRESS)?.bytes())
        .await?;
    let mut decoder = Decoder::default();
    let mut payload = [1; 2000];
    for sequence in 0..COUNT {
        payload[..8].copy_from_slice(&sequence.to_be_bytes());
        stream
            .write_all(Frame::notify(&[3; 4], &payload)?.bytes())
            .await?;
        let count = sequence + 1;
        if count % WINDOW == 0 {
            let ack = timeout(Duration::from_secs(5), decoder.read(&mut stream))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no progress from sink"))??
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            if ack.bytes() != progress(count).bytes() {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
    Ok(())
}
