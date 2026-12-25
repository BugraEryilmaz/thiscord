//! Unread and mention indicators for servers on the rail
//! (`docs/navigation.md`). The open server's counts come live from its chat
//! subscription; other servers are read with `ChatRequest::Unread` at launch,
//! after a message alert or an unread hint from the notification socket, and when
//! that socket reconnects: one request at a time, at most once per
//! [`MIN_INTERVAL_MS`] per server, so busy servers cannot cause a request storm.
use super::Ui;
use leptos::prelude::*;
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
};
use thiscord_shared::{
    ChannelId, GuildId,
    chat::{CHAT_PATH, ChatRequest, ChatResponse, Unread},
    notifications::Target,
};

/// Each server's counts are read at most this often.
const MIN_INTERVAL_MS: f64 = 15_000.0;
/// Alert bursts within this delay share one request.
const SETTLE_MS: u32 = 2_000;
/// Pause between two requests, so filling many servers leaves the shared
/// chat rate limit to the user's own actions.
const GAP_MS: u32 = 500;

#[derive(Default)]
struct Queue {
    waiting: VecDeque<GuildId>,
    last: HashMap<GuildId, f64>,
    running: bool,
    /// Bumped whenever a server's counts change on this device, so a request
    /// already in flight cannot overwrite them with older counts.
    versions: HashMap<GuildId, u64>,
    /// Bumped by a session change; stale workers stop.
    generation: u64,
}

thread_local! {
    static COUNTS: ArcRwSignal<HashMap<GuildId, Vec<Unread>>> = ArcRwSignal::new(HashMap::new());
    static QUEUE: RefCell<Queue> = RefCell::default();
}

fn counts() -> ArcRwSignal<HashMap<GuildId, Vec<Unread>>> {
    COUNTS.with(Clone::clone)
}

fn version(guild: GuildId) -> u64 {
    QUEUE.with_borrow(|q| q.versions.get(&guild).copied().unwrap_or(0))
}

fn bump(guild: GuildId) {
    QUEUE.with_borrow_mut(|q| *q.versions.entry(guild).or_default() += 1);
}

fn open_server(ui: Ui) -> Option<GuildId> {
    ui.server.with_untracked(|h| h.as_ref().map(|h| h.guild.id))
}

/// Reactive: whether `guild` has unread messages outside muted channels, and
/// how many of them mention you. Muted channels never light the rail, like
/// their sidebar badges.
pub(super) fn indicator(ui: Ui, guild: GuildId) -> (bool, u32) {
    counts().with(|all| {
        all.get(&guild).map_or((false, 0), |rows| {
            rows.iter()
                .filter(|u| {
                    u.count > 0
                        && !super::notifications::muted(
                            ui,
                            Target::Channel {
                                guild_id: guild,
                                channel_id: u.channel_id,
                            },
                        )
                })
                .fold((false, 0_u32), |(_, mentions), u| {
                    (
                        true,
                        mentions.saturating_add(u.mentions.clamp(0, 1000) as u32),
                    )
                })
        })
    })
}

/// Text channels with unread messages in `guild`, muted or not.
pub(super) fn unread_channels(guild: GuildId) -> Vec<ChannelId> {
    counts().with_untracked(|all| {
        all.get(&guild).map_or_else(Vec::new, |rows| {
            rows.iter()
                .filter(|u| u.count > 0)
                .map(|u| u.channel_id)
                .collect()
        })
    })
}

/// The open server's chat subscription reported its unread channels.
pub(super) fn live(guild: Option<GuildId>, channels: &[Unread]) {
    if let Some(guild) = guild {
        bump(guild);
        counts().update(|all| {
            all.insert(guild, channels.to_vec());
        });
    }
}

/// A channel was marked read on this device.
pub(super) fn read(guild: GuildId, channel: ChannelId) {
    bump(guild);
    counts().update(|all| {
        if let Some(rows) = all.get_mut(&guild) {
            rows.retain(|u| u.channel_id != channel);
        }
    });
}

/// A message alert or unread hint arrived for `guild`; the open server updates live.
pub(super) fn changed(ui: Ui, guild: GuildId) {
    if open_server(ui) != Some(guild) {
        refresh(ui, guild);
    }
}

