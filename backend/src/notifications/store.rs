use super::Candidate;
use crate::{
    auth::{
        Failure,
        store::{self as auth, connection, execute, query},
    },
    db::DbPool,
    permissions::{authorization::load, evaluator::effective},
};
use diesel::{Connection, PgConnection};
use thiscord_shared::{
    AccountId,
    notifications::*,
    permissions::{ChannelKind, InstanceRole, Permission},
};

pub(super) fn preferences(c: &mut PgConnection, actor: AccountId) -> Result<Preferences, Failure> {
    Ok(query(c, "SELECT settings || jsonb_build_object('revision',revision) AS data FROM notification_preferences WHERE account_id=$1::uuid", &[&actor.to_string()])?.pop().unwrap_or_default())
}
pub(super) fn authorize(
    c: &mut PgConnection,
    actor: AccountId,
    target: Target,
    kind: Option<Kind>,
) -> Result<(), Failure> {
    match target {
        Target::Channel {
            guild_id,
            channel_id,
        } => {
            execute(
                c,
                "SELECT id FROM guilds WHERE id=$1::uuid FOR SHARE",
                &[&guild_id.to_string()],
            )?;
            let state = load(c, guild_id, &[actor], Some(channel_id))?;
            let grants = effective(&state, actor, Some(channel_id));
            let channel = state
                .channels
                .iter()
                .find(|ch| ch.id == channel_id)
                .ok_or(Failure::Forbidden)?;
            if !state.members.iter().any(|m| m.account_id == actor)
                || !grants.contains(&Permission::ViewChannel)
                || (channel.kind == ChannelKind::Text && !grants.contains(&Permission::ReadHistory))
                || (kind == Some(Kind::GuildMessage) && channel.kind != ChannelKind::Text)
                || (matches!(kind, Some(Kind::VoiceJoin | Kind::VoiceLeave))
                    && (channel.kind != ChannelKind::Voice
                        || !grants.contains(&Permission::JoinVoice)))
            {
                return Err(Failure::Forbidden);
            }
        }
        Target::Conversation { conversation_id } => {
            crate::friends::store::pair_access(c, conversation_id, actor, false)?;
        }
        Target::Updates => {}
    }
    Ok(())
}
fn valid(delivery: Delivery) -> Result<(), Failure> {
    if delivery.volume > 100 {
        Err(Failure::Invalid(
            "Notification volume must be between 0 and 100",
        ))
    } else {
        Ok(())
    }
}
pub(super) fn dispatch(
    pool: &DbPool,
    token: &str,
    command: Request,
) -> Result<Preferences, Failure> {
    let mut c = connection(pool)?;
    let session = auth::authenticate(&mut c, token)?;
    drop(c);
    auth::rate_limit(
        pool,
        &format!("notifications:{}", session.account_id),
        None,
        !matches!(command, Request::Get),
    )?;
    let mut c = connection(pool)?;
    let mut guard = None;
    let mut release = None;
    let result = c.transaction(|c| {
        if !matches!(command, Request::Get) {
            execute(c, "SELECT id FROM accounts WHERE id=$1::uuid FOR NO KEY UPDATE", &[&session.account_id.to_string()])?;
        }
        auth::read_session(c, token, &session)?;
        let mut prefs = preferences(c, session.account_id)?;
        match command {
            Request::Get => return Ok(prefs),
            Request::PublishUpdate { version } => {
                execute(c, "SELECT singleton FROM instance FOR SHARE", &[])?;
                if crate::permissions::store::instance(c, session.account_id)?.role == InstanceRole::User { return Err(Failure::Forbidden); }
                // The announcement carries only a release version, never an executable URL.
                if !valid_version(&version) { return Err(Failure::Invalid("Use a numeric major.minor.patch release version")); }
                let changed = execute(c, "INSERT INTO notification_release(singleton,version) VALUES(TRUE,$1) ON CONFLICT(singleton) DO UPDATE SET version=EXCLUDED.version WHERE notification_release.version<>EXCLUDED.version", &[&version])?;
                if changed > 0 { release = Some(version); }
                return Ok(prefs);
            }
            Request::SetDefault { revision, kind, delivery } => {
                valid(delivery)?;
                if revision != prefs.revision { return Err(Failure::Conflict); }
                prefs.defaults.retain(|r| r.kind != kind);
                prefs.defaults.push(Rule { kind, delivery });
            }
            Request::SetSubscription { revision, target, delivery } => {
                if let Some(delivery) = delivery { valid(delivery)?; }
                if revision != prefs.revision { return Err(Failure::Conflict); }
                authorize(c, session.account_id, target, None)?;
                subscription(&mut prefs, target)?.delivery = delivery;
            }
            Request::Snooze { target, duration } => {
                authorize(c, session.account_id, target, None)?;
                subscription(&mut prefs, target)?.mute = duration.mute(chrono::Utc::now());
            }
            Request::DoNotDisturb { duration } => {
                // Like a snooze, this is a latest-wins toggle without a revision check.
                prefs.do_not_disturb = duration.mute(chrono::Utc::now());
            }
            Request::RemoveSubscription { revision, target } => {
                if revision != prefs.revision { return Err(Failure::Conflict); }
                // Deleting this account's preferences never grants source access.
                prefs.subscriptions.retain(|s| s.target != target);
            }
        }
        prefs.subscriptions.retain(|s| s.delivery.is_some() || s.mute.active(chrono::Utc::now()));
        prefs.revision += 1;
        execute(c, "INSERT INTO notification_preferences(account_id,revision,settings) VALUES($1::uuid,$2::bigint,$3::jsonb) ON CONFLICT(account_id) DO UPDATE SET revision=EXCLUDED.revision,settings=EXCLUDED.settings", &[&session.account_id.to_string(), &prefs.revision.to_string(), &serde_json::to_string(&prefs).map_err(|_| Failure::Unavailable)?])?;
        guard = Some(crate::chat::access::notification_preferences(session.account_id).pause());
        Ok(prefs)
    });
    if let Some(guard) = guard {
        guard.finish(result.is_ok());
    }
    if result.is_ok()
        && let Some(version) = release
    {
        super::publish(Candidate::release(version));
    }
    result
}
fn subscription(prefs: &mut Preferences, target: Target) -> Result<&mut Subscription, Failure> {
    if let Some(index) = prefs.subscriptions.iter().position(|s| s.target == target) {
        return Ok(&mut prefs.subscriptions[index]);
    }
    prefs
        .subscriptions
        .retain(|s| s.delivery.is_some() || s.mute.active(chrono::Utc::now()));
    if prefs.subscriptions.len() >= MAX_OVERRIDES {
        return Err(Failure::Invalid("Notification subscription limit reached"));
    }
    prefs.subscriptions.push(Subscription {
        target,
        delivery: None,
        mute: Mute::None,
    });
    Ok(prefs.subscriptions.last_mut().unwrap())
}
fn valid_version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    version.len() <= 64
        && parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u32>().is_ok()
                && (p.len() == 1 || !p.starts_with('0'))
        })
}
pub(super) struct Initial {
    pub preferences: Preferences,
    pub release: Option<String>,
    pub calls: Vec<Invitation>,
}
#[derive(serde::Deserialize)]
pub(super) struct Invitation {
    pub id: thiscord_shared::ids::CallId,
    pub conversation_id: thiscord_shared::ids::ConversationId,
    pub caller: AccountId,
    pub remaining_ms: u64,
    #[serde(default)]
    pub group: bool,
}
impl Invitation {
    pub fn candidate(&self, callee: AccountId) -> Candidate {
        let mut event = Candidate::new(
            Target::Conversation {
                conversation_id: self.conversation_id,
            },
            Kind::IncomingCall,
            "Incoming voice call".into(),
            Some(self.caller),
        );
        event.id = self.id.to_string();
        event.call_id = Some(self.id);
        event.recipients = Some(vec![callee]);
        event.group = self.group;
        event
    }
}
/// `groups`: the socket opted into group conversations (`GROUPS_QUERY`).
pub(super) fn initial(pool: &DbPool, token: &str, groups: bool) -> Result<Initial, Failure> {
    let mut c = connection(pool)?;
    let session = auth::authenticate(&mut c, token)?;
    c.transaction(|c| {
        auth::read_session(c, token, &session)?;
        let mut calls: Vec<Invitation> = query(c, "SELECT to_jsonb(v) || jsonb_build_object('remaining_ms', CEIL(EXTRACT(EPOCH FROM (v.expires_at-statement_timestamp()))*1000)::bigint) AS data FROM friend_calls v JOIN friendships f ON f.id=v.conversation_id WHERE v.callee=$1::uuid AND v.state='ringing' AND v.expires_at>statement_timestamp() AND f.state='accepted' ORDER BY v.expires_at LIMIT 1", &[&session.account_id.to_string()])?;
        if groups && calls.is_empty() {
            // Membership is current: leaving or removal deletes the ringing row.
            calls = query(c, "SELECT jsonb_build_object('id',k.id,'conversation_id',k.group_id,'caller',k.started_by,'group',true,'remaining_ms',CEIL(EXTRACT(EPOCH FROM (r.until-statement_timestamp()))*1000)::bigint) AS data FROM group_call_members r JOIN group_calls k ON k.id=r.call_id WHERE r.account_id=$1::uuid AND r.state='ringing' AND r.until>statement_timestamp() AND k.state='active' AND k.expires_at>statement_timestamp() AND k.started_by IS NOT NULL ORDER BY r.until LIMIT 1", &[&session.account_id.to_string()])?;
        }
        Ok(Initial {
            preferences: preferences(c, session.account_id)?,
            release: query(
                c,
                "SELECT to_jsonb(version) AS data FROM notification_release",
                &[],
            )?
            .pop(),
            // Authorization may wait on locks after the transaction starts. Use
            // statement time for both eligibility and the rounded-up duration.
            calls,
        })
    })
}
/// The target-level outcome of one full alert check for one recipient: target
/// authorization, preferences and guild icon. Reusable only with the access
/// epochs captured before that check (see `mod.rs`); account, session,
/// preference, guild and membership commits close those epochs.
#[derive(Clone)]
pub(super) struct AlertGrant {
    authorized: bool,
    preferences: Preferences,
    guild_icon_id: Option<thiscord_shared::GuildIconId>,
}
impl AlertGrant {
    /// What a client that keeps unread counts learns when `candidate` is no alert:
    /// only for channels this account may read.
    pub fn unread(&self, candidate: &Candidate) -> Option<ServerEvent> {
        match candidate.target {
            Target::Channel { guild_id, .. }
                if self.authorized && candidate.kind == Kind::GuildMessage =>
            {
                Some(ServerEvent::Unread { guild_id })
            }
            _ => None,
        }
    }
}
/// Guild channel alerts without a call. Private calls and ringing calls always
/// recheck the database, because their state changes without an access commit.
pub(super) fn reusable(candidate: &Candidate) -> bool {
    candidate.call_id.is_none()
        && matches!(candidate.target, Target::Channel { guild_id, channel_id } if guild_id.as_uuid() != channel_id.as_uuid())
}
/// Applies a target-level grant to one candidate; delivery preferences are
/// evaluated at this time (do-not-disturb and snoozes expire without writes).
pub(super) fn granted(candidate: Candidate, actor: AccountId, grant: &AlertGrant) -> Option<Alert> {
    if !grant.authorized
        || candidate.silent
        || candidate.actor == Some(actor)
        || candidate
            .recipients
            .as_ref()
            .is_some_and(|ids| !ids.contains(&actor))
    {
        return None;
    }
    let delivery =
        grant
            .preferences
            .delivery(candidate.target, candidate.kind, chrono::Utc::now())?;
    if !delivery.accepts(candidate.mentions.contains(&actor)) {
        return None;
    }
    Some(Alert {
        id: candidate.id,
        target: candidate.target,
        kind: candidate.kind,
        title: candidate.title,
        delivery,
        actor: candidate.actor,
        call_id: candidate.call_id,
        version: candidate.version,
        guild_icon_id: grant.guild_icon_id,
    })
}
/// Full check. Also returns the reusable grant for `reusable` candidates.
pub(super) fn alert(
    pool: &DbPool,
    token: &str,
    mut candidate: Candidate,
    groups: bool,
) -> Result<(Option<Alert>, Option<AlertGrant>), Failure> {
    let mut c = connection(pool)?;
    let session = auth::authenticate(&mut c, token)?;
    c.transaction(|c| {
        auth::read_session(c, token, &session)?;
        let actor = session.account_id;
        if candidate.actor == Some(actor) || candidate.recipients.as_ref().is_some_and(|ids| !ids.contains(&actor)) { return Ok((None, None)); }
        let reuse = reusable(&candidate);
        if let Target::Channel { guild_id, channel_id } = candidate.target && guild_id.as_uuid() == channel_id.as_uuid() {
            let mut conversation = query(c, "SELECT to_jsonb(conversation_id) AS data FROM friend_calls WHERE id=$1::uuid AND $2::uuid IN (caller,callee) AND state='active' AND expires_at>now()", &[&channel_id.to_string(), &actor.to_string()])?.pop();
            if conversation.is_none() && groups {
                // Group calls resolve to their group; membership is authorized below.
                conversation = query(c, "SELECT to_jsonb(group_id) AS data FROM group_calls WHERE id=$1::uuid AND state='active'", &[&channel_id.to_string()])?.pop();
                // Like group messages and rings: nothing across a block.
                if let Some(other) = candidate.actor && crate::safety::store::blocked(c, actor, other)? { return Ok((None, None)); }
            }
            let Some(conversation_id) = conversation else { return Ok((None, None)); };
            candidate.target = Target::Conversation { conversation_id };
        }
        if authorize(c, actor, candidate.target, Some(candidate.kind)).is_err() {
            // An unauthorized target stays unauthorized until an access commit.
            let grant = AlertGrant { authorized: false, preferences: Preferences::default(), guild_icon_id: None };
            return Ok((None, reuse.then_some(grant)));
        }
        // A call accepted, declined or expired while queued must not ring.
        if let Some(id) = candidate.call_id
            && query::<bool>(c, "SELECT to_jsonb(EXISTS(SELECT 1 FROM friend_calls WHERE id=$1::uuid AND callee=$2::uuid AND state='ringing' AND expires_at>now()) OR EXISTS(SELECT 1 FROM group_call_members r JOIN group_calls k ON k.id=r.call_id WHERE r.call_id=$1::uuid AND r.account_id=$2::uuid AND r.state='ringing' AND r.until>now() AND k.state='active')) AS data", &[&id.to_string(), &actor.to_string()])? != [true] { return Ok((None, None)); }
        let preferences = preferences(c, actor)?;
        let guild_icon_id = match candidate.target {
            Target::Channel { guild_id, .. } => query(c, "SELECT to_jsonb(id) AS data FROM guild_icons WHERE guild_id=$1::uuid", &[&guild_id.to_string()])?.pop(),
            _ => None,
        };
        let grant = AlertGrant { authorized: true, preferences, guild_icon_id };
        Ok((granted(candidate, actor, &grant), reuse.then_some(grant)))
    })
}
