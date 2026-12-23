//! Who is on the other end of a connection to a command's proxy.
//!
//! The proxy listens on loopback, where any program on this computer can connect, but it
//! holds one command's network access: only that command may use it. Every connection is
//! [`classify`]d before anything is read from it, and only [`Caller::Command`] gets further.
//!
//! - macOS: the process holding the other end is found by the connection's addresses
//!   (`libproc`), and must run in the command's own Seatbelt sandbox. A sandbox can't be
//!   compared by name, so each command's profile allows looking up one service that doesn't
//!   exist, named after its [`CommandId`] (`seatbelt`); the kernel is then asked whether the
//!   process may look up that name and may not look up a random one. An unsandboxed program or
//!   an allow-by-default sandbox may look up both, any other sandbox neither. Every process a
//!   command starts inherits the profile and can't leave it, so daemons that detach (as
//!   Gradle's does) are still the command's, which a check of the process tree would miss.
//! - Windows: the command never connects to the proxy itself. Its relay's bridge does, from
//!   this process (`mxc::relay`), and registers each connection's own address first
//!   ([`connect`]). The address alone proves nothing: another program can bind the same port
//!   on `0.0.0.0` (`SO_REUSEADDR`) and connect from it while the registered connection isn't
//!   made yet or was reset. So Windows must also say that this process holds that end.
//!
//! Whatever can't be found out counts as not the command.
//!
//! Not a boundary against a hostile program running as the same user: it could start itself
//! under a copy of the command's profile.

use std::net::SocketAddrV4;

/// Names one command's sandbox (macOS). Random, so no other profile allows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandId(u128);

impl CommandId {
    #[allow(clippy::new_without_default)] // Every id is new: there is no default one.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().as_u128())
    }

    /// The service name the command's profile allows looking up: fixed text and hex digits,
    /// so it is safe in a profile's text.
    #[cfg(target_os = "macos")]
    pub(super) fn service(self) -> String {
        format!("sandboxed-command.{:032x}", self.0)
    }
}

/// Who opened a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(any(target_os = "macos", all(windows, feature = "native-sandbox"))),
    allow(dead_code)
)]
pub(super) enum Caller {
    /// The command the proxy belongs to.
    Command,
    /// Another program, or a process of another command.
    Other,
    /// No process was found on the other end (it may have closed it), or it couldn't be asked
    /// about.
    Unknown,
}

/// Who connected from `caller` to the proxy listening at `proxy` for the command `id`. May
/// block for some milliseconds.
#[cfg(target_os = "macos")]
pub(super) fn classify(id: CommandId, caller: SocketAddrV4, proxy: SocketAddrV4) -> Caller {
    macos::classify(id, caller, proxy)
}

#[cfg(all(windows, feature = "native-sandbox"))]
pub(super) fn classify(_id: CommandId, caller: SocketAddrV4, proxy: SocketAddrV4) -> Caller {
    if !registry::holds(caller, proxy) {
        return Caller::Other;
    }
    match windows_table::owner(caller, proxy) {
        Some(pid) if pid == std::process::id() => Caller::Command,
        Some(_) => Caller::Other,
        None => Caller::Unknown,
    }
}

/// No backend gives commands a proxy here.
#[cfg(not(any(target_os = "macos", all(windows, feature = "native-sandbox"))))]
pub(super) fn classify(_id: CommandId, _caller: SocketAddrV4, _proxy: SocketAddrV4) -> Caller {
    Caller::Unknown
}

#[cfg(all(windows, feature = "native-sandbox"))]
pub(super) use registry::connect;

/// The connections this process makes to its commands' proxies on their behalf.
#[cfg(any(test, all(windows, feature = "native-sandbox")))]
mod registry {
    use std::collections::HashSet;
    use std::io;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

    use tokio::net::{TcpSocket, TcpStream};

    /// `(from, to)` of each.
    type Connections = HashSet<(SocketAddrV4, SocketAddrV4)>;

