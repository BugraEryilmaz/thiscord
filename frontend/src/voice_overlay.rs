use thiscord_shared::{
    AccountId, ChannelId,
    audio::AudioStatus,
    overlay::{
        MAX_OFFSET, OverlayCorner, OverlayHuddles, OverlayLayout, OverlayParticipant,
        OverlaySettings, OverlaySnapshot,
    },
    voice::VoiceStatus,
};

/// Reuse overlay activity rules in channel views, without attributing another
/// call's audio or screen-share audio to a visible participant.
pub fn speaking_in_channel(
    voice: &VoiceStatus,
    audio: Option<&AudioStatus>,
    channel: ChannelId,
) -> std::collections::BTreeSet<AccountId> {
    in_channel(voice, audio, channel, |p| p.speaking)
}

/// People in `channel` whose soundboard sound is playing on this device.
pub fn soundboard_in_channel(
    voice: &VoiceStatus,
    audio: Option<&AudioStatus>,
    channel: ChannelId,
) -> std::collections::BTreeSet<AccountId> {
    in_channel(voice, audio, channel, |p| p.soundboard)
}

fn in_channel(
    voice: &VoiceStatus,
    audio: Option<&AudioStatus>,
    channel: ChannelId,
    active: impl Fn(&OverlayParticipant) -> bool,
) -> std::collections::BTreeSet<AccountId> {
    if voice.channel_id != Some(channel) {
        return Default::default();
    }
    audio
        .map(|audio| {
            snapshot(voice, audio)
                .participants
                .into_iter()
                .filter(|p| active(p))
                .map(|p| p.account_id)
                .collect()
        })
        .unwrap_or_default()
}

/// Roster for the overlay. While the room is split into huddles, the viewer
/// comes first, then the people they hear, then each other huddle (main room
/// last), so the overlay can group them.
pub fn snapshot(voice: &VoiceStatus, audio: &AudioStatus) -> OverlaySnapshot {
    if !voice.connected || voice.channel_id.is_none() {
        return OverlaySnapshot::default();
    }
    let own = voice
        .participants
        .iter()
        .find(|p| voice.own_slot == Some(p.slot));
    let mut snapshot = OverlaySnapshot {
        participants: voice
            .participants
            .iter()
            .map(|p| {
                let is_self = voice.own_slot == Some(p.slot);
                let activity = if is_self {
                    audio.transmitting
                } else {
                    audio.streams.iter().any(|s| {
                        s.speaking
                            && s.target
                                .is_some_and(|t| t.account_id == p.account_id && !t.shared_audio)
                    })
                };
                let audible = is_self || own.is_none_or(|own| own.hears(p));
                OverlayParticipant {
                    is_self,
                    account_id: p.account_id,
                    name: p.display_name().to_owned(),
                    avatar_id: p.avatar_id,
                    speaking: audio.running
                        && audible
                        && activity
                        && p.can_speak
                        && !p.is_muted()
                        && !p.is_deafened(),
                    muted: p.is_muted() || !p.can_speak,
                    deafened: p.is_deafened(),
                    huddle: p.huddle,
                    audible,
                    // Deafening stops clips mid-play; the indicator stops with them.
                    soundboard: audio.soundboard.contains(&p.account_id)
                        && !own.is_some_and(|own| own.is_deafened()),
                }
            })
            .collect(),
        layout: OverlayLayout::default(),
        huddles: own
            .filter(|own| own.split)
            .map(|own| OverlayHuddles { own: own.huddle }),
        muted_speech: false,
    };
    let split = snapshot.huddles.is_some();
    snapshot.participants.sort_by_key(|p| {
        let group = if !split || p.audible {
            0
        } else if p.huddle == 0 {
            u8::MAX
        } else {
            p.huddle
        };
        (!p.is_self, group)
    });
    snapshot
}

/// Overlay group of a participant: `None` for you and the people you hear,
/// otherwise the huddle they are in while the room is split.
pub fn group(snapshot: &OverlaySnapshot, person: &OverlayParticipant) -> Option<u8> {
    (snapshot.huddles.is_some() && !person.audible).then_some(person.huddle)
}

