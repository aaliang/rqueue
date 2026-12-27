use bytes::{BufMut, Bytes, BytesMut};
use std::io::{self, ErrorKind};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const MAX_PAYLOAD: usize = 2048;
const HEADER: usize = 3;
const SUBSCRIBE: u8 = 1;
const REMOVE: u8 = 2;
const DEREGISTER: u8 = 5;
const NOTIFICATION: u8 = 7;

#[derive(Debug)]
pub struct Frame(Bytes);

impl Frame {
    pub fn subscribe(topic: &[u8]) -> io::Result<Self> {
        Self::build(SUBSCRIBE, topic, &[])
    }

    pub fn notify(topic: &[u8], content: &[u8]) -> io::Result<Self> {
        Self::build(NOTIFICATION, topic, content)
    }

    fn build(kind: u8, topic: &[u8], content: &[u8]) -> io::Result<Self> {
        if topic.len() > 255 || content.len() > MAX_PAYLOAD {
            return Err(ErrorKind::InvalidInput.into());
        }
        let size = topic.len() + content.len() + usize::from(kind == NOTIFICATION);
        if size > MAX_PAYLOAD {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut buf = BytesMut::with_capacity(HEADER + size);
        buf.put_u16(size as u16);
        buf.put_u8(kind);
        if kind == NOTIFICATION {
            buf.put_u8(topic.len() as u8);
        }
        buf.extend_from_slice(topic);
        buf.extend_from_slice(content);
        Ok(Self(buf.freeze()))
    }

    pub fn bytes(&self) -> &Bytes {
        &self.0
    }

    pub fn notification(&self) -> Option<(&[u8], &[u8])> {
        (self.0[2] == NOTIFICATION).then(|| self.0[4..].split_at(self.0[3] as usize))
    }

    pub(crate) fn command(self) -> Command {
        match self.0[2] {
            SUBSCRIBE => Command::Subscribe(self.0.slice(HEADER..)),
            REMOVE => Command::Remove(self.0.slice(HEADER..)),
            DEREGISTER => Command::Deregister,
            NOTIFICATION => Command::Publish(self),
            _ => unreachable!(),
        }
    }
}

pub(crate) enum Command {
    Subscribe(Bytes),
    Remove(Bytes),
    Deregister,
    Publish(Frame),
}

#[derive(Default)]
pub struct Decoder(BytesMut);

impl Decoder {
    pub async fn read(
        &mut self,
        input: &mut (impl AsyncRead + Unpin),
    ) -> io::Result<Option<Frame>> {
        loop {
            if self.0.len() >= HEADER {
                let size = u16::from_be_bytes([self.0[0], self.0[1]]) as usize;
                let valid = match self.0[2] {
                    SUBSCRIBE | REMOVE => size <= 255,
                    DEREGISTER => size == 0,
                    NOTIFICATION => (1..=MAX_PAYLOAD).contains(&size),
                    _ => false,
                };
                if !valid {
                    return Err(ErrorKind::InvalidData.into());
                }
                let end = HEADER + size;
                if self.0.len() >= end {
                    if self.0[2] == NOTIFICATION && self.0[3] as usize >= size {
                        return Err(ErrorKind::InvalidData.into());
                    }
                    return Ok(Some(Frame(self.0.split_to(end).freeze())));
                }
            }
            if self.0.capacity() == self.0.len() {
                // Grow only when a frame straddles buffers, not for every idle connection.
                self.0
                    .reserve(if self.0.is_empty() { 8192 } else { 32 * 1024 });
            }
            if input.read_buf(&mut self.0).await? == 0 {
                return if self.0.is_empty() {
                    Ok(None)
                } else {
                    Err(ErrorKind::UnexpectedEof.into())
                };
            }
        }
    }
}
