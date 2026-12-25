//! The threads a native call runs on, and bounded UDP burst capacity for its media:
//! Windows' default receive buffer can lose a 4K video batch on loopback before the
//! WebRTC driver is scheduled.
use std::{
    future::Future,
    io,
    net::{SocketAddr, TcpListener, UdpSocket},
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use webrtc::runtime::{
    AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, Runtime,
};

/// Runs a whole desktop call: signaling, the microphone's send loop, the WebRTC
/// driver with its sockets, and received tracks. Every packet crosses these threads,
/// so they share the audio worker's scheduling class ([`super::priority`]) instead of
/// waiting for a processor behind the app's other work or another program, such as a
/// game loading. Tasks spawned from here stay here; heavy work belongs on the app's
/// runtime, and threads for `spawn_blocking` keep the ordinary class.
pub fn calls() -> tokio::runtime::Handle {
    static CALLS: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    CALLS
        .get_or_init(|| {
            call_threads(|| {
                let class = super::priority::promote();
                super::diagnostics::event(
                    "voice_runtime_priority",
                    match class {
                        Ok(class) => serde_json::json!({"class":class}),
                        Err(error) => serde_json::json!({"error":error}),
                    },
                );
            })
        })
        .handle()
        .clone()
}
fn call_threads(start: impl Fn() + Send + Sync + 'static) -> tokio::runtime::Runtime {
    // Video of the same call must not hold up its audio: never a single thread.
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
    let started = AtomicUsize::new(0);
    let (ready, workers) = mpsc::channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .thread_name("thiscord-call")
        .on_thread_start(move || {
            // Also called for `spawn_blocking` threads. The workers are the first:
            // nothing can be spawned until the wait below has seen all of them.
            if started.fetch_add(1, Ordering::Relaxed) < threads {
                start();
                let _ = ready.send(());
            }
        })
        .enable_all()
        .build()
        .expect("threads for the call");
    for _ in 0..threads {
        let _ = workers.recv();
    }
    runtime
}

#[derive(Debug)]
pub struct MediaRuntime(Arc<dyn Runtime>);
impl Default for MediaRuntime {
    fn default() -> Self {
        Self(webrtc::runtime::default_runtime().expect("Media peers require an async runtime"))
    }
}
impl Runtime for MediaRuntime {
    fn spawn(&self, task: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        self.0.spawn(task)
    }
    fn spawn_reactor(
        &self,
        size: usize,
        task: Pin<Box<dyn Future<Output = ()> + Send>>,
    ) -> Box<dyn JoinHandle> {
        self.0.spawn_reactor(size, task)
    }
    fn wrap_udp_socket(&self, socket: UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        // Fixed per-socket bounds, including ICE restart/rebind and TURN sockets.
        // These absorb scheduler bursts, not application-level media backlogs.
        let options = socket2::SockRef::from(&socket);
        options.set_recv_buffer_size(1024 * 1024)?;
        options.set_send_buffer_size(256 * 1024)?;
        self.0.wrap_udp_socket(socket)
    }
    fn wrap_tcp_listener(&self, listener: TcpListener) -> io::Result<Arc<dyn AsyncTcpListener>> {
        self.0.wrap_tcp_listener(listener)
    }
    fn connect_tcp<'a>(
        &'a self,
        remote: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Arc<dyn AsyncTcpStream>>> + Send + 'a>> {
        self.0.connect_tcp(remote)
    }
    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        self.0.resolve_host(host)
    }
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.0.sleep(duration)
    }
    fn interval(&self, period: Duration) -> Box<dyn AsyncInterval> {
        self.0.interval(period)
    }
    fn block_on(&self, task: Pin<Box<dyn Future<Output = ()> + '_>>) {
        self.0.block_on(task);
    }
    fn yield_now(&self) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.0.yield_now()
    }
    fn name(&self) -> &'static str {
        "tokio-media"
    }
}

