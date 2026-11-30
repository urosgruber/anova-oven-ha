//! The end of an oven connection.
//!
//! After its close frame the oven waits for the end of the TCP connection,
//! without a time limit, and only then connects again. On bad Wi-Fi the end
//! (FIN) can be lost. When the process has dropped the socket, the kernel
//! soon stops sending it again, and the oven then stays offline until its
//! Wi-Fi is restarted. So the socket is kept until the oven has closed its
//! side too, and the end goes out only once the oven has everything before
//! it.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

/// How long each of the two steps in [`linger`] may take, and how long data
/// may stay unacknowledged before the kernel ends a connection.
pub(super) const LIMIT: Duration = Duration::from_secs(15 * 60);

/// The longest gap between two retries of lost data. The kernel's default
/// doubles the gap each time, up to 2 minutes.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) const RETRY_GAP: Duration = Duration::from_secs(3);

/// `TCP_RTO_MAX_MS` of `linux/tcp.h`, not in the libc crate.
#[cfg(target_os = "linux")]
pub(super) const TCP_RTO_MAX_MS: libc::c_int = 44;

/// How often [`linger`] looks at the unacknowledged data.
const POLL: Duration = Duration::from_millis(200);

/// Wait until `unacked` is false, send the end of the connection, and wait
/// for the oven to close its side.
pub(super) async fn linger<S>(mut stream: S, unacked: impl Fn(&S) -> bool)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let deadline = Instant::now() + LIMIT;
    let mut buf = [0u8; 1024];
    while unacked(&stream) && Instant::now() < deadline {
        // A read also notices a connection that has ended in an error.
        match tokio::time::timeout(POLL, stream.read(&mut buf)).await {
            Err(_) | Ok(Ok(1..)) => {}
            Ok(Ok(0)) | Ok(Err(_)) => break,
        }
    }
    let shutdown = tokio::time::timeout(Duration::from_secs(5), stream.shutdown()).await;
    if !matches!(shutdown, Ok(Ok(()))) {
        return;
    }
    let deadline = Instant::now() + LIMIT;
    while let Ok(Ok(1..)) = tokio::time::timeout_at(deadline, stream.read(&mut buf)).await {}
}

/// Retry lost data at most [`RETRY_GAP`] apart, for [`LIMIT`]. Returns
/// whether the gap is capped; the kernel can do it from Linux 6.15.
#[cfg(target_os = "linux")]
pub(super) fn set_retry_options(tcp: &TcpStream) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;

    let set = |option: libc::c_int, value: Duration| {
        let value = value.as_millis() as libc::c_int;
        // SAFETY: the pointer is valid for the size given, during the call.
        let rc = unsafe {
            libc::setsockopt(
                tcp.as_raw_fd(),
                libc::IPPROTO_TCP,
                option,
                (&raw const value).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    // First: without it, a capped gap makes the kernel give up in less
    // than a minute, because its limit is a number of retries.
    set(libc::TCP_USER_TIMEOUT, LIMIT)?;
    Ok(set(TCP_RTO_MAX_MS, RETRY_GAP).is_ok())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn set_retry_options(_tcp: &TcpStream) -> std::io::Result<bool> {
    Ok(false)
}

/// Whether the oven has not yet acknowledged everything sent to it.
#[cfg(target_os = "linux")]
pub(super) fn unacked(tcp: &TcpStream) -> bool {
    use std::os::fd::AsRawFd;

    let mut bytes: libc::c_int = 0;
    // SAFETY: SIOCOUTQ (the same number as TIOCOUTQ) writes one int.
    let rc = unsafe { libc::ioctl(tcp.as_raw_fd(), libc::TIOCOUTQ, &raw mut bytes) };
    rc == 0 && bytes > 0
}

#[cfg(not(target_os = "linux"))]
pub(super) fn unacked(_tcp: &TcpStream) -> bool {
    false
}
