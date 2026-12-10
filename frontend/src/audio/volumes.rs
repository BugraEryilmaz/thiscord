//! Local-only speaker levels. Call disk methods on a serialized blocking task,
//! never the media worker or device callbacks.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};
use thiscord_shared::{AccountId, GuildId, audio::SpeakerVolumeTarget};

#[derive(Default, Serialize, Deserialize)]
pub struct Store {
    guilds: BTreeMap<GuildId, BTreeMap<AccountId, f32>>,
    #[serde(default)]
    shared_audio: BTreeMap<GuildId, BTreeMap<AccountId, f32>>,
}

pub struct Profile {
    pub guild_id: GuildId,
    gains: BTreeMap<AccountId, f32>,
    shared_audio: BTreeMap<AccountId, f32>,
}
impl Profile {
    pub fn gain(&self, account: AccountId, shared_audio: bool) -> f32 {
        let gains = if shared_audio {
            &self.shared_audio
        } else {
            &self.gains
        };
        gains.get(&account).copied().unwrap_or(1.0)
    }
    pub fn set(&mut self, target: SpeakerVolumeTarget, gain: f32) -> Result<(), String> {
        validate(gain)?;
        if self.guild_id != target.guild_id {
            return Err("Voice channel changed; adjust the current speaker instead".into());
        }
        let gains = if target.shared_audio {
            &mut self.shared_audio
        } else {
            &mut self.gains
        };
        gains.insert(target.account_id, gain);
        Ok(())
    }
}
fn validate(gain: f32) -> Result<(), String> {
    if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
        return Err("Volume must be between 0 and 200%".into());
    }
    Ok(())
}
impl Store {
    /// Saved scopes (guilds, and conversations for private/group calls) and
    /// saved levels are each bounded; scopes with the fewest levels go first.
    const MAX: usize = 4096;
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::read(path).map_err(|(_, message)| message.into())
    }
    /// `Err((true, _))` when the file could not be read, `Err((false, _))`
    /// when its contents are unusable.
    fn read(path: &Path) -> Result<Self, (bool, &'static str)> {
        const UNREADABLE: &str = "Cannot read speaker volume settings";
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err((true, UNREADABLE)),
        };
        use std::io::Read;
        let mut data = Vec::new();
        file.take(524_289)
            .read_to_end(&mut data)
            .map_err(|_| (true, UNREADABLE))?;
        if data.len() > 524_288 {
            return Err((false, "Speaker volume settings file is too large"));
        }
        let mut store: Self = serde_json::from_slice(&data)
            .map_err(|_| (false, "Invalid speaker volume settings file"))?;
        // Out-of-range levels are dropped, so one bad entry never costs every
        // other saved level. An oversized store is pruned on the next save.
        for gains in store
            .guilds
            .values_mut()
            .chain(store.shared_audio.values_mut())
        {
            gains.retain(|_, gain| validate(*gain).is_ok());
        }
        Ok(store)
    }
    /// Voice must start even when the file is unreadable or corrupt: such a
    /// file plays everyone at 100%.
    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).unwrap_or_default()
    }
    /// The store a new level is saved into: a corrupt or oversized file is
    /// replaced, but a read failure (a file briefly locked by a scanner, say)
    /// fails the save instead of wiping every saved level.
    pub fn load_for_save(path: &Path) -> Result<Self, String> {
        match Self::read(path) {
            Err((true, message)) => Err(message.into()),
            stored => Ok(stored.unwrap_or_default()),
        }
    }
    fn over_limit(&self) -> bool {
        self.guilds.len() + self.shared_audio.len() > Self::MAX
            || self
                .guilds
                .values()
                .chain(self.shared_audio.values())
                .map(BTreeMap::len)
                .sum::<usize>()
                > Self::MAX
    }
    /// Drops whole scopes other than the one holding `keep` until the store
    /// fits, those with the fewest saved levels first.
    fn prune(&mut self, keep: SpeakerVolumeTarget) {
        while self.over_limit() {
            let levels = |scope: &GuildId| {
                self.guilds.get(scope).map_or(0, BTreeMap::len)
                    + self.shared_audio.get(scope).map_or(0, BTreeMap::len)
            };
            let smallest = self
                .guilds
                .keys()
                .chain(self.shared_audio.keys())
                .filter(|scope| **scope != keep.guild_id)
                .min_by_key(|scope| (levels(scope), **scope))
                .copied();
            let Some(scope) = smallest else {
                break;
            };
            self.guilds.remove(&scope);
            self.shared_audio.remove(&scope);
        }
        // Only `keep`'s scope is left and it alone is too large: trim other
        // people's levels from it, never the one just saved.
        while self.over_limit() {
            let removed = [&mut self.guilds, &mut self.shared_audio]
                .into_iter()
                .flat_map(|scopes| scopes.values_mut())
                .find_map(|gains| {
                    let account = gains.keys().copied().find(|a| *a != keep.account_id)?;
                    gains.remove(&account)
                });
            if removed.is_none() {
                break;
            }
        }
        self.guilds.retain(|_, gains| !gains.is_empty());
        self.shared_audio.retain(|_, gains| !gains.is_empty());
    }
    pub fn profile(&self, guild_id: GuildId) -> Profile {
        self.profile_saved_as(guild_id, guild_id)
    }
    /// Levels for the room `guild_id`, saved under `saved_as`: a private or
    /// group call's conversation, so levels outlive the call ID.
    pub fn profile_saved_as(&self, guild_id: GuildId, saved_as: GuildId) -> Profile {
        Profile {
            guild_id,
            gains: self.guilds.get(&saved_as).cloned().unwrap_or_default(),
            shared_audio: self
                .shared_audio
                .get(&saved_as)
                .cloned()
                .unwrap_or_default(),
        }
    }
    pub fn save(
        &mut self,
        path: &Path,
        target: SpeakerVolumeTarget,
        gain: f32,
    ) -> Result<(), String> {
        validate(gain)?;
        let guilds = if target.shared_audio {
            &mut self.shared_audio
        } else {
            &mut self.guilds
        };
        guilds
            .entry(target.guild_id)
            .or_default()
            .insert(target.account_id, gain);
        self.prune(target);
        let data = serde_json::to_vec(self).map_err(|_| "Invalid speaker volume settings")?;
        std::fs::create_dir_all(path.parent().ok_or("Invalid settings directory")?)
            .map_err(|_| "Cannot create settings directory")?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, data).map_err(|_| "Cannot save speaker volume settings")?;
        std::fs::rename(temporary, path).map_err(|_| "Cannot save speaker volume settings")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target(guild: u8, account: u8) -> SpeakerVolumeTarget {
        SpeakerVolumeTarget {
            shared_audio: false,
            guild_id: format!("00000000-0000-0000-0000-{guild:012}")
                .parse()
                .unwrap(),
            account_id: format!("00000000-0000-0000-0000-{account:012}")
                .parse()
                .unwrap(),
        }
    }
    #[test]
    fn legacy_voice_preferences_and_shared_audio_are_independent() {
        let voice = target(1, 1);
        let screen = SpeakerVolumeTarget {
            shared_audio: true,
            ..voice
        };
        let legacy = serde_json::json!({"guilds": {voice.guild_id.to_string(): {voice.account_id.to_string(): 0.4}}});
        let mut store: Store = serde_json::from_value(legacy).unwrap();
        let mut profile = store.profile(voice.guild_id);
        assert_eq!(profile.gain(voice.account_id, false), 0.4);
        assert_eq!(profile.gain(voice.account_id, true), 1.0);
        profile.set(screen, 0.0).unwrap();
        assert_eq!(profile.gain(voice.account_id, false), 0.4);
        assert_eq!(profile.gain(voice.account_id, true), 0.0);
        let path = std::env::temp_dir().join(format!(
            "thiscord-screen-volumes-{}.json",
            std::process::id()
        ));
        store.save(&path, screen, 0.0).unwrap();
        let loaded = Store::load(&path).unwrap().profile(voice.guild_id);
        assert_eq!(loaded.gain(voice.account_id, false), 0.4);
        assert_eq!(loaded.gain(voice.account_id, true), 0.0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn disk_roundtrip_isolates_guilds_and_accounts_and_replaces_existing_file() {
        let path =
            std::env::temp_dir().join(format!("thiscord-volumes-{}.json", std::process::id()));
        let a = target(1, 1);
        let b = target(2, 1);
        let mut store = Store::default();
        store.save(&path, a, 0.0).unwrap();
        store.save(&path, b, 1.8).unwrap();
        let loaded = Store::load(&path).unwrap();
        assert_eq!(loaded.profile(a.guild_id).gain(a.account_id, false), 0.0);
        assert_eq!(loaded.profile(b.guild_id).gain(b.account_id, false), 1.8);
        assert_eq!(
            loaded
                .profile(a.guild_id)
                .gain(target(1, 2).account_id, false),
            1.0
        );
        let mut profile = loaded.profile(a.guild_id);
        assert!(profile.set(b, 0.5).is_err());
        assert!(store.save(&path, a, f32::NAN).is_err());
        assert!(store.save(&path, a, 2.1).is_err());
        assert_eq!(
            Store::load(&path)
                .unwrap()
                .profile(a.guild_id)
                .gain(a.account_id, false),
            0.0
        );
        std::fs::write(&path, b"broken").unwrap();
        assert!(Store::load(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            Store::load(&path)
                .unwrap()
                .profile(a.guild_id)
                .gain(a.account_id, false),
            1.0
        );
    }

    #[test]
    fn call_levels_follow_the_conversation_not_the_call() {
        let conversation = target(7, 1).guild_id;
        let first_call = target(8, 1);
        let mut store = Store::default();
        let mut profile = store.profile_saved_as(first_call.guild_id, conversation);
        // Volume controls address the room; only storage uses the conversation.
        profile.set(first_call, 0.3).unwrap();
        let path =
            std::env::temp_dir().join(format!("thiscord-call-volumes-{}.json", std::process::id()));
        let saved = SpeakerVolumeTarget {
            guild_id: conversation,
            ..first_call
        };
        store.save(&path, saved, 0.3).unwrap();
        let next_call = target(9, 1).guild_id;
        let loaded = Store::load(&path).unwrap();
        let profile = loaded.profile_saved_as(next_call, conversation);
        assert_eq!(profile.guild_id, next_call);
        assert_eq!(profile.gain(first_call.account_id, false), 0.3);
        assert_eq!(
            loaded.profile(next_call).gain(first_call.account_id, false),
            1.0
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn oversized_or_invalid_files_degrade_instead_of_blocking_voice() {
        let path = std::env::temp_dir().join(format!(
            "thiscord-volumes-limit-{}.json",
            std::process::id()
        ));
        // A file from before call levels followed conversations: one scope per call.
        let mut guilds = serde_json::Map::new();
        for scope in 0..Store::MAX + 10 {
            let t = target(0, 1);
            let scope = format!("00000000-0000-0000-0001-{scope:012}");
            guilds.insert(scope, serde_json::json!({t.account_id.to_string(): 0.5}));
        }
        // Keyed below the per-call scopes but with two valid levels, so
        // pruning (fewest levels first) keeps it.
        let bad = SpeakerVolumeTarget {
            guild_id: "00000000-0000-0000-0000-000000000099".parse().unwrap(),
            ..target(1, 2)
        };
        guilds.insert(
            bad.guild_id.to_string(),
            serde_json::json!({
                bad.account_id.to_string(): 9.0,
                target(1, 3).account_id.to_string(): 0.25,
                target(1, 4).account_id.to_string(): 0.75,
            }),
        );
        std::fs::write(&path, serde_json::json!({ "guilds": guilds }).to_string()).unwrap();
        let mut store = Store::load(&path).unwrap();
        let kept = store.profile(bad.guild_id);
        assert_eq!(
            kept.gain(bad.account_id, false),
            1.0,
            "invalid level dropped"
        );
        assert_eq!(kept.gain(target(1, 3).account_id, false), 0.25);
        // Saving into a full store keeps the new level and stays bounded.
        let fresh = target(2, 1);
        store.save(&path, fresh, 1.5).unwrap();
        let loaded = Store::load(&path).unwrap();
        assert!(!loaded.over_limit());
        assert_eq!(
            loaded.profile(fresh.guild_id).gain(fresh.account_id, false),
            1.5
        );
        // Pruning took single-level per-call scopes, not the two-level one.
        assert_eq!(
            loaded
                .profile(bad.guild_id)
                .gain(target(1, 3).account_id, false),
            0.25
        );
        std::fs::write(&path, b"broken").unwrap();
        assert!(Store::load(&path).is_err());
        let defaults = Store::load_or_default(&path).profile(fresh.guild_id);
        assert_eq!(defaults.gain(fresh.account_id, false), 1.0);
        // A corrupt file is replaced by the next save.
        assert!(Store::load_for_save(&path).is_ok());
        std::fs::remove_file(&path).unwrap();
    }
}
