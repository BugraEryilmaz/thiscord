//! A call's once-a-second look at its peer connection.
use super::{connection::Connection, quality};
use rtc::statistics::{StatsSelector, report::RTCStatsReport};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};
use webrtc::peer_connection::PeerConnection;

pub struct Statistics {
    /// For the call's own threads only: reading it can hold up the next report.
    pub latest: watch::Receiver<Option<Arc<RTCStatsReport>>>,
    /// For the app's runtime. A report it has no time for is skipped.
    pub reports: mpsc::Receiver<Arc<RTCStatsReport>>,
}

/// Starts reading `peer` until `connection` ends. Taking a report locks the peer,
/// and every media packet needs that lock too, so this must be called on (and stays
/// on) the call's threads: an ordinary thread could be paused while it holds it.
pub fn start(peer: Arc<dyn PeerConnection>, connection: Connection) -> Statistics {
    let (newest, latest) = watch::channel(None);
    let (sender, reports) = mpsc::channel(1);
    tokio::spawn(async move {
        while connection.active() {
            let report = Arc::new(peer.get_stats(Instant::now(), StatsSelector::None).await);
            connection.metrics.set_network(quality::network(&report));
            let _ = sender.try_send(report.clone());
            newest.send_replace(Some(report));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    Statistics { latest, reports }
}
