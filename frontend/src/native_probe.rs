//! Background network and machine probe of the automatic voice diagnostic
//! reports (`docs/diagnostic-reports.md`). Runs only while the account is
//! watched. Targets are resolved here and never logged or reported: windows
//! carry round trips, loss counts and load figures only.
//!
//! Threads (`thiscord-probe-*`, normal priority) poll a stop flag at least
//! every 100 ms, so they exit within about a second of [`Probe`] being dropped
//! (an ICMP echo or STUN wait in progress finishes first).
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use thiscord_frontend::{
    audio::diagnostics,
    voice_report::{self, LatenessWindow, Ring, SampleWindow},
};
use thiscord_shared::diagnostics::{Environment, MachineWindow, NetworkWindow, WINDOW_SECS};

const SECOND: Duration = Duration::from_secs(1);
const FRESH_EVERY: Duration = Duration::from_secs(5);
const RESOLVE_EVERY: Duration = Duration::from_secs(300);
/// How often the route to the voice server is checked for a new local address.
#[cfg(target_os = "windows")]
const ROUTE_EVERY: Duration = Duration::from_secs(5);
const SLEEP: Duration = Duration::from_millis(20);

#[derive(Default)]
struct Network {
    gateway: SampleWindow,
    server: SampleWindow,
    stun: SampleWindow,
    fresh: SampleWindow,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// The resolved STUN service; the voice server for the echo probe.
    target: Mutex<Option<SocketAddrV4>>,
    network: Mutex<Network>,
    runtime: Mutex<LatenessWindow>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    fn network(&self) -> MutexGuard<'_, Network> {
        lock(&self.network)
    }
    fn target(&self) -> Option<SocketAddrV4> {
        *lock(&self.target)
    }
    /// Sleeps until `period` after `started`, waking early when stopped.
    fn pace(&self, started: Instant, period: Duration) {
        while !self.stopped() {
            let Some(left) = (started + period).checked_duration_since(Instant::now()) else {
                break;
            };
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(Duration::from_millis(100)));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct History {
    network: Ring<NetworkWindow>,
    machine: Ring<MachineWindow>,
}

/// Finished windows outlive a probe restart; [`clear`] forgets them.
static HISTORY: LazyLock<Mutex<History>> = LazyLock::new(Mutex::default);
/// Interface kind of the route to the voice server (Windows only).
static ADAPTER: Mutex<Option<&'static str>> = Mutex::new(None);

/// A running probe; dropping it stops every thread and task.
pub struct Probe {
    shared: Arc<Shared>,
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
    }
}

/// Starts the probe. `stun` is the directive's `host:port`; without it only
/// the gateway and machine probes run.
pub fn start(stun: Option<String>) -> Probe {
    let shared = Arc::new(Shared::default());
    let spawn = |name: &str, run: Box<dyn FnOnce(Arc<Shared>) + Send>| {
        let shared = shared.clone();
        // A probe that cannot start only leaves its column empty.
        let _ = thread::Builder::new()
            .name(name.into())
            .spawn(move || run(shared));
    };
    if let Some(host) = stun {
        spawn(
            "thiscord-probe-stun",
            Box::new(move |shared| kept_socket(&shared, &host)),
        );
        spawn(
            "thiscord-probe-fresh",
            Box::new(|shared| fresh_sockets(&shared)),
        );
        #[cfg(target_os = "windows")]
        spawn(
            "thiscord-probe-server",
            Box::new(|shared| echo::server(&shared)),
        );
    }
    #[cfg(target_os = "windows")]
    spawn(
        "thiscord-probe-gateway",
        Box::new(|shared| echo::gateway(&shared)),
    );
    spawn(
        "thiscord-probe-machine",
        Box::new(|shared| machine(&shared)),
    );
    // The runtime that drives the WebRTC transport: its timers are the point.
    let runtime = shared.clone();
    thiscord_frontend::audio::media_runtime::calls().spawn(async move {
        while !runtime.stopped() {
            let before = Instant::now();
            tokio::time::sleep(SLEEP).await;
            let late = before.elapsed().saturating_sub(SLEEP);
            lock(&runtime.runtime).record(late);
        }
    });
    Probe { shared }
}

/// Windows from the pre-roll before `t0` onwards, stamped relative to `t0`.
pub fn windows(t0: Instant) -> (Vec<NetworkWindow>, Vec<MachineWindow>) {
    let history = lock(&HISTORY);
    (
        voice_report::network_since(&history.network, t0),
        voice_report::machine_since(&history.machine, t0),
    )
}