#[cfg(all(test, target_os = "windows"))]
pub(super) mod cpu_load {
    //! A processor kept busy by other programs, on two cores only so that the
    //! rest of the machine (and other tests) are unaffected.
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};

    const CORES: usize = 0b11;
    fn pin() {
        // SAFETY: only restricts the calling thread to existing processors.
        unsafe { SetThreadAffinityMask(GetCurrentThread(), CORES) };
    }
    /// Eight spinning threads of ordinary priority until dropped.
    pub struct Load(Arc<AtomicBool>, Vec<std::thread::JoinHandle<()>>);
    impl Load {
        pub fn start() -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let threads = (0..8)
                .map(|_| {
                    let stop = stop.clone();
                    std::thread::spawn(move || {
                        pin();
                        while !stop.load(Ordering::Relaxed) {
                            std::hint::spin_loop();
                        }
                    })
                })
                .collect();
            Self(stop, threads)
        }
    }
    impl Drop for Load {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
            for thread in self.1.drain(..) {
                let _ = thread.join();
            }
        }
    }
    /// Call threads on the busy cores, with or without their priority.
    pub fn runtime(promoted: bool) -> tokio::runtime::Runtime {
        call_threads(move || {
            pin();
            if promoted {
                super::super::priority::promote().unwrap();
            }
        })
    }
    /// The audio worker's side: calls `send` every 20 ms, as encoded frames are.
    pub fn every_20_ms(count: u32, mut send: impl FnMut(u32) + Send + 'static) {
        std::thread::spawn(move || {
            pin();
            super::super::priority::promote().unwrap();
            let start = std::time::Instant::now();
            for n in 0..count {
                let due = start + Duration::from_millis(20) * n;
                std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
                send(n);
            }
        });
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn video_batch_survives_one_delayed_receive_wakeup() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        socket.set_nonblocking(true).unwrap();
        let receiver = MediaRuntime::default().wrap_udp_socket(socket).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        // At 38.4 Mbps a 16 ms pacing wake can enqueue ~77 KB. Do not poll
        // the receiver until the entire batch is in the kernel socket buffer.
        for index in 0..80u8 {
            sender.send_to(&[index; 1200], address).unwrap();
        }
        let mut received = [false; 80];
        for _ in 0..80 {
            let mut packet = [0; 1500];
            let (length, _) =
                tokio::time::timeout(Duration::from_secs(1), receiver.recv_from(&mut packet))
                    .await
                    .expect("UDP pacing batch was lost")
                    .unwrap();
            assert_eq!(length, 1200);
            assert!(packet[0] < 80);
            assert!(!received[usize::from(packet[0])]);
            received[usize::from(packet[0])] = true;
        }
        assert!(received.into_iter().all(|seen| seen));
    }

    fn priority() -> i32 {
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: the pseudo handle always names the calling thread.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }
    #[test]
    fn voice_tasks_run_above_normal_priority_and_blocking_work_does_not() {
        let (task, nested, blocking) = calls()
            .block_on(calls().spawn(async {
                (
                    priority(),
                    tokio::spawn(async { priority() }).await.unwrap(),
                    tokio::task::spawn_blocking(priority).await.unwrap(),
                )
            }))
            .unwrap();
        assert!(task > 0 && nested > 0, "{task} {nested}");
        assert_eq!(blocking, 0);
    }

    /// Worst lateness of 20 ms sleeps on `runtime`, as the report probe measures it.
    fn worst_lateness(runtime: &tokio::runtime::Handle, length: Duration) -> Duration {
        let task = runtime.spawn(async move {
            let started = std::time::Instant::now();
            let mut worst = Duration::ZERO;
            while started.elapsed() < length {
                let before = std::time::Instant::now();
                tokio::time::sleep(Duration::from_millis(20)).await;
                worst = worst.max(before.elapsed() - Duration::from_millis(20));
            }
            worst
        });
        runtime.block_on(task).unwrap()
    }
    /// The reported fault: something busier than normal priority, such as a game
    /// loading, holds the processor. Pins this whole process to one processor,
    /// so it runs alone: `cargo test ... busy_processor -- --ignored`.
    #[test]
    #[ignore = "pins the test process to one processor"]
    fn busy_processor_does_not_delay_the_voice_runtime() {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, SetProcessAffinityMask, SetThreadPriority,
            THREAD_PRIORITY_ABOVE_NORMAL,
        };
        const BUSY: Duration = Duration::from_millis(400);
        let shared = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let calls = calls();
        // SAFETY: pseudo handles of this process and thread; mask of processor 0.
        unsafe { SetProcessAffinityMask(GetCurrentProcess(), 1) }.unwrap();
        let load = std::thread::spawn(|| {
            // SAFETY: only changes the calling thread's priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) }.unwrap();
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(100));
                let started = std::time::Instant::now();
                while started.elapsed() < BUSY {
                    std::hint::spin_loop();
                }
            }
        });
        let length = Duration::from_millis(2000);
        let before = worst_lateness(shared.handle(), length);
        let after = worst_lateness(&calls, length);
        load.join().unwrap();
        eprintln!("worst lateness: shared runtime {before:?}, voice runtime {after:?}");
        assert!(
            before > Duration::from_millis(100),
            "no starvation: {before:?}"
        );
        assert!(
            after < Duration::from_millis(60),
            "voice was delayed: {after:?}"
        );
    }
}
