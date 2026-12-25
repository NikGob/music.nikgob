//! Binds ONLY the home-network LAN sockets (mesh iroh QUIC + mDNS UDP, and
//! non-loopback local API TCP listener) directly to Android's physical Wi-Fi
//! network via `<android/multinetwork.h>` `android_setsocknetwork`.
//!
//! Streaming traffic (YouTube Music, Deezer, cover fetches) keeps using the
//! default system route (so an active VPN continues to tunnel YouTube Music),
//! while home LAN discovery, mesh sync, and TV/LAN API access reach local
//! devices directly over Wi-Fi even when a VPN is turned on.

#![allow(unsafe_code)]

use std::ffi::c_int;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[link(name = "android")]
unsafe extern "C" {
    fn android_setsocknetwork(network: u64, fd: c_int) -> c_int;
}

/// Active physical Wi-Fi `Network.getNetworkHandle()` (`0` = unspecified).
static WIFI_NET: AtomicU64 = AtomicU64::new(0);
/// Whether Tailscale is currently the active Android VPN. When true, iroh UDP
/// sockets stay unbound (`0`) so they reach BOTH home LAN and Tailscale peers,
/// while mDNS (`5353`) still binds to physical Wi-Fi.
static TAILSCALE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Updates the physical Wi-Fi network handle and Tailscale VPN state reported
/// by `ConnectivityManager`, immediately rebinds open mesh UDP sockets, and
/// wakes the mesh service to refresh subnets and reconnect disconnected peers.
pub fn set_wifi_network(handle: u64, tailscale_active: bool) {
    let prev_net = WIFI_NET.swap(handle, Ordering::AcqRel);
    let prev_ts = TAILSCALE_ACTIVE.swap(tailscale_active, Ordering::AcqRel);
    if prev_net != handle || prev_ts != tailscale_active {
        log::info!(
            "android-wifi: network changed wifi={prev_net}->{handle} tailscale={prev_ts}->{tailscale_active}"
        );
    }
    // Rebinds LAN UDP/TCP sockets AND wakes live Mesh services via `nikgob_mesh::rebind_sockets()`.
    nikgob_mobile::host::rebind_sockets();
}

/// Binds open UDP/TCP sockets in this process whose local port is in `ports` to
/// the active physical Wi-Fi network (or clears their binding when Wi-Fi is off
/// or when Tailscale VPN is active on non-mDNS sockets).
pub fn bind_ports(ports: &[u16]) {
    if ports.is_empty() {
        return;
    }
    let wifi = WIFI_NET.load(Ordering::Acquire);
    let tailscale = TAILSCALE_ACTIVE.load(Ordering::Acquire);
    let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
        log::warn!("android-wifi: cannot inspect /proc/self/fd");
        return;
    };

    let mut bound = 0usize;
    let mut failed = 0usize;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let Ok(fd) = name.parse::<c_int>() else { continue };
        let Some(port) = socket_local_port(fd) else { continue };
        if !ports.contains(&port) {
            continue;
        }
        // When Tailscale is active, keep non-mDNS sockets unbound (handle=0) so
        // packets reach both LAN (wlan0) and Tailscale peers (tun0), while
        // still binding mDNS (5353) directly to Wi-Fi.
        let handle = if tailscale && port != 5353 { 0 } else { wifi };
        // SAFETY: `fd` is an open UDP/TCP socket owned by this process and
        // `android_setsocknetwork` accepts `0` (NETWORK_UNSPECIFIED) or a
        // valid Android `net_handle_t` from `Network.getNetworkHandle()`.
        let rc = unsafe { android_setsocknetwork(handle, fd) };
        if rc == 0 {
            bound += 1;
        } else {
            failed += 1;
            let err = std::io::Error::last_os_error();
            log::warn!("android-wifi: android_setsocknetwork(handle={handle}, fd={fd}, port={port}) failed: {err}");
        }
    }
    log::info!(
        "android-wifi: bound {bound} LAN socket(s) (ports {ports:?}, wifi={wifi}, tailscale={tailscale}, failed={failed})"
    );
}

/// Returns the local port if `fd` is an open IPv4/IPv6 UDP (`SOCK_DGRAM`) or
/// TCP (`SOCK_STREAM`) socket.
fn socket_local_port(fd: c_int) -> Option<u16> {
    let mut sock_type: c_int = 0;
    let mut type_len = std::mem::size_of::<c_int>() as libc::socklen_t;
    // SAFETY: `sock_type` is valid writable storage of size `type_len`.
    let ok = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut sock_type as *mut c_int).cast(),
            &mut type_len,
        )
    };
    if ok != 0 || (sock_type != libc::SOCK_DGRAM && sock_type != libc::SOCK_STREAM) {
        return None;
    }

    let mut storage = MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `storage` is valid writable sockaddr_storage of size `len`.
    let ok = unsafe { libc::getsockname(fd, storage.as_mut_ptr().cast(), &mut len) };
    if ok != 0 {
        return None;
    }
    // SAFETY: `getsockname` initialized `ss_family` and the corresponding AF_* struct.
    let ss = unsafe { storage.assume_init() };
    match c_int::from(ss.ss_family) {
        libc::AF_INET => {
            let sin: libc::sockaddr_in = unsafe { std::ptr::read((&ss as *const libc::sockaddr_storage).cast()) };
            Some(u16::from_be(sin.sin_port))
        }
        libc::AF_INET6 => {
            let sin6: libc::sockaddr_in6 = unsafe { std::ptr::read((&ss as *const libc::sockaddr_storage).cast()) };
            Some(u16::from_be(sin6.sin6_port))
        }
        _ => None,
    }
}
