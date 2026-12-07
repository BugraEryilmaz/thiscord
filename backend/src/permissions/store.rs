#[path = "organization.rs"]
mod organization;
use super::evaluator::{effective, rank};
use crate::{
    auth::{
        Failure,
        store::{self as auth, connection, execute, query},
    },
    db::DbPool,
};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use diesel::{Connection, PgConnection};
use rand::rngs::OsRng;
use thiscord_shared::{AccountId, ChannelId, GuildId, InstanceRoleId, RoleId, permissions::*};
use uuid::Uuid;

fn guild_password(password: Option<&str>) -> Result<Option<&str>, Failure> {
    let password = password.filter(|p| !p.is_empty());
    if password.is_some_and(|p| p.len() > MAX_GUILD_PASSWORD_BYTES) {
        return Err(Failure::Invalid(
            "Server password must be at most 1024 bytes",
        ));
    }
    Ok(password)
}

fn hash_guild_password(password: &str) -> Result<String, Failure> {
    Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|h| h.to_string())
        .map_err(|_| Failure::Unavailable)
}

fn name(value: &str) -> Result<&str, Failure> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 80 || value.chars().any(char::is_control) {
        return Err(Failure::Invalid("Name must contain 1 to 80 characters"));
    }
    Ok(value)
}
/// Instance role names are unique ignoring case (`instance_role_names`). Checked
/// under the instance lock, before asking for confirmation, so a taken name is
/// refused plainly rather than after the prompt.
fn role_name_free(
    c: &mut PgConnection,
    name: &str,
    except: Option<InstanceRoleId>,
) -> Result<(), Failure> {
    let except = except.map_or_else(|| Uuid::nil().to_string(), |id| id.to_string());
    let taken: bool = query(c, "SELECT to_jsonb(EXISTS(SELECT 1 FROM instance_role_limits WHERE lower(name)=lower($1) AND id<>$2::uuid)) AS data", &[name, &except])?
        .pop().ok_or(Failure::Unavailable)?;
    if taken {
        Err(Failure::Invalid(ROLE_NAME_TAKEN))
    } else {
        Ok(())
    }
}
pub(crate) const ROLE_NAME_TAKEN: &str = "An instance role with this name already exists";
fn json(value: &impl serde::Serialize) -> Result<String, Failure> {
    serde_json::to_string(value).map_err(|_| Failure::Unavailable)
}
fn require(value: bool) -> Result<(), Failure> {
    if value {
        Ok(())
    } else {
        Err(Failure::Forbidden)
    }
}
fn verified(c: &mut PgConnection, account: AccountId) -> Result<(), Failure> {
    require(
        query::<bool>(
            c,
            "SELECT to_jsonb(email_verified) AS data FROM accounts WHERE id=$1::uuid",
            &[&account.to_string()],
        )? == [true],
    )
}
pub(crate) fn instance(
    c: &mut PgConnection,
    account: AccountId,
) -> Result<InstanceAccess, Failure> {
    let owner: Option<AccountId> = query(
        c,
        "SELECT COALESCE(to_jsonb(owner_account_id),'null'::jsonb) AS data FROM instance",
        &[],
    )?
    .pop()
    .ok_or(Failure::Unavailable)?;
    let admin = !query::<AccountId>(
        c,
        "SELECT to_jsonb(account_id) AS data FROM instance_admins WHERE account_id=$1::uuid",
        &[&account.to_string()],
    )?
    .is_empty();
    let policies: Vec<InstanceRolePolicy> = query(
        c,
        "SELECT jsonb_build_object('id',id,'name',name,'builtin',builtin,'role',role,'revision',revision,'limits',jsonb_build_object('owned_guilds',owned_guilds,'text_channels',text_channels,'voice_channels',voice_channels,'members',members,'roles',roles)) AS data FROM instance_role_limits ORDER BY builtin DESC,name,id",
        &[],
    )?;
    let role = if owner == Some(account) {
        InstanceRole::Owner
    } else if admin {
        InstanceRole::Admin
    } else {
        InstanceRole::User
    };
    let assigned: Option<InstanceRoleId> = query(
        c,
        "SELECT to_jsonb(role_id) AS data FROM instance_role_assignments WHERE account_id=$1::uuid",
        &[&account.to_string()],
    )?
    .pop();
    // Ownership always overrides assignments; legacy admin rows select the
    // built-in Administrator policy until explicitly assigned another role.
    let policy_id = policies
        .iter()
        .find(|p| {
            p.role == role
                && if role == InstanceRole::Owner || assigned.is_none() {
                    p.builtin
                } else {
                    Some(p.id) == assigned
                }
        })
        .ok_or(Failure::Unavailable)?
        .id;
    Ok(InstanceAccess {
        owner,
        policies,
        policy_id: Some(policy_id),
        owned_guilds: query(
            c,
            "SELECT to_jsonb(count(*)) AS data FROM guilds WHERE owner=$1::uuid",
            &[&account.to_string()],
        )?
        .pop()
        .ok_or(Failure::Unavailable)?,
        role,
    })
}
pub(crate) fn capacity(c: &mut PgConnection, owner: AccountId) -> Result<GuildCapacity, Failure> {
    let access = instance(c, owner)?;
    let policy = access
        .policies
        .iter()
        .find(|p| Some(p.id) == access.policy_id)
        .ok_or(Failure::Unavailable)?;
    Ok(GuildCapacity {
        owner_role: access.role,
        role_name: policy.name.clone(),
        builtin: policy.builtin,
        limits: policy.limits,
    })
}
fn public_instance(c: &mut PgConnection, account: AccountId) -> Result<InstanceAccess, Failure> {
    let mut access = instance(c, account)?;
    if access.role == InstanceRole::User {
        access.policies.retain(|p| Some(p.id) == access.policy_id);
    }
    Ok(access)
}
fn allocation(allowed: bool, message: &'static str) -> Result<(), Failure> {
    if allowed {
        Ok(())
    } else {
        Err(Failure::Capacity(message))
    }
}
fn owned_slot(c: &mut PgConnection, account: AccountId) -> Result<RoleLimits, Failure> {
    let access = instance(c, account)?;
    let limits = access
        .policies
        .iter()
        .find(|p| Some(p.id) == access.policy_id)
        .ok_or(Failure::Unavailable)?
        .limits;
    allocation(
        access.owned_guilds < limits.owned_guilds,
        "Owned server limit reached; transfer or delete a server, or ask the instance owner to review your limits",
    )?;
    Ok(limits)
}
pub(super) fn bootstrap(pool: &DbPool, username: &str) -> Result<(), Failure> {
    connection(pool)?.transaction(|c| {
        execute(c, "SELECT singleton FROM instance FOR UPDATE", &[])?;
        let id: AccountId = query(
            c,
            "SELECT to_jsonb(id) AS data FROM accounts WHERE username=$1 AND email_verified",
            &[username],
        )?
        .pop()
        .ok_or(Failure::Forbidden)?;
        if execute(
            c,
            "UPDATE instance SET owner_account_id=$1::uuid WHERE owner_account_id IS NULL",
            &[&id.to_string()],
        )? != 1
        {
            return Err(Failure::Conflict);
        }
        Ok(())
    })
}
pub(crate) fn load(c: &mut PgConnection, id: GuildId) -> Result<GuildState, Failure> {
    #[derive(serde::Deserialize)]
    struct Loaded {
        #[serde(flatten)]
        guild: Guild,
        password_protected: bool,
    }
    let id = id.to_string();
    let Loaded {
        guild,
        password_protected,
    } = query(
        c,
        "SELECT (to_jsonb(g)-'password_hash')||jsonb_build_object('icon_id',(SELECT i.id FROM guild_icons i WHERE i.guild_id=g.id),'password_protected',g.password_hash IS NOT NULL) AS data FROM guilds g WHERE id=$1::uuid",
        &[&id],
    )?
    .pop()
    .ok_or(Failure::Forbidden)?;
    let roles = query(
        c,
        "SELECT to_jsonb(r) AS data FROM guild_roles r WHERE guild_id=$1::uuid ORDER BY position DESC,id",
        &[&id],
    )?;
    let members = query(
        c,
        "SELECT jsonb_build_object('account_id',m.account_id,'username',a.username,'display_name',COALESCE(m.nickname,a.display_name),'nickname',m.nickname,'timeout_until',(SELECT timeout_until FROM guild_moderation x WHERE x.guild_id=m.guild_id AND x.account_id=m.account_id),'roles',COALESCE((SELECT jsonb_agg(role_id ORDER BY role_id) FROM guild_member_roles r WHERE r.guild_id=m.guild_id AND r.account_id=m.account_id),'[]'::jsonb)) AS data FROM guild_members m JOIN accounts a ON a.id=m.account_id WHERE m.guild_id=$1::uuid ORDER BY m.account_id",
        &[&id],
    )?;
    let channels = query(
        c,
        "SELECT to_jsonb(ch) AS data FROM channels ch WHERE guild_id=$1::uuid ORDER BY position,id",
        &[&id],
    )?;
    let overrides = query(
        c,
        "SELECT jsonb_build_object('channel_id',channel_id,'target',jsonb_build_object('kind',CASE WHEN role_id IS NULL THEN 'member' ELSE 'role' END,'id',COALESCE(role_id,account_id)),'allow',allow,'deny',deny) AS data FROM channel_overrides WHERE guild_id=$1::uuid ORDER BY id",
        &[&id],
    )?;
    Ok(GuildState {
        capacity: Some(capacity(c, guild.owner)?),
        guild,
        roles,
        members,
        channels,
        categories: query(
            c,
            "SELECT to_jsonb(cat) AS data FROM channel_categories cat WHERE guild_id=$1::uuid ORDER BY position,id",
            &[&id],
        )?,
        overrides,
        password_protected,
    })
}
fn member(state: &GuildState, id: AccountId) -> Result<(), Failure> {
    require(state.members.iter().any(|m| m.account_id == id))
}
fn role(state: &GuildState, id: RoleId) -> Result<&Role, Failure> {
    state
        .roles
        .iter()
        .find(|r| r.id == id)
        .ok_or(Failure::Forbidden)
}
fn grantable(
    state: &GuildState,
    actor: AccountId,
    permissions: &Permissions,
) -> Result<(), Failure> {
    require(permissions.is_subset(&effective(state, actor, None)))
}
fn below(state: &GuildState, actor: AccountId, target: AccountId) -> Result<(), Failure> {
    member(state, target)?;
    require(actor != target && rank(state, actor) > rank(state, target))
}
pub(super) fn dispatch(
    pool: &DbPool,
    token: &str,
    command: PermissionRequest,
    set: u8,
) -> Result<PermissionResponse, Failure> {
    let (command, reason) = match command {
        PermissionRequest::Moderate {
            guild_id,
            revision,
            change,
            reason,
        } => {
            if organization::moderation_target(&change).is_none() {
                return Err(Failure::Invalid("Not a moderation action"));
            }
            if reason.chars().count() > 500 || reason.chars().any(char::is_control) {
                return Err(Failure::Invalid(
                    "Reason must be at most 500 characters without control characters",
                ));
            }
            (
                PermissionRequest::Change {
                    guild_id,
                    revision,
                    change,
                },
                reason,
            )
        }
        other => (other, String::new()),
    };
    let mut c = connection(pool)?;
    // Authentication runs outside the action transaction so replay revocation commits.
    let session = auth::authenticate(&mut c, token)?;
    drop(c);
    let account_key = session.account_id.to_string();
    auth::rate_limit(
        pool,
        &format!("permission:{}", session.account_id),
        if matches!(
            command,
            PermissionRequest::JoinGuild { .. } | PermissionRequest::AcceptInvite { .. }
        ) {
            Some(&account_key)
        } else {
            None
        },
        matches!(
            command,
            PermissionRequest::JoinGuild { .. }
                | PermissionRequest::AcceptInvite { .. }
                | PermissionRequest::CreateGuild { .. }
        ),
    )?;
    let renamed = match &command {
        PermissionRequest::Change {
            guild_id,
            change: GuildChange::Rename { .. },
            ..
        } => Some(*guild_id),
        _ => None,
    };
    // Nicknames change presentation, not access: no access pause, just
    // member-list and voice-roster refreshes after commit.
    let nicknamed = match &command {
        PermissionRequest::Change {
            guild_id,
            change: GuildChange::SetNickname { account_id, .. },
            ..
        } => Some((*guild_id, *account_id)),
        _ => None,
    };
    let mut c = connection(pool)?;
    let scope = match &command {
        // Inviting grants nothing until the invitee accepts (a Member scope then).
        PermissionRequest::Change {
            change: GuildChange::SetNickname { .. } | GuildChange::AddMember { .. },
            ..
        } => None,
        PermissionRequest::Change {
            guild_id, change, ..
        } => Some(match change {
            GuildChange::RemoveMember { account_id }
            | GuildChange::BanMember { account_id, .. }
            | GuildChange::UnbanMember { account_id }
            | GuildChange::TimeoutMember { account_id, .. }
            | GuildChange::DisconnectVoice { account_id }
            | GuildChange::SetServerMute { account_id, .. }
            | GuildChange::SetServerDeafen { account_id, .. }
            | GuildChange::MoveVoice { account_id, .. }
            | GuildChange::AssignRole { account_id, .. } => {
                crate::access::Scope::Member(*guild_id, *account_id)
            }
            _ => crate::access::Scope::Guild(*guild_id),
        }),
        PermissionRequest::AcceptInvite { code } => Some(crate::access::Scope::Member(
            organization::invite_guild(&mut c, code)?,
            session.account_id,
        )),
        PermissionRequest::JoinGuild { guild_id, .. }
        | PermissionRequest::AcceptGuildInvitation { guild_id } => {
            Some(crate::access::Scope::Member(*guild_id, session.account_id))
        }
        _ => None,
    };
    // Friends sockets list pending server invitations; wake the invitee's (on
    // creation) or the caller's other devices (on joins and responses) after commit.
    let mut invited = None;
    let joins = matches!(
        command,
        PermissionRequest::JoinGuild { .. }
            | PermissionRequest::AcceptInvite { .. }
            | PermissionRequest::AcceptGuildInvitation { .. }
            | PermissionRequest::DeclineGuildInvitation { .. }
    );
    let mut mutations = Vec::new();
    let scopes = match &command {
        PermissionRequest::SetInstanceAdmin { account_id, .. }
        | PermissionRequest::SetInstanceRole { account_id, .. } => {
            vec![crate::chat::access::instance_role(*account_id)]
        }
        PermissionRequest::TransferInstance { account_id } => vec![
            crate::chat::access::instance_role(session.account_id),
            crate::chat::access::instance_role(*account_id),
        ],
        _ => Vec::new(),
    };
    let mut changes = Vec::new();
    let result = c.transaction(|c| {
        let result = (|| {
        auth::read_session(c,token,&session)?;
        // Order: session/account -> instance -> guild. Shared instance locks
        // stabilize owner roles/policies; exclusive locks serialize ownership
        // counts, transfers and policy updates. Never upgrade after locking a guild.
        let exclusive = matches!(&command,
            PermissionRequest::CreateGuild { .. }
            | PermissionRequest::SetInstanceAdmin { .. }
            | PermissionRequest::TransferInstance { .. }
            | PermissionRequest::SetInstanceRoleLimits { .. }
            | PermissionRequest::CreateInstanceRole { .. }
            | PermissionRequest::DeleteInstanceRole { .. }
            | PermissionRequest::SetInstanceRole { .. }
            | PermissionRequest::Change { change: GuildChange::TransferOwner { .. }, .. });
        execute(c, if exclusive { "SELECT singleton FROM instance FOR UPDATE" }
            else { "SELECT singleton FROM instance FOR SHARE" }, &[])?;
        let actor = session.account_id;
        match command {
            PermissionRequest::Instance {} => Ok(PermissionResponse::Instance { access: public_instance(c,actor)? }),
            PermissionRequest::ListInstanceRoleMembers { role_id, page } => {
                let access = instance(c,actor)?;
                require(access.role == InstanceRole::Owner)?;
                require(access.policies.iter().any(|p|p.id==role_id))?;
                #[derive(serde::Deserialize)]
                struct Entry {
                    account_id: AccountId,
                    username: String,
                    created_at: thiscord_shared::Timestamp,
                }
                let (time, id) = page.after.as_ref().map(|cursor| {
                    let (time,id)=cursor.position(); (time.to_rfc3339(),id.to_string())
                }).unwrap_or_default();
                let mut rows: Vec<Entry> = query(c,
                    "SELECT jsonb_build_object('account_id',a.id,'username',a.username,'created_at',a.created_at) AS data FROM accounts a CROSS JOIN instance i LEFT JOIN instance_role_assignments r ON r.account_id=a.id LEFT JOIN instance_admins adm ON adm.account_id=a.id WHERE (CASE WHEN a.id=i.owner_account_id THEN (SELECT id FROM instance_role_limits WHERE builtin AND role='owner') WHEN r.role_id IS NOT NULL THEN r.role_id ELSE (SELECT id FROM instance_role_limits WHERE builtin AND role=CASE WHEN adm.account_id IS NOT NULL THEN 'admin' ELSE 'user' END) END)=$1::uuid AND ($2='' OR (a.created_at,a.id)>(NULLIF($2,'')::timestamptz,NULLIF($3,'')::uuid)) ORDER BY a.created_at,a.id LIMIT $4::integer",
                    &[&role_id.to_string(),&time,&id,&(u32::from(page.limit.get())+1).to_string()])?;
                let next_cursor = if rows.len()>usize::from(page.limit.get()) {
                    rows.truncate(usize::from(page.limit.get()));
                    rows.last().map(|m|thiscord_shared::pagination::PageCursor::new(m.created_at,m.account_id.as_uuid()))
                } else { None };
                let items=rows.into_iter().map(|r|InstanceRoleMember{account_id:r.account_id,username:r.username}).collect();
                Ok(PermissionResponse::InstanceRoleMembers { role_id, page:thiscord_shared::pagination::Page{items,next_cursor} })
            }
            PermissionRequest::SetInstanceRoleLimits { role_id, name: value, revision, limits } => {
                let access = instance(c,actor)?;
                require(access.role == InstanceRole::Owner)?;
                if !limits.valid() { return Err(Failure::Invalid("Limits must be positive: at most 100 owned servers, 100 channels of each kind, 500 members and 100 roles")); }
                let policy = access.policies.iter().find(|p|p.id==role_id).ok_or(Failure::Conflict)?;
                let name = name(&value)?;
                require(!policy.builtin || name == policy.name)?;
                if policy.revision != revision { return Err(Failure::Conflict); }
                role_name_free(c, name, Some(role_id))?;
                // Every check that a confirmation cannot fix runs first.
                auth::recent(&session)?;
                let changed = execute(c, "UPDATE instance_role_limits SET owned_guilds=$3::integer,text_channels=$4::integer,voice_channels=$5::integer,members=$6::integer,roles=$7::integer,name=$8,revision=revision+1 WHERE id=$1::uuid AND revision=$2::bigint",
                    &[&role_id.to_string(),&revision.to_string(),&limits.owned_guilds.to_string(),&limits.text_channels.to_string(),&limits.voice_channels.to_string(),&limits.members.to_string(),&limits.roles.to_string(),name])?;
                if changed != 1 { return Err(Failure::Conflict); }
                Ok(PermissionResponse::Instance { access: public_instance(c,actor)? })
            }
            PermissionRequest::CreateInstanceRole { name: value, role, limits } => {
                let access=instance(c,actor)?;
                require(access.role == InstanceRole::Owner && role != InstanceRole::Owner)?;
                allocation(access.policies.len() < 32,"Instance role capacity reached (32 roles)")?;
                if !limits.valid() { return Err(Failure::Invalid("Invalid role limits")); }
                let value=name(&value)?;
                role_name_free(c, value, None)?;
                auth::recent(&session)?;
                execute(c,"INSERT INTO instance_role_limits(name,role,owned_guilds,text_channels,voice_channels,members,roles) VALUES($1,$2::jsonb#>>'{}',$3::integer,$4::integer,$5::integer,$6::integer,$7::integer)",
                    &[value,&json(&role)?,&limits.owned_guilds.to_string(),&limits.text_channels.to_string(),&limits.voice_channels.to_string(),&limits.members.to_string(),&limits.roles.to_string()])?;
                Ok(PermissionResponse::Instance { access: public_instance(c,actor)? })
            }
            PermissionRequest::DeleteInstanceRole { role_id, revision } => {
                let access=instance(c,actor)?;
                require(access.role == InstanceRole::Owner)?;
                let policy=access.policies.iter().find(|p|p.id==role_id).ok_or(Failure::Conflict)?;
                require(!policy.builtin)?;
                if policy.revision != revision { return Err(Failure::Conflict); }
                let assigned: bool=query(c,"SELECT to_jsonb(EXISTS(SELECT 1 FROM instance_role_assignments WHERE role_id=$1::uuid)) AS data",&[&role_id.to_string()])?.pop().ok_or(Failure::Unavailable)?;
                if assigned { return Err(Failure::Invalid("Reassign all accounts before deleting this instance role")); }
                auth::recent(&session)?;
                execute(c,"DELETE FROM instance_role_limits WHERE id=$1::uuid",&[&role_id.to_string()])?;
                Ok(PermissionResponse::Instance { access: public_instance(c,actor)? })
            }
            PermissionRequest::SetInstanceRole { account_id, role_id } => {
                let access=instance(c,actor)?;
                require(access.role == InstanceRole::Owner && account_id != actor)?;
                verified(c,account_id)?;
                let policy=access.policies.iter().find(|p|p.id==role_id).ok_or(Failure::Conflict)?;
                require(policy.role != InstanceRole::Owner)?;
                auth::recent(&session)?;
                execute(c,"INSERT INTO instance_role_assignments(account_id,role_id) VALUES($1::uuid,$2::uuid) ON CONFLICT(account_id) DO UPDATE SET role_id=EXCLUDED.role_id",&[&account_id.to_string(),&role_id.to_string()])?;
                if policy.role == InstanceRole::Admin { execute(c,"INSERT INTO instance_admins(account_id) VALUES($1::uuid) ON CONFLICT DO NOTHING",&[&account_id.to_string()])?; }
                else { execute(c,"DELETE FROM instance_admins WHERE account_id=$1::uuid",&[&account_id.to_string()])?; }
                Ok(PermissionResponse::Instance { access: public_instance(c,actor)? })
            }
            PermissionRequest::SetInstanceAdmin { account_id, admin } => {
                execute(c,"SELECT singleton FROM instance FOR UPDATE", &[])?;
                require(instance(c,actor)?.role == InstanceRole::Owner && account_id!=actor)?;
                verified(c,account_id)?;
                auth::recent(&session)?;
                execute(c,"DELETE FROM instance_role_assignments WHERE account_id=$1::uuid", &[&account_id.to_string()])?;
                if admin { execute(c,"INSERT INTO instance_admins(account_id) VALUES($1::uuid) ON CONFLICT DO NOTHING", &[&account_id.to_string()])?; }
                else { execute(c,"DELETE FROM instance_admins WHERE account_id=$1::uuid", &[&account_id.to_string()])?; }
                Ok(PermissionResponse::Instance { access: public_instance(c,actor)? })
            }
            PermissionRequest::TransferInstance { account_id } => {
                execute(c,"SELECT singleton FROM instance FOR UPDATE", &[])?;
                require(instance(c,actor)?.role == InstanceRole::Owner && account_id!=actor)?;
                verified(c,account_id)?;
                auth::recent(&session)?;
                execute(c,"UPDATE instance SET owner_account_id=$1::uuid", &[&account_id.to_string()])?;
                execute(c,"DELETE FROM instance_admins WHERE account_id=$1::uuid OR account_id=$2::uuid", &[&actor.to_string(),&account_id.to_string()])?;
                execute(c,"DELETE FROM instance_role_assignments WHERE account_id=$1::uuid OR account_id=$2::uuid", &[&actor.to_string(),&account_id.to_string()])?;
                Ok(PermissionResponse::Instance { access: public_instance(c,actor)? })
            }
            PermissionRequest::AcceptInvite { code } => organization::accept(c,actor,&code),
            PermissionRequest::AcceptGuildInvitation { guild_id } => {
                verified(c,actor)?;
                execute(c,"SELECT id FROM guilds WHERE id=$1::uuid FOR UPDATE", &[&guild_id.to_string()])?;
                // Only the addressed account's own unexpired invitation; never one hidden by a block.
                // The row lock orders this against a concurrent decline.
                require(query::<bool>(c,"SELECT to_jsonb(TRUE) AS data FROM guild_invitations v WHERE v.guild_id=$1::uuid AND v.account_id=$2::uuid AND NOT EXISTS(SELECT 1 FROM account_blocks b WHERE (b.blocker_id=v.account_id AND b.blocked_id=v.invited_by) OR (b.blocker_id=v.invited_by AND b.blocked_id=v.account_id)) AND v.created_at>statement_timestamp()-make_interval(hours=>$3::integer) FOR UPDATE OF v", &[&guild_id.to_string(),&actor.to_string(),&INVITATION_HOURS.to_string()])? == [true])?;
                let state=load(c,guild_id)?;
                not_banned(c,guild_id,actor)?;
                join(c,&state,actor)?;
                Ok(PermissionResponse::Joined {guild:load(c,guild_id)?.guild})
            }
            PermissionRequest::DeclineGuildInvitation { guild_id } => {
                execute(c,"DELETE FROM guild_invitations WHERE guild_id=$1::uuid AND account_id=$2::uuid", &[&guild_id.to_string(),&actor.to_string()])?;
                Ok(PermissionResponse::Done)
            }
            PermissionRequest::ListGuilds {} => Ok(PermissionResponse::Guilds { guilds: query(c,"SELECT to_jsonb(g)||jsonb_build_object('icon_id',(SELECT i.id FROM guild_icons i WHERE i.guild_id=g.id)) AS data FROM guilds g JOIN guild_members m ON m.guild_id=g.id WHERE m.account_id=$1::uuid ORDER BY g.id", &[&actor.to_string()])? }),
            PermissionRequest::CreateGuild { name: value, password, starter_channels } => {
                verified(c,actor)?;
                let name=name(&value)?;
                // Lock instance to serialize capacity checks and ownership administration.
                execute(c,"SELECT singleton FROM instance FOR UPDATE", &[])?;
                owned_slot(c,actor)?;
                let count: i64 = query(c,"SELECT to_jsonb(count(*)) AS data FROM guilds", &[])?.pop().unwrap_or(0);
                allocation(count<100,"Installation server capacity reached; contact the instance owner")?;
                let hash=guild_password(password.as_deref())?.map(hash_guild_password).transpose()?;
                let id = GuildId::from_uuid(Uuid::new_v4());
                execute(c,"INSERT INTO guilds(id,name,owner,password_hash) VALUES($1::uuid,$2,$3::uuid,NULLIF($4,''))", &[&id.to_string(),name,&actor.to_string(),hash.as_deref().unwrap_or("")])?;
                execute(c,"INSERT INTO guild_members(guild_id,account_id) VALUES($1::uuid,$2::uuid)", &[&id.to_string(),&actor.to_string()])?;
                let defaults: Permissions = [Permission::ViewChannel,Permission::ReadHistory,Permission::SendMessages,Permission::EditOwnMessages,Permission::DeleteOwnMessages,Permission::JoinVoice,Permission::Speak,Permission::UseSoundboard,Permission::ChangeNickname].into_iter().collect();
                execute(c,"INSERT INTO guild_roles(guild_id,name,position,everyone,permissions) VALUES($1::uuid,'Everyone',0,TRUE,$2::jsonb)", &[&id.to_string(),&json(&defaults)?])?;
                if starter_channels {
                    // Every instance role allows at least one of each kind.
                    execute(c,"INSERT INTO channels(guild_id,name,kind,position) VALUES($1::uuid,$2,'text',0),($1::uuid,$3,'voice',1)", &[&id.to_string(),STARTER_CHANNELS.0,STARTER_CHANNELS.1])?;
                }
                Ok(PermissionResponse::State { state: load(c,id)? })
            }
            PermissionRequest::JoinGuild { guild_id, password } => {
                verified(c,actor)?;
                let password=guild_password(password.as_deref())?.unwrap_or("");
                execute(c,"SELECT id FROM guilds WHERE id=$1::uuid FOR UPDATE", &[&guild_id.to_string()])?;
                let state=load(c,guild_id)?;
                not_banned(c,guild_id,actor)?;
                if !state.members.iter().any(|m|m.account_id==actor) {
                    let hash: Option<String>=query(c,"SELECT COALESCE(to_jsonb(password_hash),'null'::jsonb) AS data FROM guilds WHERE id=$1::uuid", &[&guild_id.to_string()])?.pop().ok_or(Failure::Forbidden)?;
                    if let Some(hash)=hash {require(PasswordHash::new(&hash).ok().is_some_and(|h|Argon2::default().verify_password(password.as_bytes(),&h).is_ok()))?;}
                }
                join(c,&state,actor)?;
                let guild=query(c,"SELECT to_jsonb(g)||jsonb_build_object('icon_id',(SELECT i.id FROM guild_icons i WHERE i.guild_id=g.id)) AS data FROM guilds g WHERE id=$1::uuid", &[&guild_id.to_string()])?.pop().ok_or(Failure::Forbidden)?;
                Ok(PermissionResponse::Joined {guild})
            }
            command => {
                let guild_id=match &command { PermissionRequest::ListInvites{guild_id} | PermissionRequest::CreateInvite{guild_id,..} | PermissionRequest::RevokeInvite{guild_id,..} | PermissionRequest::InspectOrganization{guild_id} | PermissionRequest::AuditLog{guild_id,..} | PermissionRequest::ViewGuild{guild_id} | PermissionRequest::InspectModeration{guild_id} | PermissionRequest::Inspect{guild_id} | PermissionRequest::Change{guild_id,..} | PermissionRequest::Preview{guild_id,..} => *guild_id, _=>unreachable!() };
                // Writes retain exclusive serialization and revision checks. Readers
                // protect their permission snapshot with compatible shared locks.
                let lock = if matches!(command, PermissionRequest::Change { .. } | PermissionRequest::CreateInvite { .. } | PermissionRequest::RevokeInvite { .. }) {
                    "SELECT id FROM guilds WHERE id=$1::uuid FOR UPDATE"
                } else {
                    "SELECT id FROM guilds WHERE id=$1::uuid FOR SHARE"
                };
                execute(c,lock, &[&guild_id.to_string()])?;
                let state=match &command {
                    PermissionRequest::ViewGuild { .. } => super::authorization::load(c,guild_id,&[actor],None)?,
                    PermissionRequest::Preview { account_id, channel_id, .. } => super::authorization::load(c,guild_id,&[actor,*account_id],*channel_id)?,
                    _ => load(c,guild_id)?,
                };
                member(&state,actor)?;
                match command {
                    PermissionRequest::ViewGuild {..} => {
                        let channels: Vec<Channel>=state.channels.iter().filter(|ch|effective(&state,actor,Some(ch.id)).contains(&Permission::ViewChannel)).cloned().collect();
                        let categories=state.categories.iter().filter(|cat|channels.iter().any(|ch|ch.category_id==Some(cat.id))).cloned().collect();
                        Ok(PermissionResponse::Home {home:GuildHome {categories,can_manage_invites:effective(&state,actor,None).contains(&Permission::ManageInvites),can_moderate:can_moderate(&state,actor),can_manage_bots:effective(&state,actor,None).contains(&Permission::ManageGuild),can_manage_roles:effective(&state,actor,None).contains(&Permission::ManageRoles),can_manage_channels:effective(&state,actor,None).contains(&Permission::ManageChannels),can_change_nickname:effective(&state,actor,None).contains(&Permission::ChangeNickname),can_move_members:effective(&state,actor,None).contains(&Permission::MoveMembers),huddle_channels:channels.iter().filter(|ch|ch.kind==ChannelKind::Voice && effective(&state,actor,Some(ch.id)).contains(&Permission::ManageHuddles)).map(|ch|ch.id).collect(),guild:state.guild,channels}})
                    }
                    command @ (PermissionRequest::ListInvites { .. } | PermissionRequest::CreateInvite { .. } | PermissionRequest::RevokeInvite { .. } | PermissionRequest::InspectOrganization { .. } | PermissionRequest::AuditLog { .. }) => organization::request(c,&state,actor,command),
                    PermissionRequest::InspectModeration {..} => Ok(PermissionResponse::Moderation {state:moderation(c,&state,actor)?}),
                    PermissionRequest::Inspect {..} => {
                        require(effective(&state,actor,None).contains(&Permission::ManageRoles))?;
                        Ok(PermissionResponse::State {state})
                    }
                    PermissionRequest::Preview {account_id, channel_id,..} => {
                        require(account_id==actor || effective(&state,actor,None).contains(&Permission::ManageRoles))?;
                        member(&state,account_id)?;
                        if let Some(id)=channel_id { require(state.channels.iter().any(|ch|ch.id==id))?; }
                        Ok(PermissionResponse::Effective {permissions:effective(&state,account_id,channel_id),revision:state.guild.revision})
                    }
                    PermissionRequest::Change {revision, change,..} => {
                        if state.guild.revision!=revision { return Err(Failure::Conflict); }
                        let moderation_change=organization::moderation_target(&change).is_some() && !matches!(change,GuildChange::RemoveMember {..});
                        let audit_change=change.clone();
                        let gone=change_guild(c,&state,actor,change,set,&mut invited,auth::recent(&session))?;
                        if gone { return Ok(PermissionResponse::Done); }
                        organization::audit(c,&state,actor,&audit_change,&reason)?;
                        execute(c,"UPDATE guilds SET revision=revision+1 WHERE id=$1::uuid", &[&guild_id.to_string()])?;
                        // Members without moderation or role-editor access may set their own.
                        if matches!(audit_change,GuildChange::SetNickname{..}) { return Ok(PermissionResponse::Done); }
                        // Assignments can remove the actor's editor access; never return privileged state then.
                        let state=load(c,guild_id)?;
                        if moderation_change { return Ok(PermissionResponse::Moderation {state:moderation(c,&state,actor)?}); }
                        if !effective(&state,actor,None).contains(&Permission::ManageRoles) { return Ok(PermissionResponse::Done); }
                        Ok(PermissionResponse::State {state})
                    }
                    _=>unreachable!(),
                }
            }
        }
        })();
        if result.is_ok() {
            changes.extend(scopes.into_iter().map(|scope| scope.pause()));
            mutations.extend(scope.into_iter().map(crate::access::pause));
        }
        result
    });
    for change in changes {
        change.finish(result.is_ok());
    }
    let result = crate::access::complete(result, &mut mutations);
    if result.is_ok() {
        crate::friends::changed(
            invited
                .into_iter()
                .chain(joins.then_some(session.account_id)),
        );
    }
    if result.is_ok()
        && let Some(guild) = renamed
    {
        crate::chat::guild_updated(guild);
    }
    if result.is_ok()
        && let Some((guild, account)) = nicknamed
    {
        crate::chat::members::changed([guild]);
        crate::voice::profile_changed(account);
    }
    result
}

