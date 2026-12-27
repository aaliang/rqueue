#![forbid(unsafe_code)]

pub mod protocol;
#[cfg(test)]
mod tests;

use bytes::Bytes;
use protocol::{Command, Decoder};
use std::collections::{HashMap, HashSet};
use std::io;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

type Id = u64;
const OUTBOX: usize = 1024;

struct Client {
    topics: HashSet<Vec<u8>>,
    outbox: mpsc::Sender<Bytes>,
    task: AbortHandle,
}

#[derive(Default)]
struct Broker {
    clients: HashMap<Id, Client>,
    topics: HashMap<Vec<u8>, HashSet<Id>>,
}

impl Broker {
    fn unsubscribe(&mut self, id: Id, topic: &[u8]) {
        if let Some(ids) = self.topics.get_mut(topic) {
            ids.remove(&id);
            if ids.is_empty() {
                self.topics.remove(topic);
            }
        }
    }

    fn clear(&mut self, id: Id) {
        if let Some(client) = self.clients.get_mut(&id) {
            for topic in std::mem::take(&mut client.topics) {
                self.unsubscribe(id, &topic);
            }
        }
    }

    fn disconnect(&mut self, id: Id) {
        self.clear(id);
        if let Some(client) = self.clients.remove(&id) {
            client.task.abort();
        }
    }

    fn handle(&mut self, id: Id, command: Command) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        match command {
            Command::Subscribe(topic) => {
                if client.topics.insert(topic.to_vec()) {
                    self.topics.entry(topic.to_vec()).or_default().insert(id);
                }
            }
            Command::Remove(topic) => {
                client.topics.remove(&topic[..]);
                self.unsubscribe(id, &topic);
            }
            Command::Deregister => self.clear(id),
            Command::Publish(frame) => {
                let (topic, _) = frame.notification().expect("validated publication");
                let Some(ids) = self.topics.get(topic) else {
                    return;
                };
                let mut slow = Vec::new();
                for &subscriber in ids {
                    if self.clients[&subscriber]
                        .outbox
                        .try_send(frame.bytes().clone())
                        .is_err()
                    {
                        slow.push(subscriber);
                    }
                }
                for subscriber in slow {
                    self.disconnect(subscriber);
                }
            }
        }
    }
}

// Queue EOF behind the client's last publication, even when the peer closes immediately.
type Event = (Id, Option<Command>);

const BATCH: usize = 32;

async fn write_batch(writer: &mut (impl AsyncWrite + Unpin), frames: &[Bytes]) -> io::Result<()> {
    if let [frame] = frames {
        return writer.write_all(frame).await;
    }
    let mut slices = [io::IoSlice::new(&[]); BATCH];
    for (slice, frame) in slices.iter_mut().zip(frames) {
        *slice = io::IoSlice::new(frame);
    }
    let mut pending = &mut slices[..frames.len()];
    while !pending.is_empty() {
        let n = writer.write_vectored(pending).await?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        io::IoSlice::advance_slices(&mut pending, n);
    }
    Ok(())
}

async fn connection(
    id: Id,
    mut socket: TcpStream,
    events: mpsc::Sender<Event>,
    mut outbox: mpsc::Receiver<Bytes>,
) {
    let (mut reader, mut writer) = socket.split();
    let read = async {
        let mut decoder = Decoder::default();
        while let Ok(Some(frame)) = decoder.read(&mut reader).await {
            if events.send((id, Some(frame.command()))).await.is_err() {
                break;
            }
        }
    };
    let write = async {
        let mut frames = Vec::new();
        while outbox.recv_many(&mut frames, BATCH).await != 0 {
            if write_batch(&mut writer, &frames).await.is_err() {
                break;
            }
            frames.clear();
        }
    };
    tokio::select! { _ = read => (), _ = write => () }
    let _ = events.send((id, None)).await;
}

pub async fn serve(listener: TcpListener) -> io::Result<()> {
    let mut broker = Broker::default();
    let mut connections = JoinSet::new();
    let (tx, mut rx) = mpsc::channel::<Event>(4096);
    let mut id = 0;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                if socket.set_nodelay(true).is_err() { continue; }
                id += 1;
                let (outbox, inbox) = mpsc::channel(OUTBOX);
                let task = connections.spawn(connection(id, socket, tx.clone(), inbox));
                broker.clients.insert(id, Client { topics: HashSet::new(), outbox, task });
            }
            Some((id, command)) = rx.recv() => match command {
                Some(cmd) => broker.handle(id, cmd),
                None => broker.disconnect(id),
            },
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result && error.is_panic() { return Err(io::Error::other(error)); }
            }
        }
    }
}