/// Groups in roster order: yours first, then each other huddle.
pub fn groups(snapshot: &OverlaySnapshot) -> Vec<Option<u8>> {
    let mut groups = vec![];
    for person in &snapshot.participants {
        let group = group(snapshot, person);
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    groups
}

/// One overlay group as drawn: who is shown and how many more are summarized.
/// A group with nobody shown is drawn as its heading with the count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterGroup {
    pub huddle: Option<u8>,
    pub shown: Vec<AccountId>,
    pub hidden: usize,
}

/// The overlay roster as drawn: every group, always labelled.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Roster {
    pub groups: Vec<RosterGroup>,
}

/// Compact geometry of other huddles, mirrored in style.css.
const GROUP_HEAD: f64 = 22.0;
const AWAY_ROW: f64 = 32.0;
const AWAY_GAP: f64 = 4.0;
const MORE: f64 = 20.0;

/// Groups as the overlay draws them. Your group is always complete (its first
/// row is the hit-tested one). Every other huddle keeps its heading, so you can
/// always tell how the room is split, and shows as many compact rows as fit in
/// the window; the rest is counted, so a big split never runs off screen.
pub fn roster(snapshot: &OverlaySnapshot) -> Roster {
    let order = groups(snapshot);
    let space_above = top_bar(snapshot.layout);
    let mut space = HEIGHT - 2.0 * PAD - space_above;
    // Every other huddle's heading is reserved up front.
    let head = GAP + GROUP_HEAD;
    space -= order.iter().filter(|h| h.is_some()).count() as f64 * head;
    let mut roster = Roster::default();
    for huddle in order {
        let members: Vec<AccountId> = snapshot
            .participants
            .iter()
            .filter(|p| group(snapshot, p) == huddle)
            .map(|p| p.account_id)
            .collect();
        if huddle.is_none() {
            // Your group is always whole within the room cap. Past it (a layout
            // that cannot happen today), your own row stays first, where hit
            // testing expects it, and the rest are counted after the rows.
            let rows = |count: usize| (count as f64 * (ROW + GAP) - GAP).max(0.0);
            let more = |shown: usize| {
                if shown < members.len() {
                    GAP + MORE
                } else {
                    0.0
                }
            };
            let mut shown = members.len();
            while shown > 1 && rows(shown) + more(shown) > space {
                shown -= 1;
            }
            space -= rows(shown) + more(shown);
            roster.groups.push(RosterGroup {
                huddle,
                hidden: members.len() - shown,
                shown: members[..shown].to_vec(),
            });
            continue;
        }
        let rows = |count: usize| count as f64 * (AWAY_GAP + AWAY_ROW);
        // A "+N more" line follows a partly shown group; a fully collapsed
        // group carries its count in the heading instead.
        let more = |shown: usize| {
            if shown > 0 && shown < members.len() {
                AWAY_GAP + MORE
            } else {
                0.0
            }
        };
        let mut shown = members.len();
        while shown > 0 && rows(shown) + more(shown) > space {
            shown -= 1;
        }
        space -= rows(shown) + more(shown);
        roster.groups.push(RosterGroup {
            huddle,
            hidden: members.len() - shown,
            shown: members[..shown].to_vec(),
        });
    }
    roster
}

/// Height taken above the roster: the positioning toolbar while unlocked (it
/// replaces the visibility button), otherwise the visibility button if shown.
fn top_bar(layout: OverlayLayout) -> f64 {
    if layout.unlocked {
        MOVE_BAR + MOVE_BAR_GAP
    } else if layout.visibility_button {
        BUTTON + GAP
    } else {
        0.0
    }
}

/// Logical overlay window size and the fixed geometry mirrored in style.css.
pub const WIDTH: f64 = 280.0;
pub const HEIGHT: f64 = 560.0;
const PAD: f64 = 6.0;
const BUTTON: f64 = 24.0;
const MOVE_BAR: f64 = 28.0;
const MOVE_BAR_GAP: f64 = 6.0;
const GAP: f64 = 10.0;
const ROW: f64 = 52.0;

/// Regions that accept mouse input while the overlay is locked; all other
/// pixels pass through to the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    VisibilityButton,
    SelfRow,
}

