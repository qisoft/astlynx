//! A stalled server can fill its output queue before reading the next document.
//! Bound stdin writes by the same deadline as response reads.
use std::{
    io::{self, Write},
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

pub(super) fn write_before(
    pipe: &mut (impl Write + AsRawFd),
    mut data: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: the exclusively borrowed writer owns a live descriptor. Only the
    // parent's write end changes mode. The server owns the opposite end.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    while !data.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "server write timed out",
            ));
        }
        match pipe.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(left.min(Duration::from_millis(5)));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[test]
fn stalled_peer_cannot_block_a_large_document() {
    let (mut client, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let data = vec![0; 8 * 1024 * 1024];
    let deadline = Instant::now() + Duration::from_millis(40);
    let error = write_before(&mut client, &data, deadline).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}