/// Forgets every finished window, for an account that is no longer watched.
pub fn clear() {
    let mut history = lock(&HISTORY);
    history.network.clear();
    history.machine.clear();
    *lock(&ADAPTER) = None;
}

/// Adapter kind and processor count; the caller adds activity detection.
pub fn environment() -> Environment {
    Environment {
        adapter: lock(&ADAPTER).map(str::to_owned),
        logical_cpus: thread::available_parallelism()
            .ok()
            .map(|n| u16::try_from(n.get()).unwrap_or(u16::MAX)),
        activity_detection: None,
    }
}

fn resolve(host: &str) -> Option<SocketAddrV4> {
    host.to_socket_addrs()
        .ok()?
        .find_map(|address| match address {
            SocketAddr::V4(v4) => Some(v4),
            SocketAddr::V6(_) => None,
        })
}

fn open(target: SocketAddrV4) -> Option<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect(target).ok()?;
    Some(socket)
}

/// One Binding Request on `socket`; the app-timed round trip, or `None`
/// without a matching answer within a second.
fn binding(socket: &UdpSocket, buffer: &mut [u8]) -> Option<Duration> {
    let transaction: [u8; 12] = rand::random();
    let sent = Instant::now();
    socket
        .send(&voice_report::stun_request(&transaction))
        .ok()?;
    let deadline = sent + SECOND;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        if left.is_zero() {
            return None;
        }
        socket.set_read_timeout(Some(left)).ok()?;
        match socket.recv(buffer) {
            Ok(length) if voice_report::stun_matches(&buffer[..length], &transaction) => {
                return Some(sent.elapsed());
            }
            // A late answer to an earlier request.
            Ok(_) => {}
            // Timeouts, and ICMP errors reported on a connected socket.
            Err(_) => return None,
        }
    }
}

/// STUN once a second on one socket kept for the probe's lifetime. Also
/// resolves the target for the other probes.
fn kept_socket(shared: &Shared, host: &str) {
    let mut resolved: Option<Instant> = None;
    let mut socket: Option<(UdpSocket, SocketAddrV4)> = None;
    let mut buffer = [0u8; 548];
    while !shared.stopped() {
        let started = Instant::now();
        if resolved.is_none_or(|at| at.elapsed() >= RESOLVE_EVERY) {
            resolved = Some(started);
            let target = resolve(host);
            *lock(&shared.target) = target;
        }
        if let Some(target) = shared.target() {
            if socket.as_ref().is_none_or(|(_, to)| *to != target) {
                socket = open(target).map(|s| (s, target));
            }
            let round_trip = socket
                .as_ref()
                .and_then(|(socket, _)| binding(socket, &mut buffer));
            shared.network().stun.record(round_trip);
        }
        shared.pace(started, SECOND);
    }
}

/// Every five seconds, one Binding Request on a new socket: does the first
/// packet of a new flow get through?
fn fresh_sockets(shared: &Shared) {
    let mut buffer = [0u8; 548];
    while !shared.stopped() {
        let started = Instant::now();
        if let Some(target) = shared.target() {
            let round_trip = open(target).and_then(|socket| binding(&socket, &mut buffer));
            shared.network().fresh.record(round_trip);
        }
        shared.pace(started, FRESH_EVERY);
    }
}

/// Lateness of a plain thread's 20 ms sleeps; also closes every window.
fn machine(shared: &Shared) {
    let window = Duration::from_secs(u64::from(WINDOW_SECS));
    let mut late = LatenessWindow::default();
    let mut load = load::Sampler::default();
    load.sample();
    let mut window_start = Instant::now();
    while !shared.stopped() {
        let before = Instant::now();
        thread::sleep(SLEEP);
        late.record(before.elapsed().saturating_sub(SLEEP));
        if window_start.elapsed() >= window {
            let next = Instant::now();
            close(shared, window_start, &mut late, &mut load);
            window_start = next;
        }
    }
}

