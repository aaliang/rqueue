use rqueue::protocol::{Decoder, Frame};
use std::io;
use tokio::{io::AsyncWriteExt, net::TcpStream};

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut stream = TcpStream::connect("127.0.0.1:6567").await?;
    stream
        .write_all(Frame::subscribe(b"hello")?.bytes())
        .await?;
    stream
        .write_all(Frame::notify(b"hello", b"world")?.bytes())
        .await?;
    let response = Decoder::default()
        .read(&mut stream)
        .await?
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    if response.notification() != Some((&b"hello"[..], &b"world"[..])) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    println!("hello: world");
    Ok(())
}