/// A server invitation is outstanding for this many hours (7 days, independent
/// of the session time zone) from `created_at`; expired ones cannot be listed
/// or accepted and free their slot. Checks use the statement time, taken after
/// any guild lock wait.
const INVITATION_HOURS: u32 = 7 * 24;
/// Text and voice channel names for `CreateGuild { starter_channels: true }`.
const STARTER_CHANNELS: (&str, &str) = ("general", "General");

/// `account`'s acceptable pending server invitations, newest first: only the
/// server's name/icon and the inviter's public identity. Invitations across a
/// block in either direction (whenever it was placed), to a server that banned
/// the account, or past [`INVITATION_HOURS`] are hidden.
pub(crate) fn invitations(
    c: &mut PgConnection,
    account: AccountId,
) -> Result<Vec<GuildInvitation>, Failure> {
    query(
        c,
        "SELECT jsonb_strip_nulls(jsonb_build_object('guild_id',g.id,'guild_name',g.name,'guild_icon_id',(SELECT i.id FROM guild_icons i WHERE i.guild_id=g.id),'created_at',v.created_at))||jsonb_build_object('invited_by',CASE WHEN a.id IS NULL THEN NULL ELSE jsonb_strip_nulls(jsonb_build_object('id',a.id,'username',a.username,'display_name',a.display_name,'avatar_id',p.id)) END) AS data FROM guild_invitations v JOIN guilds g ON g.id=v.guild_id LEFT JOIN accounts a ON a.id=v.invited_by LEFT JOIN account_avatars p ON p.account_id=a.id WHERE v.account_id=$1::uuid AND NOT EXISTS(SELECT 1 FROM guild_moderation x WHERE x.guild_id=v.guild_id AND x.account_id=v.account_id AND x.banned) AND NOT EXISTS(SELECT 1 FROM account_blocks b WHERE (b.blocker_id=v.account_id AND b.blocked_id=v.invited_by) OR (b.blocker_id=v.invited_by AND b.blocked_id=v.account_id)) AND v.created_at>statement_timestamp()-make_interval(hours=>$3::integer) ORDER BY v.created_at DESC,v.guild_id LIMIT $2::integer",
        &[
            &account.to_string(),
            &MAX_LISTED_GUILD_INVITATIONS.to_string(),
            &INVITATION_HOURS.to_string(),
        ],
    )
}
/// Makes `actor` a member unless they already are: the one membership path for
/// joining by ID, invite codes and accepted invitations. Capacity follows the
/// owner's current instance role; callers check bans, while timeouts and
/// server mutes/deafens deliberately survive a rejoin.
pub(super) fn join(
    c: &mut PgConnection,
    state: &GuildState,
    actor: AccountId,
) -> Result<(), Failure> {
    if state.members.iter().any(|m| m.account_id == actor) {
        return Ok(());
    }
    let guild = state.guild.id.to_string();
    allocation(
        state.members.len() < capacity(c, state.guild.owner)?.limits.members as usize,
        "Server member limit reached for its owner's instance role",
    )?;
    execute(
        c,
        "INSERT INTO guild_members(guild_id,account_id) VALUES($1::uuid,$2::uuid)",
        &[&guild, &actor.to_string()],
    )?;
    // Joining by any path answers a pending invitation.
    execute(
        c,
        "DELETE FROM guild_invitations WHERE guild_id=$1::uuid AND account_id=$2::uuid",
        &[&guild, &actor.to_string()],
    )?;
    execute(
        c,
        "UPDATE guilds SET revision=revision+1 WHERE id=$1::uuid",
        &[&guild],
    )?;
    Ok(())
}