/// Hit test in logical window coordinates. The visibility button sits in the
/// anchored corner; your own row is the roster entry closest to that corner.
pub fn hit(layout: OverlayLayout, has_self: bool, x: f64, y: f64) -> Option<Hit> {
    let corner = layout.corner;
    // Distance from the anchored vertical edge, so one rule covers all corners.
    let from_edge = if corner.bottom() { HEIGHT - y } else { y };
    let mut start = PAD;
    if layout.visibility_button {
        let from_side = if corner.right() { WIDTH - x } else { x };
        if (PAD..PAD + BUTTON).contains(&from_side) && (start..start + BUTTON).contains(&from_edge)
        {
            return Some(Hit::VisibilityButton);
        }
        start += BUTTON + GAP;
    }
    (!layout.hidden
        && has_self
        && (PAD..WIDTH - PAD).contains(&x)
        && (start..start + ROW).contains(&from_edge))
    .then_some(Hit::SelfRow)
}

/// A display area in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}
impl Area {
    fn logical(self) -> (f64, f64) {
        (
            f64::from(self.width) / self.scale,
            f64::from(self.height) / self.scale,
        )
    }
    pub fn contains(self, x: i32, y: i32) -> bool {
        (i64::from(self.x)..i64::from(self.x) + i64::from(self.width)).contains(&i64::from(x))
            && (i64::from(self.y)..i64::from(self.y) + i64::from(self.height))
                .contains(&i64::from(y))
    }
}

/// Physical window origin for the saved corner and edge distances, kept fully
/// inside the display area.
pub fn origin(settings: &OverlaySettings, area: Area) -> (i32, i32) {
    let (width, height) = area.logical();
    let x = f64::from(settings.offset_x).min((width - WIDTH).max(0.0));
    let y = f64::from(settings.offset_y).min((height - HEIGHT).max(0.0));
    let x = if settings.corner.right() {
        width - WIDTH - x
    } else {
        x
    };
    let y = if settings.corner.bottom() {
        height - HEIGHT - y
    } else {
        y
    };
    (
        area.x + (x.max(0.0) * area.scale).round() as i32,
        area.y + (y.max(0.0) * area.scale).round() as i32,
    )
}

