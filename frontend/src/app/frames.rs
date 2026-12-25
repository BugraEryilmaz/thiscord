//! Reads the event sockets' frames (`thiscord_shared::frames`).
use gloo_net::websocket::Message;
use serde::de::DeserializeOwned;

pub(super) fn read<T: DeserializeOwned>(message: Message) -> Option<T> {
    let json = match message {
        Message::Text(json) => json,
        Message::Bytes(frame) => thiscord_shared::frames::expand(&frame)?,
    };
    serde_json::from_str(&json).ok()
}