fn change_guild(
    c: &mut PgConnection,
    state: &GuildState,
    actor: AccountId,
    change: GuildChange,
    set: u8,
    invited: &mut Option<AccountId>,
    // Whether the session confirmed its identity recently. Ownership changes
    // check it only after every check a confirmation cannot fix.
    recent: Result<(), Failure>,
) -> Result<bool, Failure> {
    let guild = state.guild.id.to_string();
    let permissions = effective(state, actor, None);
    let need = |permission| require(permissions.contains(&permission));
    let actor_rank = rank(state, actor);
    match change {
        change @ (GuildChange::CreateCategory { .. }
        | GuildChange::EditCategory { .. }
        | GuildChange::DeleteCategory { .. }
        | GuildChange::EditChannel { .. }) => organization::change(c, state, actor, change)?,
        GuildChange::SetServerMute { account_id, muted } => {
            need(Permission::MuteMembers)?;
            below(state, actor, account_id)?;
            execute(
                c,
                "INSERT INTO guild_moderation(guild_id,account_id,server_muted) VALUES($1::uuid,$2::uuid,$3::boolean) ON CONFLICT(guild_id,account_id) DO UPDATE SET server_muted=EXCLUDED.server_muted",
                &[&guild, &account_id.to_string(), &muted.to_string()],
            )?;
        }
        GuildChange::SetServerDeafen {
            account_id,
            deafened,
        } => {
            need(Permission::DeafenMembers)?;
            below(state, actor, account_id)?;
            execute(
                c,
                "INSERT INTO guild_moderation(guild_id,account_id,server_deafened) VALUES($1::uuid,$2::uuid,$3::boolean) ON CONFLICT(guild_id,account_id) DO UPDATE SET server_deafened=EXCLUDED.server_deafened",
                &[&guild, &account_id.to_string(), &deafened.to_string()],
            )?;
        }
        GuildChange::MoveVoice {
            account_id,
            source_channel_id,
            channel_id,
        } => {
            need(Permission::MoveMembers)?;
            below(state, actor, account_id)?;
            require(source_channel_id != channel_id)?;
            for id in [source_channel_id, channel_id] {
                require(
                    state
                        .channels
                        .iter()
                        .any(|ch| ch.id == id && ch.kind == ChannelKind::Voice),
                )?;
                for account in [actor, account_id] {
                    let p = effective(state, account, Some(id));
                    require(
                        p.contains(&Permission::ViewChannel) && p.contains(&Permission::JoinVoice),
                    )?;
                }
            }
            crate::voice::moderation::check_move(
                state.guild.id,
                source_channel_id,
                channel_id,
                account_id,
            )?;
            disconnect_voice(c, &guild, account_id)?;
            execute(
                c,
                "UPDATE guild_moderation SET move_source=$3::uuid,move_destination=$4::uuid,move_revision=voice_revision WHERE guild_id=$1::uuid AND account_id=$2::uuid",
                &[
                    &guild,
                    &account_id.to_string(),
                    &source_channel_id.to_string(),
                    &channel_id.to_string(),
                ],
            )?;
        }
        GuildChange::Rename { name: value } => {
            need(Permission::ManageGuild)?;
            execute(
                c,
                "UPDATE guilds SET name=$2 WHERE id=$1::uuid",
                &[&guild, name(&value)?],
            )?;
        }
        GuildChange::SetPassword { password } => {
            need(Permission::ManageGuild)?;
            let hash = match password {
                None => None,
                Some(GuildPassword(value)) => {
                    if value.is_empty() {
                        return Err(Failure::Invalid("Enter a server password, or remove it"));
                    }
                    let value = guild_password(Some(&value))?.unwrap_or_default();
                    Some(hash_guild_password(value)?)
                }
            };
            // Members and invite links are unaffected; only joining by ID changes.
            execute(
                c,
                "UPDATE guilds SET password_hash=NULLIF($2,'') WHERE id=$1::uuid",
                &[&guild, hash.as_deref().unwrap_or_default()],
            )?;
        }
        GuildChange::Delete {} => {
            require(actor == state.guild.owner)?;
            recent?;
            execute(c, "DELETE FROM guilds WHERE id=$1::uuid", &[&guild])?;
            return Ok(true);
        }
        GuildChange::AddMember { username } => {
            // An invitation, not a membership: see `GuildInvitation`.
            need(Permission::ManageInvites)?;
            // The key-share lock orders the target before its invitation rows, as
            // account deletion does, so pruning below cannot deadlock with it.
            let id: AccountId = query(
                c,
                "SELECT to_jsonb(id) AS data FROM accounts WHERE username=$1 AND email_verified FOR KEY SHARE",
                &[&username.trim().to_ascii_lowercase()],
            )?
            .pop()
            .ok_or(Failure::Invalid("Verified account not found"))?;
            // Members (including the actor) keep the former duplicate-membership error.
            if state.members.iter().any(|m| m.account_id == id) {
                return Err(Failure::Conflict);
            }
            not_banned(c, state.guild.id, id)?;
            let (guild_id, target, inviter) = (&guild, &id.to_string(), &actor.to_string());
            let hours = &INVITATION_HOURS.to_string();
            // Expired invitations are gone for good; drop this server's under its lock.
            execute(
                c,
                "DELETE FROM guild_invitations WHERE guild_id=$1::uuid AND created_at<=statement_timestamp()-make_interval(hours=>$2::integer)",
                &[guild_id, hours],
            )?;
            // Repeats while outstanding keep the first invitation and its slot.
            let outstanding: Vec<AccountId> = query(
                c,
                "SELECT to_jsonb(account_id) AS data FROM guild_invitations WHERE guild_id=$1::uuid",
                &[guild_id],
            )?;
            if outstanding.contains(&id) {
                return Ok(false);
            }
            // Members plus outstanding invitations stay within the member limit.
            let limits = capacity(c, state.guild.owner)?.limits;
            allocation(
                state.members.len() + outstanding.len() < limits.members as usize,
                "Server member limit reached for its owner's instance role",
            )?;
            // Stored even across a block in either direction, so the slot it takes
            // and the response are identical and the inviter cannot learn of the
            // block; the listing and acceptance hide such an invitation, and the
            // blocked invitee is not woken for it.
            execute(
                c,
                "INSERT INTO guild_invitations(guild_id,account_id,invited_by) VALUES($1::uuid,$2::uuid,$3::uuid)",
                &[guild_id, target, inviter],
            )?;
            if query::<bool>(c, "SELECT to_jsonb(TRUE) AS data FROM account_blocks b WHERE (b.blocker_id=$1::uuid AND b.blocked_id=$2::uuid) OR (b.blocker_id=$2::uuid AND b.blocked_id=$1::uuid) LIMIT 1", &[target, inviter])?.is_empty() {
                *invited = Some(id);
            }
        }
        GuildChange::RemoveMember { account_id } => {
            need(Permission::KickMembers)?;
            below(state, actor, account_id)?;
            disconnect_voice(c, &guild, account_id)?;
            execute(
                c,
                "DELETE FROM guild_members WHERE guild_id=$1::uuid AND account_id=$2::uuid",
                &[&guild, &account_id.to_string()],
            )?;
        }
        GuildChange::BanMember { account_id } => {
            need(Permission::BanMembers)?;
            below(state, actor, account_id)?;
            let count: i64 = query(c,"SELECT to_jsonb(count(*)) AS data FROM guild_moderation WHERE guild_id=$1::uuid AND banned", &[&guild])?.pop().unwrap_or(0);
            if count >= 1000 {
                return Err(Failure::Invalid("Server ban limit reached (1000)"));
            }
            execute(
                c,
                "INSERT INTO guild_moderation(guild_id,account_id,banned,voice_revision) VALUES($1::uuid,$2::uuid,TRUE,1) ON CONFLICT (guild_id,account_id) DO UPDATE SET banned=TRUE,voice_revision=guild_moderation.voice_revision+1",
                &[&guild, &account_id.to_string()],
            )?;
            execute(
                c,
                "DELETE FROM guild_members WHERE guild_id=$1::uuid AND account_id=$2::uuid",
                &[&guild, &account_id.to_string()],
            )?;
        }
        GuildChange::UnbanMember { account_id } => {
            need(Permission::BanMembers)?;
            if execute(
                c,
                "UPDATE guild_moderation SET banned=FALSE WHERE guild_id=$1::uuid AND account_id=$2::uuid AND banned",
                &[&guild, &account_id.to_string()],
            )? != 1
            {
                return Err(Failure::Conflict);
            }
        }
        GuildChange::TimeoutMember {
            account_id,
            duration_seconds,
        } => {
            need(Permission::ModerateMembers)?;
            below(state, actor, account_id)?;
            if duration_seconds.is_some_and(|s| !(1..=2_419_200).contains(&s)) {
                return Err(Failure::Invalid(
                    "Timeout must be between 1 second and 28 days",
                ));
            }
            execute(
                c,
                "INSERT INTO guild_moderation(guild_id,account_id,timeout_until) VALUES($1::uuid,$2::uuid,CASE WHEN $3='' THEN NULL ELSE clock_timestamp()+($3||' seconds')::interval END) ON CONFLICT (guild_id,account_id) DO UPDATE SET timeout_until=EXCLUDED.timeout_until",
                &[
                    &guild,
                    &account_id.to_string(),
                    &duration_seconds.map(|s| s.to_string()).unwrap_or_default(),
                ],
            )?;
            if duration_seconds.is_some() {
                disconnect_voice(c, &guild, account_id)?;
            }
        }
        GuildChange::DisconnectVoice { account_id } => {
            need(Permission::MoveMembers)?;
            below(state, actor, account_id)?;
            disconnect_voice(c, &guild, account_id)?;
        }
        GuildChange::Leave {} => {
            require(actor != state.guild.owner)?;
            disconnect_voice(c, &guild, actor)?;
            execute(
                c,
                "DELETE FROM guild_members WHERE guild_id=$1::uuid AND account_id=$2::uuid",
                &[&guild, &actor.to_string()],
            )?;
        }
        GuildChange::TransferOwner { account_id } => {
            require(actor == state.guild.owner && actor != account_id)?;
            member(state, account_id)?;
            verified(c, account_id)?;
            let limits = owned_slot(c, account_id)?;
            allocation(
                state.members.len() <= limits.members as usize
                    && state.roles.len() <= limits.roles as usize
                    && state
                        .channels
                        .iter()
                        .filter(|ch| ch.kind == ChannelKind::Text)
                        .count()
                        <= limits.text_channels as usize
                    && state
                        .channels
                        .iter()
                        .filter(|ch| ch.kind == ChannelKind::Voice)
                        .count()
                        <= limits.voice_channels as usize,
                "Server exceeds the new owner's limits; reduce its channels, members or roles before transferring",
            )?;
            recent?;
            execute(
                c,
                "UPDATE guilds SET owner=$2::uuid WHERE id=$1::uuid",
                &[&guild, &account_id.to_string()],
            )?;
            // Nobody can moderate an owner. Release prior server restrictions at
            // transfer so ownership cannot strand the new owner permanently muted.
            let flags: (bool,bool)=query(c,"SELECT jsonb_build_array(server_muted,server_deafened) AS data FROM guild_moderation WHERE guild_id=$1::uuid AND account_id=$2::uuid", &[&guild,&account_id.to_string()])?.pop().unwrap_or_default();
            execute(
                c,
                "UPDATE guild_moderation SET server_muted=FALSE,server_deafened=FALSE WHERE guild_id=$1::uuid AND account_id=$2::uuid",
                &[&guild, &account_id.to_string()],
            )?;
            for (enabled, change) in [
                (
                    flags.0,
                    GuildChange::SetServerMute {
                        account_id,
                        muted: false,
                    },
                ),
                (
                    flags.1,
                    GuildChange::SetServerDeafen {
                        account_id,
                        deafened: false,
                    },
                ),
            ] {
                if enabled {
                    organization::audit(
                        c,
                        state,
                        actor,
                        &change,
                        "Released on ownership transfer",
                    )?;
                }
            }
        }
        GuildChange::CreateRole {
            name: value,
            position,
            permissions: grants,
            appearance,
        } => {
            need(Permission::ManageRoles)?;
            allocation(
                state.roles.len() < capacity(c, state.guild.owner)?.limits.roles as usize,
                "Server role limit reached for its owner's instance role (including Everyone)",
            )?;
            require(position > 0 && position <= 10000 && position < actor_rank)?;
            grantable(state, actor, &grants)?;
            let appearance = appearance.unwrap_or_default();
            execute(
                c,
                "INSERT INTO guild_roles(guild_id,name,position,permissions,color,hoist) VALUES($1::uuid,$2,$3::integer,$4::jsonb,NULLIF($5,'')::integer,$6::boolean)",
                &[
                    &guild,
                    name(&value)?,
                    &position.to_string(),
                    &json(&grants)?,
                    &color(appearance),
                    &appearance.hoist.to_string(),
                ],
            )?;
        }
        GuildChange::EditRole {
            role_id,
            name: value,
            position,
            permissions: mut grants,
            appearance,
        } => {
            need(Permission::ManageRoles)?;
            let r = role(state, role_id)?;
            require(
                r.position < actor_rank
                    && position < actor_rank
                    && (0..=10000).contains(&position)
                    && r.everyone == (position == 0),
            )?;
            // Older clients neither see nor send newer permission names or
            // display settings; keep what they could not have edited.
            grants.extend(hidden(&r.permissions, set));
            let appearance = appearance.unwrap_or(r.appearance());
            // Everyone applies to every member: no colour, never its own section.
            require(!(r.everyone && appearance != RoleAppearance::default()))?;
            grantable(state, actor, &grants)?;
            grantable(state, actor, &r.permissions)?;
            execute(
                c,
                "UPDATE guild_roles SET name=$3,position=$4::integer,permissions=$5::jsonb,color=NULLIF($6,'')::integer,hoist=$7::boolean WHERE guild_id=$1::uuid AND id=$2::uuid",
                &[
                    &guild,
                    &role_id.to_string(),
                    name(&value)?,
                    &position.to_string(),
                    &json(&grants)?,
                    &color(appearance),
                    &appearance.hoist.to_string(),
                ],
            )?;
        }
        GuildChange::DeleteRole { role_id } => {
            need(Permission::ManageRoles)?;
            let r = role(state, role_id)?;
            require(!r.everyone && r.position < actor_rank)?;
            grantable(state, actor, &r.permissions)?;
            execute(
                c,
                "DELETE FROM guild_roles WHERE guild_id=$1::uuid AND id=$2::uuid",
                &[&guild, &role_id.to_string()],
            )?;
        }
        GuildChange::AssignRole {
            account_id,
            role_id,
            assigned,
        } => {
            need(Permission::ManageRoles)?;
            below(state, actor, account_id)?;
            let r = role(state, role_id)?;
            require(!r.everyone && r.position < actor_rank)?;
            grantable(state, actor, &r.permissions)?;
            for o in state
                .overrides
                .iter()
                .filter(|o| o.target == OverrideTarget::Role(role_id))
            {
                grantable(state, actor, &o.allow)?;
                grantable(state, actor, &o.deny)?;
            }
            if assigned {
                execute(
                    c,
                    "INSERT INTO guild_member_roles(guild_id,account_id,role_id) VALUES($1::uuid,$2::uuid,$3::uuid) ON CONFLICT DO NOTHING",
                    &[&guild, &account_id.to_string(), &role_id.to_string()],
                )?;
            } else {
                execute(
                    c,
                    "DELETE FROM guild_member_roles WHERE guild_id=$1::uuid AND account_id=$2::uuid AND role_id=$3::uuid",
                    &[&guild, &account_id.to_string(), &role_id.to_string()],
                )?;
            }
        }
        GuildChange::CreateChannel { name: value, kind } => {
            need(Permission::ManageChannels)?;
            let limits = capacity(c, state.guild.owner)?.limits;
            let maximum = match kind {
                ChannelKind::Text => limits.text_channels,
                ChannelKind::Voice => limits.voice_channels,
            };
            allocation(
                state.channels.iter().filter(|ch| ch.kind == kind).count() < maximum as usize,
                match kind {
                    ChannelKind::Text => {
                        "Text channel limit reached for the server owner's instance role"
                    }
                    ChannelKind::Voice => {
                        "Voice channel limit reached for the server owner's instance role"
                    }
                },
            )?;
            execute(
                c,
                "INSERT INTO channels(guild_id,name,kind) VALUES($1::uuid,$2,$3)",
                &[
                    &guild,
                    name(&value)?,
                    if kind == ChannelKind::Text {
                        "text"
                    } else {
                        "voice"
                    },
                ],
            )?;
        }
        GuildChange::DeleteChannel { channel_id } => {
            need(Permission::ManageChannels)?;
            require(state.channels.iter().any(|ch| ch.id == channel_id))?;
            execute(
                c,
                "DELETE FROM channels WHERE guild_id=$1::uuid AND id=$2::uuid",
                &[&guild, &channel_id.to_string()],
            )?;
        }
        GuildChange::SetOverride {
            channel_id,
            target,
            mut allow,
            mut deny,
        } => {
            need(Permission::ManageRoles)?;
            if let Some(old) = state
                .overrides
                .iter()
                .find(|o| o.channel_id == channel_id && o.target == target)
            {
                allow.extend(hidden(&old.allow, set).filter(|p| !deny.contains(p)));
                deny.extend(hidden(&old.deny, set).filter(|p| !allow.contains(p)));
            }
            require(
                state.overrides.len() < 1000
                    || state
                        .overrides
                        .iter()
                        .any(|o| o.channel_id == channel_id && o.target == target),
            )?;
            require(state.channels.iter().any(|ch| ch.id == channel_id))?;
            require(
                allow.is_disjoint(&deny)
                    && !allow.contains(&Permission::Administrator)
                    && !deny.contains(&Permission::Administrator),
            )?;
            grantable(state, actor, &allow)?;
            grantable(state, actor, &deny)?;
            override_target(state, actor, target)?;
            // Deleting an existing deny is also a permission grant; check its complete contents.
            if let Some(old) = state
                .overrides
                .iter()
                .find(|o| o.channel_id == channel_id && o.target == target)
            {
                grantable(state, actor, &old.allow)?;
                grantable(state, actor, &old.deny)?;
            }
            delete_override(c, &guild, &channel_id.to_string(), target)?;
            let (role_id, account_id) = match target {
                OverrideTarget::Role(id) => (id.to_string(), String::new()),
                OverrideTarget::Member(id) => (String::new(), id.to_string()),
            };
            execute(
                c,
                "INSERT INTO channel_overrides(guild_id,channel_id,role_id,account_id,allow,deny) VALUES($1::uuid,$2::uuid,NULLIF($3,'')::uuid,NULLIF($4,'')::uuid,$5::jsonb,$6::jsonb)",
                &[
                    &guild,
                    &channel_id.to_string(),
                    &role_id,
                    &account_id,
                    &json(&allow)?,
                    &json(&deny)?,
                ],
            )?;
        }
        GuildChange::DeleteOverride { channel_id, target } => {
            need(Permission::ManageRoles)?;
            require(state.channels.iter().any(|ch| ch.id == channel_id))?;
            override_target(state, actor, target)?;
            if let Some(old) = state
                .overrides
                .iter()
                .find(|o| o.channel_id == channel_id && o.target == target)
            {
                grantable(state, actor, &old.allow)?;
                grantable(state, actor, &old.deny)?;
            }
            delete_override(c, &guild, &channel_id.to_string(), target)?;
        }
        GuildChange::SetNickname {
            account_id,
            nickname,
        } => {
            if account_id == actor {
                need(Permission::ChangeNickname)?;
            } else {
                need(Permission::ManageNicknames)?;
                below(state, actor, account_id)?;
            }
            let nickname = match nickname.as_deref() {
                None => "",
                Some(value) if thiscord_shared::account::valid_display_name(value) => value.trim(),
                Some(_) => {
                    return Err(Failure::Invalid(
                        "Nickname must be 1 to 64 characters without control characters",
                    ));
                }
            };
            execute(
                c,
                "UPDATE guild_members SET nickname=NULLIF($3,'') WHERE guild_id=$1::uuid AND account_id=$2::uuid",
                &[&guild, &account_id.to_string(), nickname],
            )?;
        }
    }
    Ok(false)
}
/// Role colour as a nullable integer parameter.
fn color(appearance: RoleAppearance) -> String {
    appearance
        .color
        .map(|c| u32::from(c).to_string())
        .unwrap_or_default()
}
fn override_target(
    state: &GuildState,
    actor: AccountId,
    target: OverrideTarget,
) -> Result<(), Failure> {
    match target {
        OverrideTarget::Role(id) => {
            let r = role(state, id)?;
            require(r.position < rank(state, actor))?;
            grantable(state, actor, &r.permissions)
        }
        OverrideTarget::Member(id) => below(state, actor, id),
    }
}
fn delete_override(
    c: &mut PgConnection,
    guild: &str,
    channel: &str,
    target: OverrideTarget,
) -> Result<(), Failure> {
    match target {
        OverrideTarget::Role(id) => execute(
            c,
            "DELETE FROM channel_overrides WHERE guild_id=$1::uuid AND channel_id=$2::uuid AND role_id=$3::uuid",
            &[guild, channel, &id.to_string()],
        )?,
        OverrideTarget::Member(id) => execute(
            c,
            "DELETE FROM channel_overrides WHERE guild_id=$1::uuid AND channel_id=$2::uuid AND account_id=$3::uuid",
            &[guild, channel, &id.to_string()],
        )?,
    };
    Ok(())
}

