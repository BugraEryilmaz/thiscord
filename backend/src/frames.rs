//! A client's event socket: JSON frames, large ones compressed on request.
use axum::extract::ws::{Message, WebSocket};
use std::{
    ops::{Deref, DerefMut},
    time::Duration,
};
use thiscord_shared::frames;

pub(crate) struct Socket {
    socket: WebSocket,
    compressed: bool,
}
impl Socket {
    /// `query`: the upgrade request's, which may opt in to compressed frames.
    pub fn new(socket: WebSocket, query: Option<&str>) -> Self {
        Self {
            socket,
            compressed: query
                .is_some_and(|query| query.split('&').any(|p| p == frames::COMPRESSED_QUERY)),
        }
    }
    /// Sends one frame; a client that takes longer than two seconds is gone.
    pub async fn json(&mut self, json: String) -> Result<(), ()> {
        let message = if self.compressed && json.len() >= frames::COMPRESS_FROM {
            Message::Binary(frames::compress(&json).into())
        } else {
            Message::Text(json.into())
        };
        tokio::time::timeout(Duration::from_secs(2), self.socket.send(message))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())
    }
}
impl Deref for Socket {
    type Target = WebSocket;
    fn deref(&self) -> &WebSocket {
        &self.socket
    }
}
impl DerefMut for Socket {
    fn deref_mut(&mut self) -> &mut WebSocket {
        &mut self.socket
    }
}