fn close(shared: &Shared, started: Instant, late: &mut LatenessWindow, load: &mut load::Sampler) {
    let network = {
        let mut probes = shared.network();
        NetworkWindow {
            at_ms: 0,
            gateway: probes.gateway.take(),
            server: probes.server.take(),
            stun: probes.stun.take(),
            fresh: probes.fresh.take(),
        }
    };
    let (cpu_percent, process_cpu_percent, memory_percent) = load.sample();
    let machine = MachineWindow {
        at_ms: 0,
        thread: late.take(),
        runtime: lock(&shared.runtime).take(),
        cpu_percent,
        process_cpu_percent,
        memory_percent,
    };
    let measured = network.gateway.is_some()
        || network.server.is_some()
        || network.stun.is_some()
        || network.fresh.is_some();
    {
        let mut history = lock(&HISTORY);
        if measured {
            history.network.push(started, network.clone());
        }
        history.machine.push(started, machine.clone());
    }
    // Numbers only, and only into the user's own log while it is on.
    if diagnostics::enabled().unwrap_or(false) {
        if measured {
            diagnostics::event(
                "network_probe",
                serde_json::json!({"gateway":network.gateway,"server":network.server,"stun":network.stun,"fresh":network.fresh}),
            );
        }
        diagnostics::event(
            "machine_probe",
            serde_json::json!({"thread":machine.thread,"runtime":machine.runtime,"cpu_percent":machine.cpu_percent,"process_cpu_percent":machine.process_cpu_percent,"memory_percent":machine.memory_percent}),
        );
    }
}

/// Machine load from the operating system. Windows only; other platforms
/// report `None` (the lateness probes still run).
mod load {
    #[cfg(target_os = "windows")]
    #[derive(Default)]
    pub struct Sampler {
        last: Option<Times>,
    }

    #[cfg(target_os = "windows")]
    #[derive(Clone, Copy)]
    struct Times {
        idle: u64,
        kernel: u64,
        user: u64,
        process: u64,
        at: std::time::Instant,
    }

    #[cfg(target_os = "windows")]
    impl Sampler {
        /// Whole-machine CPU, this process's share of the machine, memory load.
        pub fn sample(&mut self) -> (Option<f64>, Option<f64>, Option<f64>) {
            use windows::Win32::{
                Foundation::FILETIME,
                System::{
                    SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
                    Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes},
                },
            };
            let ticks = |time: FILETIME| {
                (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
            };
            let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
            let [
                mut created,
                mut exited,
                mut process_kernel,
                mut process_user,
            ] = [FILETIME::default(); 4];
            // SAFETY: plain queries writing into the local FILETIMEs; the
            // pseudo handle of the current process needs no closing.
            let now = unsafe {
                GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok()
                    && GetProcessTimes(
                        GetCurrentProcess(),
                        &mut created,
                        &mut exited,
                        &mut process_kernel,
                        &mut process_user,
                    )
                    .is_ok()
            }
            .then(|| Times {
                idle: ticks(idle),
                kernel: ticks(kernel),
                user: ticks(user),
                process: ticks(process_kernel) + ticks(process_user),
                at: std::time::Instant::now(),
            });
            let mut memory = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            // SAFETY: the structure is initialized with its size as required.
            let memory_percent = unsafe { GlobalMemoryStatusEx(&mut memory) }
                .is_ok()
                .then_some(f64::from(memory.dwMemoryLoad));
            let (cpu, own) = match (self.last, now) {
                (Some(last), Some(now)) => {
                    // Kernel time includes idle time.
                    let total = (now.kernel + now.user).saturating_sub(last.kernel + last.user);
                    let idle = now.idle.saturating_sub(last.idle);
                    let cpu = (total > 0)
                        .then(|| 100.0 * total.saturating_sub(idle) as f64 / total as f64);
                    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
                    // FILETIME ticks are 100 ns.
                    let wall = now.at.duration_since(last.at).as_nanos() as f64 / 100.0;
                    let own = (wall > 0.0).then(|| {
                        100.0 * now.process.saturating_sub(last.process) as f64 / (wall * cpus)
                    });
                    (cpu, own)
                }
                _ => (None, None),
            };
            if now.is_some() {
                self.last = now;
            }
            let tidy =
                |value: Option<f64>| value.map(|v| (v.clamp(0.0, 100.0) * 10.0).round() / 10.0);
            (tidy(cpu), tidy(own), memory_percent)
        }
    }

    #[cfg(not(target_os = "windows"))]
    #[derive(Default)]
    pub struct Sampler {}

    #[cfg(not(target_os = "windows"))]
    impl Sampler {
        pub fn sample(&mut self) -> (Option<f64>, Option<f64>, Option<f64>) {
            (None, None, None)
        }
    }
}