const MODERATION_PERMISSIONS: [Permission; 7] = [
    Permission::KickMembers,
    Permission::BanMembers,
    Permission::ModerateMembers,
    Permission::MoveMembers,
    Permission::MuteMembers,
    Permission::DeafenMembers,
    Permission::ManageNicknames,
];
fn disconnect_voice(c: &mut PgConnection, guild: &str, account: AccountId) -> Result<(), Failure> {
    execute(
        c,
        "INSERT INTO guild_moderation(guild_id,account_id,voice_revision) VALUES($1::uuid,$2::uuid,1) ON CONFLICT (guild_id,account_id) DO UPDATE SET voice_revision=guild_moderation.voice_revision+1,move_source=NULL,move_destination=NULL,move_revision=NULL",
        &[guild, &account.to_string()],
    )?;
    Ok(())
}
fn can_moderate(state: &GuildState, actor: AccountId) -> bool {
    let permissions = effective(state, actor, None);
    MODERATION_PERMISSIONS
        .iter()
        .any(|p| permissions.contains(p))
}
fn not_banned(c: &mut PgConnection, guild: GuildId, account: AccountId) -> Result<(), Failure> {
    require(query::<bool>(c,"SELECT to_jsonb(banned) AS data FROM guild_moderation WHERE guild_id=$1::uuid AND account_id=$2::uuid AND banned", &[&guild.to_string(),&account.to_string()])?.is_empty())
}
fn moderation(
    c: &mut PgConnection,
    state: &GuildState,
    actor: AccountId,
) -> Result<ModerationState, Failure> {
    require(can_moderate(state, actor))?;
    let permissions = effective(state, actor, None);
    let can_unban = permissions.contains(&Permission::BanMembers);
    let voice_flags: Vec<(AccountId, bool, bool)> = query(
        c,
        "SELECT jsonb_build_array(account_id,server_muted,server_deafened) AS data FROM guild_moderation WHERE guild_id=$1::uuid AND account_id IN(SELECT account_id FROM guild_members WHERE guild_id=$1::uuid)",
        &[&state.guild.id.to_string()],
    )?;
    // Voice channels a move could use: both people need ViewChannel and JoinVoice.
    let joinable = |account: AccountId| -> Vec<ChannelId> {
        state
            .channels
            .iter()
            .filter(|ch| ch.kind == ChannelKind::Voice)
            .filter(|ch| {
                let p = effective(state, account, Some(ch.id));
                p.contains(&Permission::ViewChannel) && p.contains(&Permission::JoinVoice)
            })
            .map(|ch| ch.id)
            .collect()
    };
    let actor_channels = if permissions.contains(&Permission::MoveMembers) {
        joinable(actor)
    } else {
        vec![]
    };
    let members = state
        .members
        .iter()
        .map(|m| ModerationMember {
            move_channels: if actor_channels.is_empty()
                || below(state, actor, m.account_id).is_err()
            {
                vec![]
            } else {
                joinable(m.account_id)
                    .into_iter()
                    .filter(|ch| actor_channels.contains(ch))
                    .collect()
            },
            account_id: m.account_id,
            username: m.username.clone(),
            display_name: m.display_name.clone(),
            timeout_until: m.timeout_until,
            server_muted: voice_flags
                .iter()
                .any(|(id, muted, _)| *id == m.account_id && *muted),
            server_deafened: voice_flags
                .iter()
                .any(|(id, _, deafened)| *id == m.account_id && *deafened),
            actions: MODERATION_PERMISSIONS
                .into_iter()
                .filter(|p| permissions.contains(p) && below(state, actor, m.account_id).is_ok())
                .collect(),
        })
        .collect();
    let bans = if can_unban {
        query(
            c,
            "SELECT jsonb_build_object('account_id',m.account_id,'username',a.username,'display_name',a.display_name) AS data FROM guild_moderation m JOIN accounts a ON a.id=m.account_id WHERE m.guild_id=$1::uuid AND m.banned ORDER BY a.username",
            &[&state.guild.id.to_string()],
        )?
    } else {
        vec![]
    };
    Ok(ModerationState {
        guild: state.guild.clone(),
        members,
        bans,
        can_unban,
    })
}
