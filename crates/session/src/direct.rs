//! Common interface selection for discovery, session dial and input.
use std::{io, net::Ipv4Addr};

pub(crate) fn interfaces() -> io::Result<Vec<if_addrs::Interface>> {
    let mut list = if_addrs::get_if_addrs()?;
    // Windows also reports unplugged adapters with stale APIPA addresses.
    list.retain(|nic| !cfg!(windows) || !nic.is_link_local() || nic.is_oper_up());
    Ok(list)
}

// Wi-Fi may hold the default route for 169.254/16 even though only the
// USB4 bridge owns a link-local address. Scope only this socket, never
// change the user's route table or the shared discovery listener.
#[cfg(target_os = "macos")]
pub(crate) fn pin(socket: &impl std::os::fd::AsRawFd, ip: Ipv4Addr) -> io::Result<()> {
    if !ip.is_link_local() {
        return Ok(());
    }
    let index = interfaces()?
        .into_iter()
        .find(|nic| nic.ip() == ip)
        .and_then(|nic| nic.index)
        .ok_or(io::ErrorKind::AddrNotAvailable)?;
    // SAFETY: the caller owns the live socket. IP_BOUND_IF reads one
    // native u32 for the duration of this call.
    let ret = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_BOUND_IF,
            (&raw const index).cast(),
            std::mem::size_of_val(&index) as libc::socklen_t,
        )
    };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn broadcast_socket(ip: Ipv4Addr) -> io::Result<std::net::UdpSocket> {
    let socket = std::net::UdpSocket::bind((ip, 0))?;
    #[cfg(target_os = "macos")]
    pin(&socket, ip)?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}