fn reset() {
    QUEUE.with_borrow_mut(|q| {
        let generation = q.generation.wrapping_add(1);
        *q = Queue {
            generation,
            ..Default::default()
        };
    });
    counts().set(HashMap::new());
}

fn refresh(ui: Ui, guild: GuildId) {
    let start = QUEUE.with_borrow_mut(|q| {
        if !q.waiting.contains(&guild) {
            q.waiting.push_back(guild);
        }
        !std::mem::replace(&mut q.running, true)
    });
    if start {
        leptos::task::spawn_local(work(ui));
    }
}

/// The next server whose interval elapsed, or how long until one does.
fn next(now: f64) -> Option<Result<GuildId, f64>> {
    QUEUE.with_borrow_mut(|q| {
        let ready = |g: &GuildId| q.last.get(g).map_or(0.0, |t| t + MIN_INTERVAL_MS - now);
        if let Some(index) = q.waiting.iter().position(|g| ready(g) <= 0.0) {
            return Some(Ok(q.waiting.remove(index)?));
        }
        let wait = q.waiting.iter().map(ready).reduce(f64::min);
        if wait.is_none() {
            q.running = false;
        }
        wait.map(Err)
    })
}

async fn work(ui: Ui) {
    let token = ui.token.get_untracked();
    let generation = QUEUE.with_borrow(|q| q.generation);
    let current = {
        let token = token.clone();
        move || {
            QUEUE.with_borrow(|q| q.generation) == generation && ui.token.get_untracked() == token
        }
    };
    gloo_timers::future::TimeoutFuture::new(SETTLE_MS).await;
    while current() {
        let guild = match next(js_sys::Date::now()) {
            None => return,
            Some(Err(wait)) => {
                gloo_timers::future::TimeoutFuture::new(wait.ceil() as u32).await;
                continue;
            }
            Some(Ok(guild)) => guild,
        };
        // The open server updates live from its subscription.
        if open_server(ui) == Some(guild)
            || !ui
                .guilds
                .with_untracked(|g| g.iter().any(|g| g.id == guild))
        {
            continue;
        }
        QUEUE.with_borrow_mut(|q| q.last.insert(guild, js_sys::Date::now()));
        let before = version(guild);
        let result = crate::account_client::api_request::<_, ChatResponse>(
            CHAT_PATH,
            &ChatRequest::Unread { guild_id: guild },
            token.as_deref(),
        )
        .await;
        if !current() {
            return;
        }
        if let Ok(ChatResponse::Unread { channels }) = result
            && version(guild) == before
            && open_server(ui) != Some(guild)
        {
            counts().update(|all| {
                all.insert(guild, channels);
            });
        }
        gloo_timers::future::TimeoutFuture::new(GAP_MS).await;
    }
}

/// Keeps the rail counts for the signed-in session.
pub(super) fn host(ui: Ui) {
    Effect::new(move |_| {
        ui.token.track();
        reset();
    });
    // Servers listed for the first time this session (launch, joins).
    Effect::new(move |_| {
        let guilds: Vec<GuildId> = ui.guilds.with(|g| g.iter().map(|g| g.id).collect());
        let fresh = QUEUE.with_borrow(|q| {
            guilds
                .iter()
                .filter(|g| !q.last.contains_key(g) && !q.waiting.contains(g))
                .copied()
                .collect::<Vec<_>>()
        });
        for guild in fresh {
            if counts().with_untracked(|all| !all.contains_key(&guild)) {
                untrack(|| changed(ui, guild));
            }
        }
    });
    // Hints were missed while the notification socket was down.
    Effect::new(move |before: Option<(bool, bool)>| {
        let connected = ui.notifications.connected.get();
        let (was_connected, seen) = before.unwrap_or_default();
        if connected && !was_connected && seen {
            for guild in ui
                .guilds
                .with_untracked(|g| g.iter().map(|g| g.id).collect::<Vec<_>>())
            {
                untrack(|| changed(ui, guild));
            }
        }
        (connected, seen || connected)
    });
}