/// ICMP echoes timed by the system. Windows only: macOS and Linux would need
/// raw or privileged sockets, so their `gateway` and `server` columns stay empty.
#[cfg(target_os = "windows")]
mod echo {
    use super::*;
    use windows::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, HANDLE},
        NetworkManagement::IpHelper::{
            GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
            GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, ICMP_ECHO_REPLY,
            IP_ADAPTER_ADDRESSES_LH, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho,
        },
        Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN},
    };

    struct Icmp {
        handle: HANDLE,
        /// Holds one reply with its echoed payload; u64 for alignment.
        reply: [u64; 64],
    }

    impl Icmp {
        fn open() -> Option<Self> {
            // SAFETY: no arguments; the handle is closed on drop.
            let handle = unsafe { IcmpCreateFile() }.ok()?;
            Some(Self {
                handle,
                reply: [0; 64],
            })
        }

        /// The round trip the system measured, or `None` without a reply in 1 s.
        fn echo(&mut self, to: Ipv4Addr) -> Option<Duration> {
            let payload = [0x5Au8; 32];
            // SAFETY: the payload and reply buffers outlive the synchronous
            // call, and the reply size is the buffer's size in bytes.
            let replies = unsafe {
                IcmpSendEcho(
                    self.handle,
                    u32::from_ne_bytes(to.octets()),
                    payload.as_ptr().cast(),
                    payload.len() as u16,
                    None,
                    self.reply.as_mut_ptr().cast(),
                    std::mem::size_of_val(&self.reply) as u32,
                    1000,
                )
            };
            if replies == 0 {
                return None;
            }
            // SAFETY: a nonzero count means the buffer starts with a reply.
            let reply = unsafe { &*(self.reply.as_ptr() as *const ICMP_ECHO_REPLY) };
            // IP_SUCCESS; anything else (unreachable, TTL expired) is a loss.
            (reply.Status == 0).then(|| Duration::from_millis(u64::from(reply.RoundTripTime)))
        }
    }

    impl Drop for Icmp {
        fn drop(&mut self) {
            // SAFETY: the handle came from IcmpCreateFile and is closed once.
            unsafe {
                let _ = IcmpCloseHandle(self.handle);
            }
        }
    }

    /// Echo to the voice server once a second.
    pub fn server(shared: &Shared) {
        let Some(mut icmp) = Icmp::open() else {
            return;
        };
        while !shared.stopped() {
            let started = Instant::now();
            if let Some(target) = shared.target() {
                let round_trip = icmp.echo(*target.ip());
                shared.network().server.record(round_trip);
            }
            shared.pace(started, SECOND);
        }
    }

    /// Echo once a second to the default gateway of the adapter that routes
    /// to the voice server (or to the default route before it is resolved).
    pub fn gateway(shared: &Shared) {
        let Some(mut icmp) = Icmp::open() else {
            return;
        };
        let mut local: Option<Ipv4Addr> = None;
        let mut gateway: Option<Ipv4Addr> = None;
        let mut checked: Option<Instant> = None;
        let mut first = true;
        while !shared.stopped() {
            let started = Instant::now();
            if checked.is_none_or(|at| at.elapsed() >= ROUTE_EVERY) {
                checked = Some(started);
                let now = local_address(shared.target());
                if now != local || first {
                    first = false;
                    local = now;
                    let (found, kind) = local.map(route).unwrap_or_default();
                    gateway = found;
                    *lock(&ADAPTER) = kind;
                }
            }
            if let Some(gateway) = gateway {
                let round_trip = icmp.echo(gateway);
                shared.network().gateway.record(round_trip);
            }
            shared.pace(started, SECOND);
        }
    }

    /// The local address the system would use towards `target`. A UDP
    /// connect only selects a route; nothing is sent.
    fn local_address(target: Option<SocketAddrV4>) -> Option<Ipv4Addr> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        // TEST-NET-1 stands in for the default route until the target is known.
        let to = target.unwrap_or(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 9));
        socket.connect(to).ok()?;
        match socket.local_addr().ok()? {
            SocketAddr::V4(address) if !address.ip().is_unspecified() => Some(*address.ip()),
            _ => None,
        }
    }

    fn ipv4(address: *const SOCKADDR) -> Option<Ipv4Addr> {
        if address.is_null() {
            return None;
        }
        // SAFETY: the system provides a valid socket address of the stated family.
        unsafe {
            ((*address).sa_family == AF_INET).then(|| {
                let v4 = &*(address as *const SOCKADDR_IN);
                Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr))
            })
        }
    }

    /// The first IPv4 gateway and the interface kind of the adapter owning `local`.
    fn route(local: Ipv4Addr) -> (Option<Ipv4Addr>, Option<&'static str>) {
        let flags = GAA_FLAG_INCLUDE_GATEWAYS
            | GAA_FLAG_SKIP_DNS_SERVER
            | GAA_FLAG_SKIP_MULTICAST
            | GAA_FLAG_SKIP_ANYCAST;
        let mut size = 32 * 1024u32;
        let mut buffer = Vec::<u64>::new();
        let mut ok = false;
        for _ in 0..3 {
            buffer = vec![0u64; size as usize / 8 + 1];
            // SAFETY: `size` is the buffer's length in bytes; the call updates it.
            let status = unsafe {
                GetAdaptersAddresses(
                    AF_INET.0 as u32,
                    flags,
                    None,
                    Some(buffer.as_mut_ptr().cast()),
                    &mut size,
                )
            };
            if status == ERROR_BUFFER_OVERFLOW.0 {
                continue;
            }
            ok = status == 0;
            break;
        }
        if !ok {
            return (None, None);
        }
        let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            // SAFETY: the list lives in `buffer`, which outlives this walk.
            let a = unsafe { &*adapter };
            let mut unicast = a.FirstUnicastAddress;
            let mut owns = false;
            while !unicast.is_null() {
                // SAFETY: as above.
                let u = unsafe { &*unicast };
                owns |= ipv4(u.Address.lpSockaddr) == Some(local);
                unicast = u.Next;
            }
            if owns {
                let mut found = None;
                let mut gateway = a.FirstGatewayAddress;
                while !gateway.is_null() && found.is_none() {
                    // SAFETY: as above.
                    let g = unsafe { &*gateway };
                    found = ipv4(g.Address.lpSockaddr).filter(|ip| !ip.is_unspecified());
                    gateway = g.Next;
                }
                return (found, Some(kind(a.IfType)));
            }
            adapter = a.Next;
        }
        (None, None)
    }

    /// IANA interface types, as `GetAdaptersAddresses` reports them.
    fn kind(if_type: u32) -> &'static str {
        match if_type {
            6 => "ethernet",
            71 => "wifi",
            243 | 244 => "cellular",
            // Tunnel, PPP and virtual adapters (most VPNs).
            131 | 23 | 53 => "tunnel",
            _ => "other",
        }
    }

    #[cfg(test)]
    #[test]
    fn interface_kinds() {
        assert_eq!(kind(6), "ethernet");
        assert_eq!(kind(71), "wifi");
        assert_eq!(kind(243), "cellular");
        assert_eq!(kind(53), "tunnel");
        assert_eq!(kind(24), "other");
    }

    /// Manual check on a machine with a default gateway; prints no address.
    #[cfg(test)]
    #[test]
    #[ignore]
    fn gateway_echo_answers() {
        let local = local_address(None).expect("a default route");
        let (gateway, kind) = route(local);
        let gateway = gateway.expect("an IPv4 gateway");
        let mut icmp = Icmp::open().unwrap();
        let answers: Vec<_> = (0..3).map(|_| icmp.echo(gateway)).collect();
        println!("adapter {kind:?}, round trips {answers:?}");
        assert!(answers.iter().any(Option::is_some));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Manual check against a real STUN service, never hardcoded:
    /// `THISCORD_STUN_PROBE=host:port cargo test ... stun_probe -- --ignored`.
    #[test]
    #[ignore]
    fn stun_probe_answers() {
        let host = std::env::var("THISCORD_STUN_PROBE").expect("THISCORD_STUN_PROBE=host:port");
        let target = resolve(&host).expect("resolvable IPv4 target");
        let socket = open(target).unwrap();
        let mut buffer = [0u8; 548];
        let kept = binding(&socket, &mut buffer).expect("kept socket answer");
        let fresh = open(target).and_then(|s| binding(&s, &mut buffer));
        println!("kept {kept:?}, fresh {fresh:?}");
    }

    #[test]
    fn unanswered_binding_is_lost_within_a_second() {
        // A local socket that never answers.
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(target) = silent.local_addr().unwrap() else {
            unreachable!()
        };
        let socket = open(target).unwrap();
        let started = Instant::now();
        assert_eq!(binding(&socket, &mut [0u8; 548]), None);
        assert!(started.elapsed() < Duration::from_millis(1_500));
        // An answering local responder.
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(target) = responder.local_addr().unwrap() else {
            unreachable!()
        };
        let answer = thread::spawn(move || {
            let mut packet = [0u8; 64];
            let (length, from) = responder.recv_from(&mut packet).unwrap();
            assert_eq!(length, 20);
            packet[0] = 0x01;
            packet[1] = 0x01;
            responder.send_to(&packet[..20], from).unwrap();
        });
        let socket = open(target).unwrap();
        assert!(binding(&socket, &mut [0u8; 548]).is_some());
        answer.join().unwrap();
    }
}
