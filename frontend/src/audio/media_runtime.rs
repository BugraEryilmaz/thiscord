//! The runtime that drives the voice connection, and bounded UDP burst capacity
//! for native media. Windows' default receive buffer can lose a 4K video batch
//! on loopback before the WebRTC driver is scheduled.
use std::{
    future::Future,
    io,
    net::{SocketAddr, TcpListener, UdpSocket},
    pin::Pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use webrtc::runtime::{
    AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, Runtime,
};

const VOICE_WORKERS: usize = 2;

/// Runs the voice connection: tasks spawned here, and everything WebRTC spawns
/// from them, receive and send packets on workers in the audio worker's
/// scheduling class. On the application's shared normal-priority runtime a game
/// loading could hold back received speech until it was too late to play, while
/// the audio worker itself kept running.
pub fn voice() -> &'static tokio::runtime::Runtime {
    static VOICE: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        let threads = AtomicUsize::new(0);
        let (promoted, workers) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(VOICE_WORKERS)
            .thread_name("thiscord-voice-media")
            .on_thread_start(move || {
                // Also called for `spawn_blocking` threads, which keep the
                // normal class. The workers are the first threads: nothing can
                // be spawned until the wait below has seen all of them.
                if threads.fetch_add(1, Ordering::Relaxed) < VOICE_WORKERS {
                    super::diagnostics::event(
                        "voice_runtime_priority",
                        match super::priority::promote_worker() {
                            Ok(class) => serde_json::json!({"class":class}),
                            Err(error) => serde_json::json!({"error":error}),
                        },
                    );
                    let _ = promoted.send(());
                }
            })
            .enable_all()
            .build()
            .expect("voice media runtime");
        for _ in 0..VOICE_WORKERS {
            let _ = workers.recv();
        }
        runtime
    });
    &VOICE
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
        let (task, nested, blocking) = voice()
            .block_on(voice().spawn(async {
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
    fn worst_lateness(runtime: &tokio::runtime::Runtime, length: Duration) -> Duration {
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
            .worker_threads(VOICE_WORKERS)
            .enable_all()
            .build()
            .unwrap();
        voice();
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
        let before = worst_lateness(&shared, length);
        let after = worst_lateness(voice(), length);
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
