use rqueue::protocol::Frame;

pub const COUNT: u64 = 6_000_000;
pub const WINDOW: u64 = 500;
pub const PROGRESS: &[u8] = b"bench.progress";

pub fn progress(count: u64) -> Frame {
    Frame::notify(PROGRESS, &count.to_be_bytes()).unwrap()
}
