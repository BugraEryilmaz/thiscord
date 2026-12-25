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
    AccountId, ChannelId, GuildId, MessageId,
    chat::*,
    pagination::{PageCursor, PageSize},
    permissions::*,
};
use uuid::Uuid;

pub(crate) fn checked<T>(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
    channel: Option<ChannelId>,
    permission: Option<Permission>,
    f: impl FnOnce(&mut PgConnection, AccountId, &GuildState) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let mut c = connection(pool)?;
    let session = auth::authenticate_actor(&mut c, token)?;
    checked_session(&mut c, token, &session, guild, channel, permission, f)
}
fn checked_session<T>(
    c: &mut PgConnection,
    token: &str,
    session: &auth::Session,
    guild: GuildId,
    channel: Option<ChannelId>,
    permission: Option<Permission>,
    f: impl FnOnce(&mut PgConnection, AccountId, &GuildState) -> Result<T, Failure>,
) -> Result<T, Failure> {
    session.require_guild(guild)?;
    c.transaction(|c| {
        // Bot accounts are owned by the guild and deleted with it. Lock their
        // guild before their account/session so cascade deletion cannot invert
        // the ordinary human account -> guild lock order.
        if session.bot_guild.is_none() {
            auth::read_session(c, token, session)?;
        }
        execute(
            c,
            "SELECT id FROM guilds WHERE id=$1::uuid FOR SHARE",
            &[&guild.to_string()],
        )?;
        if session.bot_guild.is_some() {
            auth::read_session(c, token, session)?;
        }
        let state = load(c, guild, &[session.account_id], channel)?;
        check_channel(&state, session.account_id, channel, permission)?;
        f(c, session.account_id, &state)
    })
}
pub(crate) fn check_channel(
    state: &GuildState,
    actor: AccountId,
    channel: Option<ChannelId>,
    permission: Option<Permission>,
) -> Result<Permissions, Failure> {
    if !state.members.iter().any(|m| m.account_id == actor) {
        return Err(Failure::Forbidden);
    }
    let permissions = effective(state, actor, channel);
    if let Some(ch) = channel
        && (!state
            .channels
            .iter()
            .any(|c| c.id == ch && c.kind == ChannelKind::Text)
            || !permissions.contains(&Permission::ViewChannel)
            || permission.is_some_and(|p| !permissions.contains(&p)))
    {
        return Err(Failure::Forbidden);
    }
    Ok(permissions)
}
pub(super) fn visible_voice_channels(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
) -> Result<Vec<ChannelId>, Failure> {
    let _timing = crate::performance::ROSTER.start();
    checked(pool, token, guild, None, None, |_, actor, state| {
        Ok(state
            .channels
            .iter()
            .filter(|channel| {
                channel.kind == ChannelKind::Voice
                    && effective(state, actor, Some(channel.id)).contains(&Permission::ViewChannel)
            })
            .map(|channel| channel.id)
            .collect())
    })
}
pub(super) fn message(c: &mut PgConnection, id: MessageId) -> Result<ChatMessage, Failure> {
    query(c,"SELECT to_jsonb(m)||jsonb_build_object('author_avatar_id',av.id,'username',COALESCE(a.username,'Deleted account'),'display_name',COALESCE(gm.nickname,NULLIF(a.display_name,''),a.username,'Deleted account')) AS data FROM messages m LEFT JOIN accounts a ON a.id=m.author_id LEFT JOIN guild_members gm ON gm.guild_id=m.guild_id AND gm.account_id=m.author_id LEFT JOIN account_avatars av ON av.account_id=m.author_id WHERE m.id=$1::uuid", &[&id.to_string()])?.pop().ok_or(Failure::Forbidden)
}
fn text(value: &str, has_attachments: bool) -> Result<(), Failure> {
    if (!has_attachments && value.trim().is_empty())
        || value.chars().count() > MAX_MESSAGE_CHARS
        || value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(Failure::Invalid(
            "Message must contain 1 to 4000 characters without control codes",
        ));
    }
    Ok(())
}
fn mentions(c: &mut PgConnection, guild: GuildId, content: &str) -> Result<String, Failure> {
    let names: std::collections::BTreeSet<String> = content
        .split_whitespace()
        .filter_map(|word| word.strip_prefix('@'))
        .map(|name| {
            name.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|name| !name.is_empty())
        .collect();
    let ids: Vec<AccountId> = if names.is_empty() {
        Vec::new()
    } else {
        query(
            c,
            "SELECT to_jsonb(a.id) AS data FROM accounts a JOIN guild_members m ON m.account_id=a.id WHERE m.guild_id=$1::uuid AND a.username IN (SELECT value FROM jsonb_array_elements_text($2::jsonb)) ORDER BY a.id",
            &[
                &guild.to_string(),
                &serde_json::to_string(&names).map_err(|_| Failure::Unavailable)?,
            ],
        )?
    };
    if ids.len() > 20 {
        return Err(Failure::Invalid("At most 20 mentions per message"));
    }
    serde_json::to_string(&ids).map_err(|_| Failure::Unavailable)
}
pub(super) fn history(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
    before: Option<PageCursor>,
    limit: PageSize,
    actor: AccountId,
) -> Result<History, Failure> {
    // Keep history and its event cursor consistent with same-channel commits.
    execute(
        c,
        "SELECT id FROM channels WHERE guild_id=$1::uuid AND id=$2::uuid FOR SHARE",
        &[&guild.to_string(), &channel.to_string()],
    )?;
    let (at, id) = before
        .map(|p| {
            let (at, id) = p.position();
            (at.to_rfc3339(), id.to_string())
        })
        .unwrap_or_else(|| ("infinity".into(), Uuid::nil().to_string()));
    let mut messages: Vec<ChatMessage> = query(
        c,
        "SELECT to_jsonb(m)||jsonb_build_object('author_avatar_id',av.id,'username',COALESCE(a.username,'Deleted account'),'display_name',COALESCE(gm.nickname,NULLIF(a.display_name,''),a.username,'Deleted account')) AS data FROM messages m LEFT JOIN accounts a ON a.id=m.author_id LEFT JOIN guild_members gm ON gm.guild_id=m.guild_id AND gm.account_id=m.author_id LEFT JOIN account_avatars av ON av.account_id=m.author_id WHERE m.guild_id=$1::uuid AND m.channel_id=$2::uuid AND (m.created_at,m.id)<($3::timestamptz,$4::uuid) ORDER BY m.created_at DESC,m.id DESC LIMIT $5::integer",
        &[
            &guild.to_string(),
            &channel.to_string(),
            &at,
            &id,
            &(limit.get() + 1).to_string(),
        ],
    )?;
    super::rich::hydrate(c, actor, &mut messages)?;
    let more = messages.len() > usize::from(limit.get());
    messages.truncate(usize::from(limit.get()));
    messages.reverse();
    let older = if more {
        messages
            .first()
            .map(|m| PageCursor::new(m.created_at, m.id.as_uuid()))
    } else {
        None
    };
    let event_cursor=query::<i64>(c,"SELECT to_jsonb(COALESCE(max(sequence),0)) AS data FROM message_events WHERE guild_id=$1::uuid AND channel_id=$2::uuid", &[&guild.to_string(),&channel.to_string()])?.pop().unwrap_or(0);
    Ok(History {
        messages,
        older,
        event_cursor,
    })
}
pub(super) fn dispatch(
    pool: &DbPool,
    token: &str,
    command: ChatRequest,
) -> Result<(ChatResponse, Option<super::notifications::Change>), Failure> {
    let mut c = connection(pool)?;
    let session = auth::authenticate_actor(&mut c, token)?;
    drop(c);
    auth::rate_limit(
        pool,
        &format!("chat:{}", session.account_id),
        None,
        matches!(
            command,
            ChatRequest::Send { .. }
                | ChatRequest::Edit { .. }
                | ChatRequest::Delete { .. }
                | ChatRequest::React { .. }
                | ChatRequest::Pin { .. }
        ),
    )?;
    let (guild, channel, need) = match &command {
        ChatRequest::Unread { guild_id } | ChatRequest::MemberProfile { guild_id, .. } => {
            (*guild_id, None, None)
        }
        ChatRequest::Pins {
            guild_id,
            channel_id,
        }
        | ChatRequest::EditHistory {
            guild_id,
            channel_id,
            ..
        }
        | ChatRequest::Context {
            guild_id,
            channel_id,
            ..
        }
        | ChatRequest::React {
            guild_id,
            channel_id,
            ..
        }
        | ChatRequest::Pin {
            guild_id,
            channel_id,
            ..
        } => (*guild_id, Some(*channel_id), Some(Permission::ReadHistory)),
        ChatRequest::History {
            guild_id,
            channel_id,
            ..
        }
        | ChatRequest::Read {
            guild_id,
            channel_id,
            ..
        } => (*guild_id, Some(*channel_id), Some(Permission::ReadHistory)),
        ChatRequest::MentionSuggestions {
            guild_id,
            channel_id,
            ..
        }
        | ChatRequest::Send {
            guild_id,
            channel_id,
            ..
        } => (*guild_id, Some(*channel_id), Some(Permission::SendMessages)),
        ChatRequest::Edit {
            guild_id,
            channel_id,
            ..
        }
        | ChatRequest::Delete {
            guild_id,
            channel_id,
            ..
        } => (*guild_id, Some(*channel_id), None),
    };
    let mut c = connection(pool)?;
    let mut change = None;
    let mut notification_recipients = vec![];
    // Who else's counts a deletion or a read changed, and where.
    let mut recounted = None;
    let is_send = matches!(command, ChatRequest::Send { .. });
    let response = checked_session(
        &mut c,
        token,
        &session,
        guild,
        channel,
        need,
        |c, actor, state| {
            if matches!(
                command,
                ChatRequest::Send { .. }
                    | ChatRequest::Edit { .. }
                    | ChatRequest::Delete { .. }
                    | ChatRequest::React { .. }
                    | ChatRequest::Pin { .. }
            ) {
                execute(
                    c,
                    "SELECT id FROM channels WHERE guild_id=$1::uuid AND id=$2::uuid FOR UPDATE",
                    &[
                        &guild.to_string(),
                        &channel.ok_or(Failure::Forbidden)?.to_string(),
                    ],
                )?;
            }
            let mut response = match command {
                ChatRequest::MentionSuggestions { query: search, .. } => {
                    if search.chars().count() > MAX_MENTION_QUERY_CHARS
                        || search.chars().any(char::is_control)
                    {
                        return Err(Failure::Invalid("Invalid mention search"));
                    }
                    // Literal substring matching (including % and _), scoped to
                    // membership. The requester passed current channel checks above.
                    let members = query(
                        c,
                        "SELECT jsonb_build_object('account_id',a.id,'username',a.username,'display_name',COALESCE(m.nickname,NULLIF(a.display_name,''),a.username)) AS data FROM accounts a JOIN guild_members m ON m.account_id=a.id WHERE m.guild_id=$1::uuid AND (strpos(lower(COALESCE(m.nickname,'')),lower($2))>0 OR strpos(lower(a.display_name),lower($2))>0 OR strpos(a.username,lower($2))>0) ORDER BY (strpos(lower(COALESCE(m.nickname,a.display_name)),lower($2))=1 OR strpos(a.username,lower($2))=1) DESC, lower(COALESCE(m.nickname,NULLIF(a.display_name,''),a.username)), a.username, a.id LIMIT $3::integer",
                        &[
                            &guild.to_string(),
                            search.trim(),
                            &MENTION_SUGGESTION_LIMIT.to_string(),
                        ],
                    )?;
                    Ok(ChatResponse::MentionSuggestions { members })
                }
                ChatRequest::History {
                    channel_id,
                    before,
                    limit,
                    ..
                } => Ok::<_, Failure>(ChatResponse::History {
                    history: history(c, guild, channel_id, before, limit, actor)?,
                }),
                ChatRequest::Send {
                    channel_id,
                    client_id,
                    content,
                    attachment_ids,
                    reply_to,
                    mut spoilers,
                    ..
                } => {
                    if reply_to.is_some() {
                        check_channel(
                            state,
                            actor,
                            Some(channel_id),
                            Some(Permission::ReadHistory),
                        )?;
                    }
                    text(&content, !attachment_ids.is_empty())?;
                    super::attachments::validate_ids(&attachment_ids)?;
                    super::attachments::validate_spoilers(&attachment_ids, &spoilers)?;
                    spoilers.sort();
                    let existing: Vec<serde_json::Value> = query(
                        c,
                        "SELECT jsonb_build_object('id',id,'guild_id',guild_id,'channel_id',channel_id,'request_hash',request_hash) AS data FROM messages WHERE author_id=$1::uuid AND client_id=$2::uuid",
                        &[&actor.to_string(), &client_id.to_string()],
                    )?;
                    // Preserve legacy text-only hashes across deployment upgrades.
                    let hash = if reply_to.is_some() && !spoilers.is_empty() {
                        format!(
                            "reply-spoilers:{}",
                            auth::digest(
                                &serde_json::to_string(&(
                                    &content,
                                    &attachment_ids,
                                    reply_to,
                                    &spoilers
                                ))
                                .map_err(|_| Failure::Unavailable)?
                            )
                        )
                    } else if reply_to.is_some() {
                        format!(
                            "reply:{}",
                            auth::digest(
                                &serde_json::to_string(&(&content, &attachment_ids, reply_to))
                                    .map_err(|_| Failure::Unavailable)?
                            )
                        )
                    } else if attachment_ids.is_empty() {
                        auth::digest(&content)
                    } else if !spoilers.is_empty() {
                        // Spoiler marks are part of the payload; sends without
                        // them keep the earlier hash schemes.
                        format!(
                            "spoilers:{}",
                            auth::digest(
                                &serde_json::to_string(&(&content, &attachment_ids, &spoilers))
                                    .map_err(|_| Failure::Unavailable)?
                            )
                        )
                    } else {
                        format!(
                            "attachments:{}",
                            auth::digest(
                                &serde_json::to_string(&(&content, &attachment_ids))
                                    .map_err(|_| Failure::Unavailable)?
                            )
                        )
                    };
                    if let Some(old) = existing.first() {
                        if old["guild_id"] != guild.to_string()
                            || old["channel_id"] != channel_id.to_string()
                            || old["request_hash"] != hash
                        {
                            return Err(Failure::Conflict);
                        }
                        let id = serde_json::from_value(old["id"].clone())
                            .map_err(|_| Failure::Unavailable)?;
                        let existing = message(c, id)?;
                        return Ok(ChatResponse::Message {
                            message: Box::new(super::rich::one(c, actor, existing)?),
                        });
                    }
                    if let Some(target) = reply_to {
                        check_channel(
                            state,
                            actor,
                            Some(channel_id),
                            Some(Permission::ReadHistory),
                        )?;
                        let target = message(c, target)?;
                        if target.guild_id != guild
                            || target.channel_id != channel_id
                            || target.deleted
                        {
                            return Err(Failure::Forbidden);
                        }
                    }
                    let id = MessageId::from_uuid(Uuid::new_v4());
                    // Channel writes share the channel lock. Make timestamp ordering monotonic even if the clock steps back.
                    let mentions = mentions(c, guild, &content)?;
                    let inserted = execute(
                        c,
                        "INSERT INTO messages(id,guild_id,channel_id,author_id,client_id,request_hash,content,mentions,created_at) VALUES($1::uuid,$2::uuid,$3::uuid,$4::uuid,$5::uuid,$6,$7,$8::jsonb,GREATEST(clock_timestamp(),COALESCE((SELECT max(created_at)+interval '1 microsecond' FROM messages WHERE guild_id=$2::uuid AND channel_id=$3::uuid),clock_timestamp()))) ON CONFLICT(author_id,client_id) DO NOTHING",
                        &[
                            &id.to_string(),
                            &guild.to_string(),
                            &channel_id.to_string(),
                            &actor.to_string(),
                            &client_id.to_string(),
                            &hash,
                            &content,
                            &mentions,
                        ],
                    )?;
                    if inserted == 0 {
                        // A simultaneous reuse in another channel/guild bypasses our
                        // channel lock. The unique author/client key chooses one winner.
                        return Err(Failure::Conflict);
                    }
                    if let Some(target) = reply_to {
                        execute(
                            c,
                            "UPDATE messages SET reply_to=$2::uuid WHERE id=$1::uuid",
                            &[&id.to_string(), &target.to_string()],
                        )?;
                    }
                    super::attachments::attach(
                        c,
                        actor,
                        guild,
                        channel_id,
                        id,
                        &attachment_ids,
                        &spoilers,
                    )?;
                    event(c, guild, channel_id, id)?;
                    notification_recipients = crate::notifications::guild_recipients(c, guild)?;
                    change = Some(super::notifications::Change::Message(guild, channel_id));
                    Ok(ChatResponse::Message {
                        message: Box::new(message(c, id)?),
                    })
                }
                ChatRequest::Edit {
                    channel_id,
                    message_id,
                    revision,
                    content,
                    ..
                } => {
                    let old = message(c, message_id)?;
                    scope(&old, guild, channel_id, revision)?;
                    if old.author_id != Some(actor)
                        || !effective(state, actor, Some(channel_id))
                            .contains(&Permission::EditOwnMessages)
                    {
                        return Err(Failure::Forbidden);
                    }
                    text(&content, !old.attachments.is_empty())?;
                    if old.content == content {
                        return Ok(ChatResponse::Message {
                            message: Box::new(response_message(c, actor, state, old)?),
                        });
                    }
                    let mentions = mentions(c, guild, &content)?;
                    let at = keep_version(c, "message_edits", "messages", message_id)?;
                    execute(
                        c,
                        "UPDATE messages SET content=$2,mentions=$3::jsonb,edited_at=$4::timestamptz,revision=revision+1 WHERE id=$1::uuid",
                        &[&message_id.to_string(), &content, &mentions, &at],
                    )?;
                    event(c, guild, channel_id, message_id)?;
                    change = Some(super::notifications::Change::Message(guild, channel_id));
                    Ok(ChatResponse::Message {
                        message: Box::new(message(c, message_id)?),
                    })
                }
                ChatRequest::Delete {
                    channel_id,
                    message_id,
                    revision,
                    ..
                } => {
                    let old = message(c, message_id)?;
                    scope(&old, guild, channel_id, revision)?;
                    let p = effective(state, actor, Some(channel_id));
                    if !(p.contains(&Permission::ManageMessages)
                        || (old.author_id == Some(actor)
                            && p.contains(&Permission::DeleteOwnMessages)))
                    {
                        return Err(Failure::Forbidden);
                    }
                    execute(
                        c,
                        "UPDATE messages SET deleted=TRUE,pinned=FALSE,reply_to=NULL,content='',mentions='[]',attachments='[]',edited_at=clock_timestamp(),revision=revision+1 WHERE id=$1::uuid",
                        &[&message_id.to_string()],
                    )?;
                    execute(
                        c,
                        "DELETE FROM attachments WHERE message_id=$1::uuid",
                        &[&message_id.to_string()],
                    )?;
                    execute(
                        c,
                        "DELETE FROM message_edits WHERE message_id=$1::uuid",
                        &[&message_id.to_string()],
                    )?;
                    event(c, guild, channel_id, message_id)?;
                    recounted = Some((
                        channel_id,
                        crate::notifications::guild_recipients(c, guild)?,
                    ));
                    change = Some(super::notifications::Change::Message(guild, channel_id));
                    Ok(ChatResponse::Message {
                        message: Box::new(message(c, message_id)?),
                    })
                }
                ChatRequest::React {
                    channel_id,
                    message_id,
                    emoji,
                    present,
                    ..
                } => {
                    check_channel(
                        state,
                        actor,
                        Some(channel_id),
                        Some(Permission::SendMessages),
                    )?;
                    if super::rich::react(c, actor, guild, channel_id, message_id, &emoji, present)?
                    {
                        event(c, guild, channel_id, message_id)?;
                        change = Some(super::notifications::Change::Message(guild, channel_id));
                    }
                    Ok(ChatResponse::Message {
                        message: Box::new(message(c, message_id)?),
                    })
                }
                ChatRequest::Pin {
                    channel_id,
                    message_id,
                    revision,
                    pinned,
                    ..
                } => {
                    check_channel(
                        state,
                        actor,
                        Some(channel_id),
                        Some(Permission::ManageMessages),
                    )?;
                    let old = message(c, message_id)?;
                    scope(&old, guild, channel_id, revision)?;
                    if old.pinned != pinned {
                        super::rich::pin(c, guild, channel_id, message_id, pinned)?;
                        event(c, guild, channel_id, message_id)?;
                        change = Some(super::notifications::Change::Message(guild, channel_id));
                    }
                    Ok(ChatResponse::Message {
                        message: Box::new(message(c, message_id)?),
                    })
                }
                ChatRequest::EditHistory {
                    channel_id,
                    message_id,
                    ..
                } => {
                    // Serialize with same-channel edits and deletions.
                    execute(
                        c,
                        "SELECT id FROM channels WHERE guild_id=$1::uuid AND id=$2::uuid FOR SHARE",
                        &[&guild.to_string(), &channel_id.to_string()],
                    )?;
                    let current = message(c, message_id)?;
                    if current.guild_id != guild
                        || current.channel_id != channel_id
                        || current.deleted
                    {
                        return Err(Failure::Forbidden);
                    }
                    Ok(ChatResponse::EditHistory {
                        history: versions(c, "message_edits", message_id)?,
                    })
                }
                ChatRequest::Pins { channel_id, .. } => Ok(ChatResponse::Pins {
                    messages: super::rich::pins(c, actor, guild, channel_id)?,
                }),
                ChatRequest::Context {
                    channel_id,
                    message_id,
                    ..
                } => Ok(ChatResponse::History {
                    history: super::rich::context(c, actor, guild, channel_id, message_id)?,
                }),
                ChatRequest::Read {
                    channel_id,
                    through,
                    ..
                } => {
                    if through < 0 {
                        return Err(Failure::Invalid("Invalid read position"));
                    }
                    let advanced = execute(
                        c,
                        "INSERT INTO channel_reads(guild_id,channel_id,account_id,through) SELECT $1::uuid,$2::uuid,$3::uuid,position FROM (SELECT LEAST($4::bigint,COALESCE((SELECT max(sequence) FROM messages WHERE guild_id=$1::uuid AND channel_id=$2::uuid),0)) AS position) p WHERE position>0 ON CONFLICT(guild_id,channel_id,account_id) DO UPDATE SET through=EXCLUDED.through WHERE channel_reads.through<EXCLUDED.through",
                        &[
                            &guild.to_string(),
                            &channel_id.to_string(),
                            &actor.to_string(),
                            &through.to_string(),
                        ],
                    )?;
                    if advanced > 0 {
                        recounted = Some((channel_id, vec![actor]));
                        change = Some(super::notifications::Change::Read(guild, actor));
                    }
                    Ok(ChatResponse::Done)
                }
                ChatRequest::Unread { .. } => Ok(ChatResponse::Unread {
                    channels: unread(c, guild, actor, state)?,
                }),
                ChatRequest::MemberProfile { account_id, .. } => Ok(ChatResponse::MemberProfile {
                    profile: super::members::profile(c, guild, actor, account_id)?,
                }),
            }?;
            if let ChatResponse::Message { message } = &mut response {
                **message = response_message(c, actor, state, (**message).clone())?;
            }
            Ok(response)
        },
    )?;
    if let Some((channel, recipients)) = recounted {
        crate::notifications::unread_changed(guild, channel, recipients);
    }
    if is_send
        && change.is_some()
        && let ChatResponse::Message { message } = &response
    {
        use thiscord_shared::notifications::{Kind, Target};
        let mut event = crate::notifications::Candidate::new(
            Target::Channel {
                guild_id: guild,
                channel_id: message.channel_id,
            },
            Kind::GuildMessage,
            format!("{} sent a message", message.display_name()),
            message.author_id,
        );
        event.id = message.id.to_string();
        event.mentions = message.mentions.clone();
        event.recipients = Some(notification_recipients);
        crate::notifications::publish(event);
        if session.bot_guild.is_none() {
            crate::bots::publish((**message).clone());
        }
    }
    Ok((response, change))
}

/// Copies the current text into an edit-history table before an edit and keeps
/// only the newest [`MAX_EDIT_HISTORY`] versions. Returns the edit time, which
/// the caller stores as the message's `edited_at` so versions chain exactly.
/// `table`/`source` are fixed identifiers chosen by callers, never input.
pub(crate) fn keep_version(
    c: &mut PgConnection,
    table: &'static str,
    source: &'static str,
    id: MessageId,
) -> Result<String, Failure> {
    let (insert, prune) = match (table, source) {
        ("message_edits", "messages") => (
            "INSERT INTO message_edits(message_id,content,created_at,replaced_at) SELECT id,content,COALESCE(edited_at,created_at),clock_timestamp() FROM messages WHERE id=$1::uuid RETURNING to_jsonb(replaced_at) AS data",
            "DELETE FROM message_edits WHERE message_id=$1::uuid AND id NOT IN (SELECT id FROM message_edits WHERE message_id=$1::uuid ORDER BY id DESC LIMIT $2::integer)",
        ),
        ("direct_message_edits", "direct_messages") => (
            "INSERT INTO direct_message_edits(message_id,content,created_at,replaced_at) SELECT id,content,COALESCE(edited_at,created_at),clock_timestamp() FROM direct_messages WHERE id=$1::uuid RETURNING to_jsonb(replaced_at) AS data",
            "DELETE FROM direct_message_edits WHERE message_id=$1::uuid AND id NOT IN (SELECT id FROM direct_message_edits WHERE message_id=$1::uuid ORDER BY id DESC LIMIT $2::integer)",
        ),
        _ => return Err(Failure::Unavailable),
    };
    let at: thiscord_shared::Timestamp = query(c, insert, &[&id.to_string()])?
        .pop()
        .ok_or(Failure::Forbidden)?;
    execute(c, prune, &[&id.to_string(), &MAX_EDIT_HISTORY.to_string()])?;
    Ok(at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
}

/// Previous versions, newest first. Callers authorize reading the message first.
pub(crate) fn versions(
    c: &mut PgConnection,
    table: &'static str,
    id: MessageId,
) -> Result<EditHistory, Failure> {
    let sql = match table {
        "message_edits" => {
            "SELECT jsonb_build_object('content',content,'created_at',created_at,'replaced_at',replaced_at) AS data FROM message_edits WHERE message_id=$1::uuid ORDER BY id DESC LIMIT $2::integer"
        }
        "direct_message_edits" => {
            "SELECT jsonb_build_object('content',content,'created_at',created_at,'replaced_at',replaced_at) AS data FROM direct_message_edits WHERE message_id=$1::uuid ORDER BY id DESC LIMIT $2::integer"
        }
        _ => return Err(Failure::Unavailable),
    };
    Ok(EditHistory {
        message_id: id,
        versions: query(c, sql, &[&id.to_string(), &MAX_EDIT_HISTORY.to_string()])?,
    })
}

fn response_message(
    c: &mut PgConnection,
    actor: AccountId,
    state: &GuildState,
    message: ChatMessage,
) -> Result<ChatMessage, Failure> {
    let mut message = super::rich::one(c, actor, message)?;
    if !effective(state, actor, Some(message.channel_id)).contains(&Permission::ReadHistory)
        && let Some(reply) = &mut message.reply
    {
        reply.preview = None;
        reply.target_revision = None;
    }
    Ok(message)
}

fn scope(
    message: &ChatMessage,
    guild: GuildId,
    channel: ChannelId,
    revision: i32,
) -> Result<(), Failure> {
    if message.guild_id != guild || message.channel_id != channel {
        return Err(Failure::Forbidden);
    }
    if message.revision != revision || message.deleted {
        return Err(Failure::Conflict);
    }
    Ok(())
}
fn event(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
    id: MessageId,
) -> Result<(), Failure> {
    execute(
        c,
        "INSERT INTO message_events(guild_id,channel_id,message_id) VALUES($1::uuid,$2::uuid,$3::uuid)",
        &[&guild.to_string(), &channel.to_string(), &id.to_string()],
    )?;
    Ok(())
}

pub(super) struct Poll {
    pub events: Vec<(i64, ChatMessage)>,
    pub members: Vec<OnlineMember>,
}
#[derive(Clone, Copy)]
pub(super) struct Refresh {
    pub messages: bool,
    pub presence: bool,
    pub unread: bool,
}

pub(super) fn poll_updates(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
    channel: ChannelId,
    cursor: i64,
    messages: bool,
    presence: bool,
) -> Result<Poll, Failure> {
    checked(
        pool,
        token,
        guild,
        Some(channel),
        Some(Permission::ReadHistory),
        |c, actor, state| poll_checked(c, actor, state, channel, cursor, messages, presence),
    )
}
fn poll_checked(
    c: &mut PgConnection,
    actor: AccountId,
    state: &GuildState,
    channel: ChannelId,
    cursor: i64,
    messages: bool,
    presence: bool,
) -> Result<Poll, Failure> {
    check_channel(state, actor, Some(channel), Some(Permission::ReadHistory))?;
    poll_read(
        c,
        actor,
        state.guild.id,
        channel,
        cursor,
        messages,
        presence,
    )
}
/// One page of message events after `cursor`, before per-account hydration.
pub(super) fn events(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
    cursor: i64,
) -> Result<Vec<(i64, ChatMessage)>, Failure> {
    query(
        c,
        "SELECT jsonb_build_array(e.sequence,to_jsonb(m)||jsonb_build_object('author_avatar_id',av.id,'username',COALESCE(a.username,'Deleted account'),'display_name',COALESCE(gm.nickname,NULLIF(a.display_name,''),a.username,'Deleted account'))) AS data FROM message_events e JOIN messages m ON m.id=e.message_id LEFT JOIN accounts a ON a.id=m.author_id LEFT JOIN guild_members gm ON gm.guild_id=m.guild_id AND gm.account_id=m.author_id LEFT JOIN account_avatars av ON av.account_id=m.author_id WHERE e.guild_id=$1::uuid AND e.channel_id=$2::uuid AND e.sequence>$3::bigint ORDER BY e.sequence LIMIT 100",
        &[
            &guild.to_string(),
            &channel.to_string(),
            &cursor.to_string(),
        ],
    )
}
/// Events and presence for a subscriber whose channel access the caller verified.
fn poll_read(
    c: &mut PgConnection,
    actor: AccountId,
    guild: GuildId,
    channel: ChannelId,
    cursor: i64,
    messages: bool,
    presence: bool,
) -> Result<Poll, Failure> {
    let mut events = if messages {
        events(c, guild, channel, cursor)?
    } else {
        Vec::new()
    };
    let mut hydrated: Vec<_> = events.iter().map(|(_, m)| m.clone()).collect();
    super::rich::hydrate(c, actor, &mut hydrated)?;
    for ((_, message), rich) in events.iter_mut().zip(hydrated) {
        *message = rich;
    }
    let members = if presence {
        presence_list(c, guild, channel)?
    } else {
        Vec::new()
    };
    Ok(Poll { events, members })
}
/// Present members who may view the channel. The filter depends only on each
/// listed member's own grants, so every authorized viewer of the channel gets
/// the same list (a viewer is listed only when it, too, may view the channel).
pub(super) fn presence_list(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
) -> Result<Vec<OnlineMember>, Failure> {
    let members = members(c, guild, channel)?;
    // Presence has its own bounded set of actors. Evaluate only those
    // members and the selected channel.
    let accounts: Vec<_> = members.iter().map(|m| m.account_id).collect();
    if accounts.is_empty() {
        return Ok(members);
    }
    let state = load(c, guild, &accounts, Some(channel))?;
    Ok(members
        .into_iter()
        .filter(|m| {
            effective(&state, m.account_id, Some(channel)).contains(&Permission::ViewChannel)
        })
        .collect())
}

/// What one subscriber's last full database check established: the actor and
/// every text channel it may view and read. Only reusable together with the
/// access epochs captured before that check (see `session.rs`); any access
/// commit for the account, session, guild or membership closes those epochs.
#[derive(Clone)]
pub(super) struct Grant {
    pub actor: AccountId,
    pub readable: std::sync::Arc<[ChannelId]>,
}
pub(super) fn grant(state: &GuildState, actor: AccountId) -> Grant {
    Grant {
        actor,
        readable: readable(state, actor).into(),
    }
}
fn readable(state: &GuildState, actor: AccountId) -> Vec<ChannelId> {
    state
        .channels
        .iter()
        .filter(|ch| {
            let p = effective(state, actor, Some(ch.id));
            ch.kind == ChannelKind::Text
                && p.contains(&Permission::ViewChannel)
                && p.contains(&Permission::ReadHistory)
        })
        .map(|ch| ch.id)
        .collect()
}
pub(super) type Refreshed = (Option<Vec<Unread>>, Option<Poll>);

/// Full check: authenticate, lock the session and guild, evaluate current grants.
pub(super) fn refresh(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
    channel: Option<ChannelId>,
    cursor: i64,
    work: Refresh,
) -> Result<(Refreshed, Grant), Failure> {
    let _timing = crate::performance::REFRESH.start();
    // Guild-wide grants: unread counts need them and they form the reusable grant.
    checked(
        pool,
        token,
        guild,
        None,
        Some(Permission::ReadHistory),
        |c, actor, state| {
            let unread = work
                .unread
                .then(|| unread(c, guild, actor, state))
                .transpose()?;
            let poll = channel
                .filter(|_| work.messages || work.presence)
                .map(|ch| poll_checked(c, actor, state, ch, cursor, work.messages, work.presence))
                .transpose()?;
            Ok(((unread, poll), grant(state, actor)))
        },
    )
}

/// Delivery between full checks, for a caller holding a fresh epoch-fenced
/// grant. Reads one consistent read-only snapshot without session or guild row
/// locks; a concurrent access commit closes the caller's epochs before delivery.
pub(super) fn refresh_granted(
    pool: &DbPool,
    guild: GuildId,
    channel: Option<ChannelId>,
    cursor: i64,
    work: Refresh,
    grant: &Grant,
) -> Result<Refreshed, Failure> {
    let _timing = crate::performance::REFRESH_GRANTED.start();
    if !(work.messages || work.presence || work.unread) {
        return Ok((None, None));
    }
    let mut c = connection(pool)?;
    c.build_transaction()
        .read_only()
        .repeatable_read()
        .run(|c| {
            let unread = work
                .unread
                .then(|| unread_readable(c, guild, grant.actor, &grant.readable))
                .transpose()?;
            let poll = channel
                .filter(|_| work.messages || work.presence)
                .map(|ch| {
                    if !grant.readable.contains(&ch) {
                        return Err(Failure::Forbidden);
                    }
                    poll_read(
                        c,
                        grant.actor,
                        guild,
                        ch,
                        cursor,
                        work.messages,
                        work.presence,
                    )
                })
                .transpose()?;
            Ok((unread, poll))
        })
}
fn members(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
) -> Result<Vec<OnlineMember>, Failure> {
    presence_state(c, guild, channel, true)
}

// Inactive typing uses -infinity. The stored snapshot includes unprocessed expiries,
// allowing the lease/typing reaper to publish each visible transition just once.
fn presence_state(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
    live: bool,
) -> Result<Vec<OnlineMember>, Failure> {
    query(
        c,
        "SELECT jsonb_build_object('account_id',p.account_id,'username',a.username,'display_name',COALESCE(gm.nickname,a.display_name),'typing',bool_or(p.typing_until>CASE WHEN $3::boolean THEN now() ELSE '-infinity'::timestamptz END),'avatar_id',(SELECT v.id FROM account_avatars v WHERE v.account_id=p.account_id)) AS data FROM chat_presence p JOIN accounts a ON a.id=p.account_id LEFT JOIN guild_members gm ON gm.guild_id=p.guild_id AND gm.account_id=p.account_id WHERE p.guild_id=$1::uuid AND p.channel_id=$2::uuid AND (NOT $3::boolean OR p.expires_at>now()) GROUP BY p.account_id,a.username,a.display_name,gm.nickname ORDER BY a.username",
        &[&guild.to_string(), &channel.to_string(), &live.to_string()],
    )
}

/// Removes expired leases and typing flags; returns whether any row changed.
fn reap_presence(
    c: &mut PgConnection,
    guild: GuildId,
    channel: ChannelId,
) -> Result<bool, Failure> {
    let reaped = execute(
        c,
        "DELETE FROM chat_presence WHERE guild_id=$1::uuid AND channel_id=$2::uuid AND expires_at<=now()",
        &[&guild.to_string(), &channel.to_string()],
    )?;
    let expired = execute(
        c,
        "UPDATE chat_presence SET typing_until='-infinity' WHERE guild_id=$1::uuid AND channel_id=$2::uuid AND typing_until<>'-infinity' AND typing_until<=now()",
        &[&guild.to_string(), &channel.to_string()],
    )?;
    Ok(reaped + expired > 0)
}

// Only writers publish presence hints. Reading/delivering a snapshot never does.
pub(super) fn presence(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
    channel: ChannelId,
    connection_id: Uuid,
    typing: Option<bool>,
) -> Result<Permissions, Failure> {
    let (changed, permissions) = checked(
        pool,
        token,
        guild,
        Some(channel),
        Some(Permission::ReadHistory),
        |c, actor, state| {
            if typing == Some(true)
                && !effective(state, actor, Some(channel)).contains(&Permission::SendMessages)
            {
                return Err(Failure::Forbidden);
            }
            if typing.is_none() {
                // Subscribe, lease renewal and typing expiry: the visible list can
                // change only through a reaped lease, an expired typing flag or a
                // new connection row. Count those instead of comparing the whole
                // list, so no channel lock is needed: each writer publishes its own
                // changes, and concurrent list comparisons at worst publish an
                // extra wake-up (as does a new row of an already present account).
                let changed = reap_presence(c, guild, channel)?;
                let inserted = query::<bool>(
                    c,
                    "INSERT INTO chat_presence(id,guild_id,channel_id,account_id,typing_until) VALUES($1::uuid,$2::uuid,$3::uuid,$4::uuid,'-infinity') ON CONFLICT(id) DO UPDATE SET expires_at=now()+interval '35 seconds' RETURNING to_jsonb(xmax = 0) AS data",
                    &[
                        &connection_id.to_string(),
                        &guild.to_string(),
                        &channel.to_string(),
                        &actor.to_string(),
                    ],
                )?;
                return Ok((
                    changed || inserted == [true],
                    effective(state, actor, Some(channel)),
                ));
            }
            // Typing changes compare the whole list, so they serialize on the channel.
            execute(
                c,
                "SELECT id FROM channels WHERE guild_id=$1::uuid AND id=$2::uuid FOR UPDATE",
                &[&guild.to_string(), &channel.to_string()],
            )?;
            let before = presence_state(c, guild, channel, false)?;
            reap_presence(c, guild, channel)?;
            execute(
                c,
                "INSERT INTO chat_presence(id,guild_id,channel_id,account_id,typing_until) VALUES($1::uuid,$2::uuid,$3::uuid,$4::uuid,'-infinity') ON CONFLICT(id) DO UPDATE SET expires_at=now()+interval '35 seconds'",
                &[
                    &connection_id.to_string(),
                    &guild.to_string(),
                    &channel.to_string(),
                    &actor.to_string(),
                ],
            )?;
            if let Some(active) = typing {
                execute(
                    c,
                    "UPDATE chat_presence SET typing_until=CASE WHEN $2::boolean THEN now()+interval '4 seconds' ELSE '-infinity'::timestamptz END WHERE id=$1::uuid",
                    &[&connection_id.to_string(), &active.to_string()],
                )?;
            }
            Ok((
                before != members(c, guild, channel)?,
                effective(state, actor, Some(channel)),
            ))
        },
    )?;
    if changed {
        super::notifications::notifications()
            .publish(super::notifications::Change::Presence(guild, channel));
    }
    Ok(permissions)
}

pub(super) fn poll(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
    channel: ChannelId,
    cursor: i64,
    connection_id: Uuid,
    typing: Option<bool>,
) -> Result<Poll, Failure> {
    presence(pool, token, guild, channel, connection_id, typing)?;
    poll_updates(pool, token, guild, channel, cursor, true, true)
}

pub(super) fn cleanup(pool: &DbPool, id: Uuid) {
    let result = (|| -> Result<Option<(GuildId, ChannelId)>, Failure> {
        let mut c = connection(pool)?;
        c.transaction(|c| {
            let location: Option<(GuildId, ChannelId)> = query(c, "SELECT jsonb_build_array(guild_id,channel_id) AS data FROM chat_presence WHERE id=$1::uuid", &[&id.to_string()])?.pop();
            let Some((guild, channel)) = location else { return Ok(None); };
            execute(c, "SELECT id FROM guilds WHERE id=$1::uuid FOR SHARE", &[&guild.to_string()])?;
            execute(c, "SELECT id FROM channels WHERE guild_id=$1::uuid AND id=$2::uuid FOR UPDATE", &[&guild.to_string(), &channel.to_string()])?;
            let before = presence_state(c, guild, channel, false)?;
            reap_presence(c, guild, channel)?;
            execute(c, "DELETE FROM chat_presence WHERE id=$1::uuid", &[&id.to_string()])?;
            Ok((before != members(c, guild, channel)?).then_some((guild, channel)))
        })
    })();
    if let Ok(Some((guild, channel))) = result {
        super::notifications::notifications()
            .publish(super::notifications::Change::Presence(guild, channel));
    }
}

pub(super) fn unread(
    c: &mut PgConnection,
    guild: GuildId,
    actor: AccountId,
    state: &GuildState,
) -> Result<Vec<Unread>, Failure> {
    // Authorize before touching message history, using the state loaded under
    // the guild lock by checked(). Never scan inaccessible channels.
    unread_readable(c, guild, actor, &readable(state, actor))
}
/// Unread counts for channels the caller has authorized for `actor`.
fn unread_readable(
    c: &mut PgConnection,
    guild: GuildId,
    actor: AccountId,
    readable: &[ChannelId],
) -> Result<Vec<Unread>, Failure> {
    let _timing = crate::performance::UNREAD.start();
    let channels: Vec<_> = readable.iter().map(ToString::to_string).collect();
    if channels.is_empty() {
        return Ok(Vec::new());
    }
    query(
        c,
        include_str!("unread.sql"),
        &[
            &guild.to_string(),
            &actor.to_string(),
            &format!("{{{}}}", channels.join(",")),
        ],
    )
}

pub(super) fn maintain(
    pool: &DbPool,
    token: &str,
    guild: GuildId,
    channel: Option<ChannelId>,
    connection_id: Uuid,
) -> Result<thiscord_shared::permissions::Permissions, Failure> {
    if let Some(channel) = channel {
        return presence(pool, token, guild, channel, connection_id, None);
    }
    checked(
        pool,
        token,
        guild,
        channel,
        Some(Permission::ReadHistory),
        |_c, actor, state| Ok(effective(state, actor, channel)),
    )
}
