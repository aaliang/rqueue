use super::*;
use protocol::Frame;
use tokio::io::AsyncReadExt;
use tokio::time::{Duration, timeout};

#[tokio::test]
async fn short_writes_preserve_every_byte_across_frames() {
    let frames = [
        Bytes::from_static(b"abc"),
        Bytes::from_static(b"defgh"),
        Bytes::from_static(b"ij"),
    ];
    let (mut tx, mut rx) = tokio::io::duplex(4);
    let mut result = Vec::new();
    let send = async {
        write_batch(&mut tx, &frames).await.unwrap();
        tx.shutdown().await.unwrap();
    };
    let ((), received) = tokio::join!(send, rx.read_to_end(&mut result));
    assert_eq!(received.unwrap(), 10);
    assert_eq!(result, b"abcdefghij");
}

#[tokio::test]
async fn full_outbox_disconnects_only_slow_client() {
    let mut broker = Broker::default();
    let mut receivers = Vec::new();
    for id in 0..2 {
        let (outbox, inbox) = mpsc::channel(1);
        let task = tokio::spawn(std::future::pending::<()>()).abort_handle();
        broker.clients.insert(
            id,
            Client {
                topics: HashSet::new(),
                outbox,
                task,
            },
        );
        receivers.push(inbox);
        for topic in [b"a", b"b"] {
            broker.handle(id, Frame::subscribe(topic).unwrap().command());
        }
    }
    for value in [1, 2, 3] {
        let frame = Frame::notify(b"a", &[value]).unwrap();
        let expected = frame.bytes().clone();
        broker.handle(1, frame.command());
        assert_eq!(receivers[1].try_recv().unwrap(), expected);
    }
    assert!(!broker.clients.contains_key(&0));
    assert!(broker.topics.values().all(|ids| ids == &HashSet::from([1])));
    broker.disconnect(1);
    assert!(broker.topics.is_empty());
}

#[tokio::test]
async fn decoder_preserves_in_flight_frames_across_refills() {
    let mut wire = Vec::new();
    for i in 0..240u8 {
        wire.extend_from_slice(Frame::notify(b"a", &[i; 2000]).unwrap().bytes());
    }
    let mut input = wire.as_slice();
    let mut decoder = Decoder::default();
    let mut pinned = Vec::new();
    for i in 0..240u8 {
        let frame = decoder.read(&mut input).await.unwrap().unwrap();
        assert_eq!(frame.notification().unwrap().1, &[i; 2000]);
        if i < 60 && i % 4 == 0 {
            pinned.push((i, frame));
        }
        if i == 120 {
            for (seq, frame) in pinned.drain(..) {
                assert_eq!(frame.notification().unwrap().1, &[seq; 2000]);
            }
        }
    }
    assert!(decoder.read(&mut input).await.unwrap().is_none());
}

#[tokio::test]
async fn frame_boundaries() {
    let max = Frame::notify(&[0; 255], &[1; 1792]).unwrap();
    let mut decoder = Decoder::default();
    let mut input = &max.bytes()[..];
    assert_eq!(
        decoder.read(&mut input).await.unwrap().unwrap().bytes(),
        max.bytes()
    );
    assert!(decoder.read(&mut input).await.unwrap().is_none());
    assert!(Frame::notify(&[0; 255], &[1; 1793]).is_err());
    assert!(Frame::subscribe(&[1; 256]).is_err());
    for mut data in [
        &[0, 1][..],
        &[0, 2, 7, 1],
        &[0, 0, 7],
        &[0, 1, 7, 2],
        &[8, 1, 7],
        &[0, 0, 3],
        &[0, 1, 5, 0],
    ] {
        assert!(Decoder::default().read(&mut data).await.is_err());
    }
}

#[tokio::test]
async fn fragmented_and_coalesced_frames() {
    let mut decoder = Decoder::default();
    let (mut tx, mut rx) = tokio::io::duplex(1);
    let write = async {
        tx.write_all(&[0, 1, 1, 97, 0, 3, 7, 1, 97, 42])
            .await
            .unwrap()
    };
    let read = async {
        assert_eq!(
            &decoder.read(&mut rx).await.unwrap().unwrap().bytes()[..],
            &[0, 1, 1, 97]
        );
        assert_eq!(
            decoder.read(&mut rx).await.unwrap().unwrap().notification(),
            Some((&b"a"[..], &[42][..]))
        );
    };
    tokio::join!(write, read);
}

#[tokio::test]
async fn tcp_fanout_order_and_subscription_changes() {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve(listener));
        let mut stalled = TcpStream::connect(addr).await.unwrap();
        stalled.write_all(&[0, 9, 7, 1]).await.unwrap();
        let mut a = TcpStream::connect(addr).await.unwrap();
        let mut b = TcpStream::connect(addr).await.unwrap();
        let probe = [0, 3, 7, 1, 97, 0];
        let mut buf = [0; 6];
        for socket in [&mut a, &mut b] {
            socket
                .write_all(&[0, 1, 1, 97, 0, 1, 1, 97, 0, 1, 1, 98])
                .await
                .unwrap();
            socket.write_all(&probe).await.unwrap();
            socket.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, probe);
        }
        a.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, probe);
        for i in 1..=100 {
            a.write_all(&[0, 3, 7, 1, 97, i]).await.unwrap();
        }
        for socket in [&mut a, &mut b] {
            for i in 1..=100 {
                socket.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf, [0, 3, 7, 1, 97, i]);
            }
        }
        // A final subscribed publication acts as a barrier for earlier filtered messages.
        a.write_all(&[
            0, 1, 2, 97, 0, 3, 7, 1, 97, 1, 0, 3, 7, 1, 98, 2, 0, 0, 5, 0, 3, 7, 1, 98, 3, 0, 1, 1,
            97, 0, 3, 7, 1, 97, 4,
        ])
        .await
        .unwrap();
        for (topic, value) in [(98, 2), (97, 4)] {
            a.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, [0, 3, 7, 1, topic, value]);
        }
        server.abort();
    })
    .await
    .unwrap();
}
