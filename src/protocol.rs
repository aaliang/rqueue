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

pub struct Decoder {
    buf: BytesMut,
    spares: Vec<BytesMut>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            buf: BytesMut::with_capacity(8192),
            spares: Default::default(),
        }
    }
}

impl Decoder {
    fn refill(&mut self) {
        // Published frames can still reference the current allocation. Reuse only
        // uniquely owned storage, keeping at most two spares per connection.
        if self.buf.try_reclaim(4096) {
            return;
        }
        let mut next = if let Some(i) = self.spares.iter_mut().position(|b| b.try_reclaim(8192)) {
            self.spares.swap_remove(i)
        } else {
            BytesMut::with_capacity(32 * 1024)
        };
        next.extend_from_slice(&self.buf);
        self.buf.clear();
        if self.spares.len() < 2 {
            self.spares.push(std::mem::replace(&mut self.buf, next));
        } else {
            self.buf = next;
        }
    }

    pub async fn read(
        &mut self,
        input: &mut (impl AsyncRead + Unpin),
    ) -> io::Result<Option<Frame>> {
        loop {
            if self.buf.len() >= HEADER {
                let size = u16::from_be_bytes([self.buf[0], self.buf[1]]) as usize;
                let valid = match self.buf[2] {
                    SUBSCRIBE | REMOVE => size <= 255,
                    DEREGISTER => size == 0,
                    NOTIFICATION => (1..=MAX_PAYLOAD).contains(&size),
                    _ => false,
                };
                if !valid {
                    return Err(ErrorKind::InvalidData.into());
                }
                let end = HEADER + size;
                if self.buf.len() >= end {
                    if self.buf[2] == NOTIFICATION && self.buf[3] as usize >= size {
                        return Err(ErrorKind::InvalidData.into());
                    }
                    return Ok(Some(Frame(self.buf.split_to(end).freeze())));
                }
            }
            if self.buf.capacity() == self.buf.len() {
                self.refill();
            }
            if input.read_buf(&mut self.buf).await? == 0 {
                return if self.buf.is_empty() {
                    Ok(None)
                } else {
                    Err(ErrorKind::UnexpectedEof.into())
                };
            }
        }
    }
}