/// Inverse of `origin` after a drag: the window center selects the nearest
/// corner, and distances are measured from that corner's edges.
pub fn placement(window: (i32, i32), area: Area) -> (OverlayCorner, u16, u16) {
    let (width, height) = area.logical();
    let left = f64::from(window.0 - area.x) / area.scale;
    let top = f64::from(window.1 - area.y) / area.scale;
    let right = left + WIDTH / 2.0 > width / 2.0;
    let bottom = top + HEIGHT / 2.0 > height / 2.0;
    let corner = match (bottom, right) {
        (false, false) => OverlayCorner::TopLeft,
        (true, false) => OverlayCorner::BottomLeft,
        (true, true) => OverlayCorner::BottomRight,
        (false, true) => OverlayCorner::TopRight,
    };
    let x = if right { width - WIDTH - left } else { left };
    let y = if bottom { height - HEIGHT - top } else { top };
    let clamp = |value: f64| value.round().clamp(0.0, f64::from(MAX_OFFSET)) as u16;
    (corner, clamp(x), clamp(y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (VoiceStatus, AudioStatus) {
        let voice = serde_json::from_value(json!({
            "connected": true, "channel_id": "00000000-0000-0000-0000-000000000001",
            "own_slot": 0, "message": "Connected", "participants": [
                {"account_id": "00000000-0000-0000-0000-000000000002", "username": "self",
                 "slot": 0, "muted": false, "deafened": false, "can_speak": true},
                {"account_id": "00000000-0000-0000-0000-000000000003", "username": "other",
                 "slot": 1, "muted": false, "deafened": false, "can_speak": true}
            ]
        }))
        .unwrap();
        let audio = serde_json::from_value(json!({
            "running": true, "input_level": 0.1, "transmitting": true,
            "message": "", "dropped_samples": 0, "underrun_samples": 0,
            "streams": [{"id": "1", "label": "other", "volume": 0.0, "speaking": true,
                "target": {"guild_id": "00000000-0000-0000-0000-000000000004",
                    "account_id": "00000000-0000-0000-0000-000000000003", "shared_audio": false}}]
        }))
        .unwrap();
        (voice, audio)
    }

    /// Self (slot 0) in huddle `own`, then one person per entry of `others`.
    fn split_room(own: u8, others: &[u8], split: bool) -> VoiceStatus {
        let mut people = vec![json!({"account_id": "00000000-0000-0000-0000-000000000010",
            "username": "self", "slot": 0, "muted": false, "deafened": false, "can_speak": true,
            "huddle": own, "split": split})];
        for (index, huddle) in others.iter().enumerate() {
            people.push(json!({"account_id": format!("00000000-0000-0000-0000-0000000000{:02}", index + 11),
                "username": format!("p{index}"), "slot": index + 1, "muted": false, "deafened": false,
                "can_speak": true, "huddle": huddle, "split": split}));
        }
        serde_json::from_value(json!({"connected": true,
            "channel_id": "00000000-0000-0000-0000-000000000001", "own_slot": 0,
            "message": "Connected", "participants": people}))
        .unwrap()
    }

    #[test]
    fn split_rooms_group_by_huddle_with_yours_first_and_main_room_last() {
        let (_, audio) = fixture();
        // Order in the roster: main room, huddle 2, huddle 1 (yours), huddle 2.
        let voice = split_room(1, &[0, 2, 1, 2], true);
        let snapshot = snapshot(&voice, &audio);
        assert_eq!(snapshot.huddles, Some(OverlayHuddles { own: 1 }));
        let names: Vec<_> = snapshot
            .participants
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["self", "p2", "p1", "p3", "p0"]);
        let audible: Vec<_> = snapshot.participants.iter().map(|p| p.audible).collect();
        assert_eq!(audible, [true, true, false, false, false]);
        assert_eq!(groups(&snapshot), [None, Some(2), Some(0)]);
        // Your row stays first, where native hit testing expects it.
        assert!(snapshot.participants[0].is_self);
    }

    #[test]
    fn big_splits_summarize_other_huddles_instead_of_running_off_screen() {
        let (_, audio) = fixture();
        let small = snapshot(&split_room(1, &[0, 2, 1, 2], true), &audio);
        let drawn = roster(&small);
        assert!(drawn.groups.iter().all(|g| g.hidden == 0));
        assert_eq!(
            drawn.groups.iter().map(|g| g.shown.len()).sum::<usize>(),
            small.participants.len()
        );
        // A full room (eight people) split four ways always fits completely.
        let full = snapshot(&split_room(1, &[1, 2, 2, 3, 3, 0, 0], true), &audio);
        let drawn = roster(&full);
        assert_eq!(drawn.groups.len(), 4);
        assert!(drawn.groups.iter().all(|g| g.hidden == 0));
        // Layout headroom beyond the room cap: you and four others in huddle 1,
        // then four each in huddle 2, huddle 3 and the main room.
        let mut others = vec![1; 4];
        others.extend([2; 4]);
        others.extend([3; 4]);
        others.extend([0; 4]);
        let big = snapshot(&split_room(1, &others, true), &audio);
        let drawn = roster(&big);
        assert_eq!(drawn.groups[0].huddle, None);
        assert_eq!(drawn.groups[0].shown.len(), 5);
        assert!(
            big.participants[0].is_self
                && drawn.groups[0].shown[0] == big.participants[0].account_id
        );
        let total: usize = drawn.groups.iter().map(|g| g.shown.len() + g.hidden).sum();
        assert_eq!(total, big.participants.len());
        // Every huddle keeps its labelled heading; the last ones are counted.
        assert_eq!(
            drawn.groups.iter().map(|g| g.huddle).collect::<Vec<_>>(),
            [None, Some(2), Some(3), Some(0)]
        );
        assert!(drawn.groups.iter().any(|g| g.hidden > 0));
        // Everything drawn stays inside the window.
        let used = 6.0 + 5.0 * 62.0 - 10.0
            + drawn.groups[1..]
                .iter()
                .map(|g| {
                    let partial = !g.shown.is_empty() && g.hidden > 0;
                    32.0 + g.shown.len() as f64 * 36.0 + if partial { 24.0 } else { 0.0 }
                })
                .sum::<f64>();
        assert!(used <= HEIGHT - 6.0, "{used}");
    }

    #[test]
    fn every_full_room_split_fits_with_the_visibility_button_or_the_positioning_toolbar() {
        let (_, audio) = fixture();
        // You and seven others, each in the main room or huddles 1-4: every
        // possible split of a full room (your huddle's number does not matter).
        let rooms = u32::from(thiscord_shared::huddles::MAX_HUDDLES) + 1;
        for code in 0..rooms.pow(7) {
            let others: Vec<u8> = (0..7)
                .map(|i| (code / rooms.pow(i) % rooms) as u8)
                .collect();
            for unlocked in [false, true] {
                let mut snapshot = snapshot(&split_room(1, &others, true), &audio);
                snapshot.layout.visibility_button = true;
                snapshot.layout.unlocked = unlocked;
                let drawn = roster(&snapshot);
                assert!(
                    drawn.groups.iter().all(|g| g.hidden == 0),
                    "{others:?} unlocked {unlocked}: {drawn:?}"
                );
                let height = drawn_height(&drawn, snapshot.layout);
                assert!(height <= HEIGHT, "{others:?} unlocked {unlocked}: {height}");
            }
        }
    }

    /// Height of a drawn roster, mirroring style.css.
    fn drawn_height(drawn: &Roster, layout: OverlayLayout) -> f64 {
        let mut height = 2.0 * PAD + top_bar(layout);
        for (index, group) in drawn.groups.iter().enumerate() {
            let partial = !group.shown.is_empty() && group.hidden > 0;
            height += if index == 0 {
                (group.shown.len() as f64 * (ROW + GAP) - GAP).max(0.0)
                    + if partial { GAP + MORE } else { 0.0 }
            } else {
                GAP + GROUP_HEAD
                    + group.shown.len() as f64 * (AWAY_GAP + AWAY_ROW)
                    + if partial { AWAY_GAP + MORE } else { 0.0 }
            };
        }
        height
    }

    #[test]
    fn shapes_past_the_room_cap_still_fit_with_every_heading_and_your_row() {
        let (_, audio) = fixture();
        for own in 1..=12usize {
            for huddles in 0..=4usize {
                for size in 1..=4usize {
                    for (button, unlocked) in [(false, false), (true, false), (true, true)] {
                        let mut others = vec![1u8; own - 1];
                        for room in [2u8, 3, 4, 0].into_iter().take(huddles) {
                            others.extend(std::iter::repeat_n(room, size));
                        }
                        let mut snapshot = snapshot(&split_room(1, &others, true), &audio);
                        snapshot.layout.visibility_button = button;
                        snapshot.layout.unlocked = unlocked;
                        let drawn = roster(&snapshot);
                        let shape = format!(
                            "{own} + {huddles}x{size}, button {button}, unlocked {unlocked}"
                        );
                        assert_eq!(drawn.groups.len(), 1 + huddles, "{shape}");
                        assert_eq!(
                            drawn.groups[0].shown.first(),
                            Some(&snapshot.participants[0].account_id),
                            "{shape}"
                        );
                        let total: usize =
                            drawn.groups.iter().map(|g| g.shown.len() + g.hidden).sum();
                        assert_eq!(total, snapshot.participants.len(), "{shape}");
                        let height = drawn_height(&drawn, snapshot.layout);
                        assert!(height <= HEIGHT, "{shape}: {height}");
                    }
                }
            }
        }
    }

    #[test]
    fn people_you_cannot_hear_never_show_as_speaking() {
        let (_, mut audio) = fixture();
        let voice = split_room(1, &[2], true);
        let other = voice.participants[1].account_id;
        audio.streams[0].target.as_mut().unwrap().account_id = other;
        let snapshot = snapshot(&voice, &audio);
        assert!(!snapshot.participants[1].audible);
        assert!(!snapshot.participants[1].speaking);
    }

    #[test]
    fn a_planned_but_unsplit_room_is_one_group() {
        let (_, audio) = fixture();
        let snapshot = snapshot(&split_room(1, &[2, 0], false), &audio);
        assert_eq!(snapshot.huddles, None);
        assert!(snapshot.participants.iter().all(|p| p.audible));
        assert_eq!(groups(&snapshot), [None]);
        assert_eq!(
            groups(&OverlaySnapshot::default()),
            Vec::<Option<u8>>::new()
        );
    }

    #[test]
    fn soundboard_plays_light_up_their_player_in_this_call_only() {
        let (mut voice, mut audio) = fixture();
        let channel = voice.channel_id.unwrap();
        let other = voice.participants[1].account_id;
        assert!(soundboard_in_channel(&voice, Some(&audio), channel).is_empty());
        audio.soundboard = vec![other];
        assert_eq!(
            soundboard_in_channel(&voice, Some(&audio), channel),
            [other].into()
        );
        let elsewhere = "00000000-0000-0000-0000-000000000099".parse().unwrap();
        assert!(soundboard_in_channel(&voice, Some(&audio), elsewhere).is_empty());
        let row = snapshot(&voice, &audio);
        assert!(
            row.participants
                .iter()
                .any(|p| p.account_id == other && p.soundboard)
        );
        assert!(!row.participants.iter().any(|p| p.is_self && p.soundboard));
        // Deafening stops clips on this device, so nobody shows as playing.
        let slot = voice.own_slot;
        voice
            .participants
            .iter_mut()
            .find(|p| Some(p.slot) == slot)
            .unwrap()
            .deafened = true;
        assert!(soundboard_in_channel(&voice, Some(&audio), channel).is_empty());
    }

    #[test]
    fn channel_activity_is_scoped_to_the_connected_call_and_excludes_screen_audio() {
        let (mut voice, mut audio) = fixture();
        let channel = voice.channel_id.unwrap();
        assert_eq!(speaking_in_channel(&voice, Some(&audio), channel).len(), 2);
        let other = "00000000-0000-0000-0000-000000000099".parse().unwrap();
        assert!(speaking_in_channel(&voice, Some(&audio), other).is_empty());
        assert!(speaking_in_channel(&voice, None, channel).is_empty());
        audio.streams[0].target.as_mut().unwrap().shared_audio = true;
        assert_eq!(speaking_in_channel(&voice, Some(&audio), channel).len(), 1);
        voice.participants[0].muted = true;
        assert!(speaking_in_channel(&voice, Some(&audio), channel).is_empty());
        voice.connected = false;
        assert!(speaking_in_channel(&voice, Some(&audio), channel).is_empty());
    }

    #[test]
    fn only_own_row_is_interactive_even_after_roster_reordering() {
        let (mut voice, audio) = fixture();
        voice.participants.reverse();
        let view = snapshot(&voice, &audio);
        assert!(view.participants[0].is_self);
        assert!(!view.participants[1].is_self);
        assert_eq!(view.participants[0].name, "self");
        let top = OverlayLayout::default();
        assert_eq!(hit(top, true, 6.0, 6.0), Some(Hit::SelfRow));
        assert_eq!(hit(top, true, 273.9, 57.9), Some(Hit::SelfRow));
        for (x, y) in [
            (5.9, 6.0),
            (274.0, 6.0),
            (6.0, 58.0),
            (6.0, 68.0),
            (f64::NAN, 6.0),
        ] {
            assert_eq!(hit(top, true, x, y), None);
        }
        assert_eq!(hit(top, false, 6.0, 6.0), None);
        voice.own_slot = None;
        assert!(
            snapshot(&voice, &audio)
                .participants
                .iter()
                .all(|p| !p.is_self)
        );
    }

    #[test]
    fn activity_matches_identity_and_excludes_screen_audio() {
        let (voice, mut audio) = fixture();
        assert!(
            snapshot(&voice, &audio)
                .participants
                .iter()
                .all(|p| p.speaking)
        );
        audio.streams[0].target.as_mut().unwrap().shared_audio = true;
        assert!(!snapshot(&voice, &audio).participants[1].speaking);
        audio.streams[0].target.as_mut().unwrap().shared_audio = false;
        audio.streams[0].target.as_mut().unwrap().account_id = voice.participants[0].account_id;
        assert!(!snapshot(&voice, &audio).participants[1].speaking);
    }

    #[test]
    fn restrictions_and_disconnect_override_activity() {
        let (mut voice, mut audio) = fixture();
        voice.participants[0].muted = true;
        voice.participants[1].can_speak = false;
        assert!(
            snapshot(&voice, &audio)
                .participants
                .iter()
                .all(|p| !p.speaking)
        );
        voice.participants[0].muted = false;
        audio.transmitting = false;
        assert!(!snapshot(&voice, &audio).participants[0].speaking);
        audio.running = false;
        assert!(
            snapshot(&voice, &audio)
                .participants
                .iter()
                .all(|p| !p.speaking)
        );
        voice.connected = false;
        assert!(snapshot(&voice, &audio).participants.is_empty());
    }

    #[test]
    fn profile_picture_changes_and_removal_reach_the_overlay() {
        let (mut voice, audio) = fixture();
        assert!(snapshot(&voice, &audio).participants[0].avatar_id.is_none());
        let id = "00000000-0000-0000-0000-000000000005".parse().unwrap();
        voice.participants[0].avatar_id = Some(id);
        assert_eq!(snapshot(&voice, &audio).participants[0].avatar_id, Some(id));
        assert!(snapshot(&voice, &audio).participants[1].avatar_id.is_none());
        voice.participants[0].avatar_id = None;
        assert!(snapshot(&voice, &audio).participants[0].avatar_id.is_none());
    }

    #[test]
    fn hit_regions_follow_the_anchored_corner_and_visibility_button() {
        let layout = |corner, visibility_button, hidden| OverlayLayout {
            corner,
            visibility_button,
            hidden,
            unlocked: false,
        };
        let bottom_right = layout(OverlayCorner::BottomRight, false, false);
        assert_eq!(hit(bottom_right, true, 6.0, 6.0), None);
        assert_eq!(
            hit(bottom_right, true, 140.0, HEIGHT - 6.0 - 1.0),
            Some(Hit::SelfRow)
        );
        assert_eq!(hit(bottom_right, true, 140.0, HEIGHT - 58.0 - 1.0), None);

        // The button takes the corner; the roster starts after it.
        let button = layout(OverlayCorner::TopLeft, true, false);
        assert_eq!(hit(button, true, 10.0, 10.0), Some(Hit::VisibilityButton));
        assert_eq!(hit(button, true, 40.0, 10.0), None);
        assert_eq!(hit(button, true, 40.0, 40.0), Some(Hit::SelfRow));
        let right = layout(OverlayCorner::TopRight, true, false);
        assert_eq!(
            hit(right, true, WIDTH - 10.0, 10.0),
            Some(Hit::VisibilityButton)
        );
        assert_eq!(hit(right, true, 10.0, 10.0), None);
        let bottom = layout(OverlayCorner::BottomLeft, true, false);
        assert_eq!(
            hit(bottom, true, 10.0, HEIGHT - 10.0),
            Some(Hit::VisibilityButton)
        );

        // Collapsed: only the button accepts input.
        let hidden = layout(OverlayCorner::TopLeft, true, true);
        assert_eq!(hit(hidden, true, 10.0, 10.0), Some(Hit::VisibilityButton));
        assert_eq!(hit(hidden, true, 40.0, 40.0), None);
        assert_eq!(
            hit(layout(OverlayCorner::TopLeft, false, true), true, 6.0, 6.0),
            None
        );
    }

    #[test]
    fn positions_round_trip_through_every_corner_and_stay_on_screen() {
        let area = Area {
            x: -1920,
            y: 40,
            width: 3840,
            height: 2100,
            scale: 2.0,
        };
        for corner in OverlayCorner::ALL {
            let settings = OverlaySettings {
                corner,
                offset_x: 30,
                offset_y: 70,
                ..Default::default()
            };
            let window = origin(&settings, area);
            assert!(area.contains(window.0, window.1));
            assert_eq!(placement(window, area), (corner, 30, 70));
        }
        let top_left = origin(&OverlaySettings::default(), area);
        assert_eq!(top_left, (-1920 + 48, 40 + 96));
        let bottom_right = origin(
            &OverlaySettings {
                corner: OverlayCorner::BottomRight,
                offset_x: 0,
                offset_y: 0,
                ..Default::default()
            },
            area,
        );
        assert_eq!(bottom_right, (-1920 + 3840 - 560, 40 + 2100 - 1120));
        // Oversized distances clamp to the display instead of leaving it.
        let far = OverlaySettings {
            offset_x: MAX_OFFSET,
            offset_y: MAX_OFFSET,
            ..Default::default()
        };
        assert_eq!(origin(&far, area), (-1920 + 3840 - 560, 40 + 2100 - 1120));
        // Dragging past an edge stores a zero distance.
        assert_eq!(
            placement((-1920 - 50, 0), area),
            (OverlayCorner::TopLeft, 0, 0)
        );
    }
}