    fn connections() -> MutexGuard<'static, Connections> {
        static CONNECTIONS: LazyLock<Mutex<Connections>> = LazyLock::new(Mutex::default);
        CONNECTIONS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn holds(from: SocketAddrV4, to: SocketAddrV4) -> bool {
        connections().contains(&(from, to))
    }

    /// Keeps a connection registered. Drop it before the connection's socket: once that is
    /// closed, another program can get its port.
    pub(in crate::sandbox) struct Registered(SocketAddrV4, SocketAddrV4);

    impl Drop for Registered {
        fn drop(&mut self) {
            connections().remove(&(self.0, self.1));
        }
    }

    /// Connects to the proxy on `127.0.0.1:port` as its command. The address is registered
    /// before the connection is made, so the proxy never sees one it doesn't know yet.
    pub(in crate::sandbox) async fn connect(port: u16) -> io::Result<(TcpStream, Registered)> {
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let socket = TcpSocket::new_v4()?;
        socket.bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into())?;
        let SocketAddr::V4(from) = socket.local_addr()? else {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        };
        connections().insert((from, to));
        let registered = Registered(from, to);
        Ok((socket.connect(to.into()).await?, registered))
    }
}

#[cfg(all(windows, feature = "native-sandbox"))]
mod windows_table {
    use std::net::SocketAddrV4;

    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };

    /// `AF_INET`.
    const IPV4: u32 = 2;
    /// `MIB_TCPROW_OWNER_PID`: state, local address and port, remote address and port, process.
    const ROW: usize = 6;
    /// The table can grow between two calls: asked this many times.
    const TRIES: u32 = 5;

    /// The process holding the end of the connection at `from` that leads to `to`.
    pub(super) fn owner(from: SocketAddrV4, to: SocketAddrV4) -> Option<u32> {
        let table = connections()?;
        let (&count, rows) = table.split_first()?;
        // Both in network order, a port in the low half (the high half may hold anything).
        let is = |address: u32, port: u32, end: SocketAddrV4| {
            address.to_ne_bytes() == end.ip().octets() && u16::from_be(port as u16) == end.port()
        };
        rows.as_chunks::<ROW>()
            .0
            .iter()
            .take(count as usize)
            .find(|row| is(row[1], row[2], from) && is(row[3], row[4], to))
            .map(|row| row[5])
    }

    /// `MIB_TCPTABLE_OWNER_PID` (all of it 32-bit values): the number of rows, then the rows.
    fn connections() -> Option<Vec<u32>> {
        let mut table = vec![0u32; 4096];
        for _ in 0..TRIES {
            let mut bytes = u32::try_from(size_of_val(table.as_slice())).ok()?;
            // SAFETY: writes at most `bytes` bytes to `table`, which is that long.
            let result = unsafe {
                GetExtendedTcpTable(
                    Some(table.as_mut_ptr().cast()),
                    &mut bytes,
                    false,
                    IPV4,
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            };
            if result == NO_ERROR.0 {
                return Some(table);
            }
            if result != ERROR_INSUFFICIENT_BUFFER.0 {
                return None;
            }
            // What it needs now, and room for more connections.
            table = vec![0; bytes as usize / size_of::<u32>() + 1024];
        }
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::LazyLock;
    use std::time::Duration;

    use super::{Caller, CommandId};

    /// Looks for the caller this many times: a process that forks or exits while the
    /// processes are listed can be missed.
    const LOOKS: u32 = 5;
    const BETWEEN_LOOKS: Duration = Duration::from_millis(10);

    pub(super) fn classify(id: CommandId, caller: SocketAddrV4, proxy: SocketAddrV4) -> Caller {
        for look in 0..LOOKS {
            if look > 0 {
                std::thread::sleep(BETWEEN_LOOKS);
            }
            // Several when a process forked with the connection open: all must be the command's.
            let verdicts: Vec<Caller> = holders(caller, proxy)
                .into_iter()
                .map(|pid| (pid, in_sandbox(pid, id)))
                // An exiting process loses its sandbox and would pass for a program without
                // one (and its id can go to another): an answer counts only for a process
                // that still holds the connection after it.
                .filter(|&(pid, _)| holds(pid, caller, proxy))
                .map(|(_, verdict)| verdict)
                .collect();
            if verdicts.contains(&Caller::Other) {
                return Caller::Other;
            }
            if !verdicts.is_empty() && !verdicts.contains(&Caller::Unknown) {
                return Caller::Command;
            }
        }
        Caller::Unknown
    }

    /// `int sandbox_check(pid_t, const char *operation, int filter, ...)`: 0 when the
    /// process's sandbox (or having none) allows the operation, 1 when it denies it, -1 on
    /// failure. Not in the SDK's headers, though long used by browsers; variadic, which
    /// matters on Apple silicon (variadic arguments are passed differently).
    type SandboxCheck = unsafe extern "C" fn(libc::pid_t, *const c_char, c_int, ...) -> c_int;

    /// The operation's argument is a service name.
    const FILTER_GLOBAL_NAME: c_int = 2;
    /// Don't log a denial as the process's violation.
    const NO_REPORT: c_int = 0x4000_0000;

    fn sandbox_check() -> Option<SandboxCheck> {
        static CHECK: LazyLock<Option<SandboxCheck>> = LazyLock::new(|| {
            // SAFETY: a lookup by a NUL-terminated name.
            let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_check".as_ptr()) };
            // SAFETY: the function's type, see `SandboxCheck`.
            (!symbol.is_null())
                .then(|| unsafe { std::mem::transmute::<*mut c_void, SandboxCheck>(symbol) })
        });
        *CHECK
    }

    /// Whether `pid` runs in the sandbox of the command `id`.
    fn in_sandbox(pid: libc::pid_t, id: CommandId) -> Caller {
        let Some(check) = sandbox_check() else {
            return Caller::Unknown;
        };
        let may_look_up = |id: CommandId| -> Option<bool> {
            let service = CString::new(id.service()).ok()?;
            // SAFETY: both strings are NUL-terminated and outlive the call; this filter takes
            // one string.
            let answer = unsafe {
                check(
                    pid,
                    c"mach-lookup".as_ptr(),
                    FILTER_GLOBAL_NAME | NO_REPORT,
                    service.as_ptr(),
                )
            };
            match answer {
                0 => Some(true),
                1 => Some(false),
                _ => None,
            }
        };
        match (may_look_up(id), may_look_up(CommandId::new())) {
            (Some(true), Some(false)) => Caller::Command,
            (Some(_), Some(_)) => Caller::Other,
            _ => Caller::Unknown,
        }
    }

    /// This user's processes holding the end of the connection at `from` that leads to `to`.
    /// Other users' can't be inspected, so they are never found.
    fn holders(from: SocketAddrV4, to: SocketAddrV4) -> Vec<libc::pid_t> {
        processes()
            .into_iter()
            .filter(|&pid| pid > 0 && holds(pid, from, to))
            .collect()
    }

    fn holds(pid: libc::pid_t, from: SocketAddrV4, to: SocketAddrV4) -> bool {
        sockets(pid)
            .into_iter()
            .any(|fd| tcp4_ends(pid, fd) == Some((from, to)))
    }

    /// Fills a buffer through `call` (buffer and its size in bytes, returning the number of
    /// `unit`s written, negative or zero on failure), growing it until it isn't filled.
    fn list<T: Copy>(
        first: usize,
        empty: T,
        unit: usize,
        call: impl Fn(*mut c_void, c_int) -> c_int,
    ) -> Vec<T> {
        let mut room = first;
        loop {
            let mut out = vec![empty; room];
            let Ok(bytes) = c_int::try_from(size_of_val(out.as_slice())) else {
                return Vec::new();
            };
            let written = usize::try_from(call(out.as_mut_ptr().cast(), bytes)).unwrap_or(0);
            let filled = (written * unit / size_of::<T>()).min(room);
            if filled < room {
                out.truncate(filled);
                return out;
            }
            room *= 2;
        }
    }

    fn processes() -> Vec<libc::pid_t> {
        // Counts processes, unlike `proc_pidinfo`, which counts bytes.
        list(2048, 0, size_of::<libc::pid_t>(), |buffer, size| {
            // SAFETY: writes at most `size` bytes to `buffer`.
            unsafe { libc::proc_listallpids(buffer, size) }
        })
    }

    /// `PROX_FDTYPE_SOCKET` in `sys/proc_info.h`.
    const FD_SOCKET: u32 = 2;

    /// The sockets among a process's file descriptors.
    fn sockets(pid: libc::pid_t) -> Vec<c_int> {
        let empty = libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0,
        };
        let fds = list(256, empty, 1, |buffer, size| {
            // SAFETY: writes at most `size` bytes to `buffer`.
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, buffer, size) }
        });
        fds.into_iter()
            .filter(|fd| fd.proc_fdtype == FD_SOCKET)
            .map(|fd| fd.proc_fd)
            .collect()
    }

    /// `PROC_PIDFDSOCKETINFO` and `struct socket_fdinfo` in `sys/proc_info.h`: its size and
    /// the offsets of the fields read here (the same on both architectures).
    const SOCKET_INFO: c_int = 3;
    const INFO_SIZE: usize = 792;
    const KIND: usize = 256;
    const FOREIGN_PORT: usize = 264;
    const LOCAL_PORT: usize = 268;
    const FOREIGN_ADDRESS: usize = 296;
    const LOCAL_ADDRESS: usize = 312;
    /// `SOCKINFO_TCP`.
    const KIND_TCP: u32 = 2;

    /// The local and remote address of a TCP socket over IPv4 (an IPv6 socket connected to a
    /// mapped address included: it is stored alike). `None` for any other.
    fn tcp4_ends(pid: libc::pid_t, fd: c_int) -> Option<(SocketAddrV4, SocketAddrV4)> {
        let mut info = [0u8; INFO_SIZE];
        // SAFETY: writes at most `INFO_SIZE` bytes to `info`.
        let written = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd,
                SOCKET_INFO,
                info.as_mut_ptr().cast(),
                INFO_SIZE as c_int,
            )
        };
        if written != INFO_SIZE as c_int {
            return None;
        }
        let word = |at: usize| -> [u8; 4] { info[at..at + 4].try_into().expect("four bytes") };
        if u32::from_ne_bytes(word(KIND)) != KIND_TCP {
            return None;
        }
        // A port is a 16-bit value in network order, in an `int`. An IPv4 address is the last
        // word of its 16 bytes.
        let port = |at: usize| {
            let [a, b, ..] = word(at);
            u16::from_be_bytes([a, b])
        };
        let end = |address: usize, at: usize| {
            SocketAddrV4::new(Ipv4Addr::from(word(address + 12)), port(at))
        };
        Some((
            end(LOCAL_ADDRESS, LOCAL_PORT),
            end(FOREIGN_ADDRESS, FOREIGN_PORT),
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::net::{SocketAddr, TcpListener, TcpStream};

        fn v4(address: SocketAddr) -> SocketAddrV4 {
            match address {
                SocketAddr::V4(a) => a,
                SocketAddr::V6(a) => panic!("{a}"),
            }
        }

        #[test]
        fn a_connection_leads_to_the_process_holding_it() {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let to = v4(listener.local_addr().unwrap());
            let stream = TcpStream::connect(to).unwrap();
            let from = v4(stream.local_addr().unwrap());
            assert_eq!(holders(from, to), [std::process::id() as libc::pid_t]);
            // This process isn't in the command's sandbox: it isn't in any.
            assert_eq!(classify(CommandId::new(), from, to), Caller::Other);
            // Nobody holds the end of a connection that isn't there.
            let gone = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), from.port());
            assert_eq!(classify(CommandId::new(), gone, to), Caller::Unknown);
        }

        #[test]
        fn lists_grow_until_everything_fits() {
            let all = list(1, 0u32, 1, |buffer, size| {
                let room = size as usize / 4;
                // SAFETY: `room` values fit in `buffer`.
                let out = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u32>(), room) };
                let n = room.min(5);
                out[..n].copy_from_slice(&[1, 2, 3, 4, 5][..n]);
                (n * 4) as c_int
            });
            assert_eq!(all, [1, 2, 3, 4, 5]);
            assert!(list(4, 0u32, 1, |_, _| -1).is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr};

    #[tokio::test]
    async fn a_connection_is_registered_for_its_proxy_while_it_lasts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let (stream, registered) = registry::connect(port).await.unwrap();
        let (_accepted, SocketAddr::V4(from)) = listener.accept().await.unwrap() else {
            panic!("an IPv4 listener");
        };
        assert_eq!(stream.local_addr().unwrap(), SocketAddr::V4(from));
        assert!(registry::holds(from, to));
        // Not for another proxy, nor from another address.
        let other = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), port);
        assert!(!registry::holds(from, other) && !registry::holds(other, to));
        drop(registered);
        assert!(!registry::holds(from, to));
    }

    #[cfg(all(windows, feature = "native-sandbox"))]
    #[tokio::test]
    async fn a_registered_connection_is_the_commands_until_its_end_is_closed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        let (mut stream, registered) = registry::connect(to.port()).await.unwrap();
        let (_accepted, SocketAddr::V4(from)) = listener.accept().await.unwrap() else {
            panic!("an IPv4 listener");
        };
        let id = CommandId::new();
        assert_eq!(classify(id, from, to), Caller::Command);
        // A command that has sent its whole request already is still there.
        tokio::io::AsyncWriteExt::shutdown(&mut stream)
            .await
            .unwrap();
        assert_eq!(classify(id, from, to), Caller::Command);
        // Held by this process, but not made for the command.
        drop(registered);
        assert_eq!(classify(id, from, to), Caller::Other);
    }

    /// Windows lets another program bind a port that is taken on `127.0.0.1` on `0.0.0.0`,
    /// and connect from the registered address once the registered connection was reset.
    #[cfg(all(windows, feature = "native-sandbox"))]
    #[tokio::test]
    async fn a_program_that_takes_over_a_registered_address_is_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let (mut stream, _registered) = registry::connect(to.port()).await.unwrap();
        let (accepted, SocketAddr::V4(from)) = listener.accept().await.unwrap() else {
            panic!("an IPv4 listener");
        };
        // Closing with unread input resets the connection.
        tokio::io::AsyncWriteExt::write_all(&mut stream, b"unread")
            .await
            .unwrap();
        accepted.readable().await.unwrap();
        drop(accepted);
        let ended = tokio::io::AsyncReadExt::read(&mut stream, &mut [0; 1]).await;
        assert!(ended.is_err(), "it wasn't reset: {ended:?}");

        let script = format!(
            "$s = [Net.Sockets.Socket]::new('InterNetwork', 'Stream', 'Tcp'); \
             $s.SetSocketOption('Socket', 'ReuseAddress', $true); \
             $s.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Any, {})); \
             $s.Connect('127.0.0.1', {}); Start-Sleep 30",
            from.port(),
            to.port()
        );
        let mut stranger = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (_taken, caller) = tokio::select! {
            accepted = listener.accept() => accepted.unwrap(),
            status = stranger.wait() => panic!("the stranger couldn't connect: {status:?}"),
        };
        assert_eq!(caller, SocketAddr::V4(from), "not the registered address");
        assert!(registry::holds(from, to));
        assert_eq!(classify(CommandId::new(), from, to), Caller::Other);
    }
}
