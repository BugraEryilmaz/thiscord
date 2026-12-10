# Soundboard

Guild voice calls have a soundboard. The **Soundboard** button in the connected
voice dock opens a grid of the server's sounds; clicking one plays it for everyone
in the call, including you. It works in the desktop app and in the browser web
client (see [Web client](#web-client)).
The grid opens instantly with the list from the last open in the same call
channel and refreshes it in the background (a failed refresh or lost access
replaces it). The list belongs to the signed-in account, server and call
channel. Adding a sound from the dock updates it; adding or deleting one in
Server settings, a different server's call, signing out and switching accounts
discard it, and a refresh that started before such a change is ignored. Playing
is still authorized by the backend, so a cached sound never outlives lost access.

## Built-in sounds

Every server has four built-in sounds: **cricket**, **clap**, **sad horn** (the
classic "wah wah" trombone) and **ba dum tss**. They are openly licensed (CC0)
recordings from BigSoundBank and Freesound, stored unmodified in
`backend/assets/soundboard/`. That folder's README lists each file's source, author,
license and SHA-256. They are not copied from Discord or other apps. The backend
embeds the files and runs them through the upload pipeline once per process, so
longer recordings are cut to their first 5 seconds. The results are never stored
in the database. They have fixed IDs, do not count toward a server's limit and cannot be
deleted; the same Use soundboard permission governs them. The UI translates their
names.

## Managing sounds

Every server can add its own sounds. Members with **Manage server** see an **Add**
button in the header of the call's soundboard panel, and an **Add sound** button in
**Server settings > Soundboard**, where sounds can also be deleted. Both open the same
**Add a sound** dialog. Each server holds up to 24 uploaded sounds (`MAX_SOUNDS`) in
addition to the built-ins, independent of instance roles. Sounds have a 1–32
character name and an optional emoji.

The dialog decodes the picked file (up to 10 MB and 10 minutes, chosen or dropped) in
the WebView with an `AudioContext` and draws its waveform. Decoding is bounded before
it starts, because a small low-bitrate or crafted file can hold far more than
10 minutes and headers or browser estimates can be wrong. `soundboard::bound` reads,
in Rust, the format, the channel count and an upper bound on the length from the
file itself. The format is decided from the start of the file the way FFmpeg (the
decoder behind Chromium and WebView2) decides it, and a file a decoder could read
differently is refused: a WAV, FLAC or Ogg signature at offset 0, or a chain of three MPEG audio frames
(each starting where the previous one ends) right at the start or right after the
ID3v2 tags, skipped by their own sizes. Ogg must hold a single logical stream whose
first page begins it with an Opus or Vorbis identification header as its first
packet. Anything else is unknown: an ID3 tag followed by other audio (such as AAC),
a second Ogg stream (chained or multiplexed, possibly another codec), compressed
WAV codecs, a WAV with two format chunks or whose block alignment disagrees with
its sample format (decoders may read either differently), free-format MP3. The length then counts every position where a frame of
that format could start: every byte after a PCM WAV `data` header, the samples of
every MPEG audio frame header (at that frame's own rate), the block size of every
FLAC frame header with a valid CRC-8 (decoders require it), and every packet that starts on an Ogg page (an
Opus packet's own duration, at most half a long block for Vorbis). For a recognised
format it can over-count slightly (about 10% for VBR MP3) but never under-count,
including for crafted files with lying or missing length fields. Where a file's
metadata and its frames can disagree, the bound takes whichever reading is larger:
a FLAC frame header may state its own sample rate and channel layout, and decoders
differ in whether they follow it or STREAMINFO, so each FLAC frame counts at the
lower of the two rates and the channel count is the largest stated. This was
checked against FFmpeg (the decoder behind Chromium and WebView2) on a crafted
corpus with conflicting STREAMINFO rates and channels, an OpusHead channel count
over mono packets, a Vorbis header rate and the WAV cases above: every file was
either refused or bounded at or above what FFmpeg decoded. The file is
decoded only when the format is recognised and the float PCM the WebView holds while
decoding fits `MAX_DECODED_SAMPLES` (`soundboard::decodable`). A WebView decodes into a
buffer at the file's own rate and then resamples it into a second one at the
`AudioContext`'s rate (48 kHz, unless the WebView refuses that rate and picks its own),
so both count: (the file's frames at its own rate + its length × the context's rate) ×
channels, where the preflight bounds the frames too (`bound::Bound::frames`). The
budget is ten stereo minutes decoded at 48 kHz and kept at 48 kHz, about 460 MB at the
peak; a stereo 192 kHz file is therefore limited to about four minutes. Longer
recordings, high-rate ones that would exceed it, and ones with too many channels are
refused with a message. An
unknown format is not decoded: up to 1 MiB it can still be added as it is (no preview or
trimming), otherwise the dialog asks for a WAV, MP3, Ogg (Vorbis or Opus) or FLAC
file. The
decoded length is checked again afterwards. Name and emoji problems are explained
under their fields. The first five seconds are selected; clicking the waveform
starts the selection there and dragging moves it. The **Start** slider moves the
beginning and keeps the length until the end of the file, then shortens it; **End**
sets where the clip ends, between 0.3 and 5 seconds after its start (and never past
the end of the file). Both sliders work in milliseconds, and their ranges are exactly
the values the selection allows: Start from 0 to 0.3 s before the end of the file
(`Selection::start_range`), End as above (`Selection::end_range`). Assistive
technology therefore reports limits the slider can reach, even when a limit falls
between 100 ms steps. Arrow keys move by 100 ms and Page Up/Down by 1 s,
clamped to the limits; Home/End reach them exactly (`soundboard::slider_key`).
Dragging snaps to 100 ms, or to a limit within 50 ms of it (`slider_snap`), and the
value is read out with as many decimals as it needs, so a limit such as 3.27 s is
never rounded to a value the slider cannot take (`decimals`). Once a file is picked, clicks outside the
dialog no longer close it. The waveform is also a **Move clip** slider for the
keyboard: arrow keys move the whole clip by 0.1 s, Page Up/Down by 1 s, Home/End to
either end, keeping its length. **Preview clip** plays exactly what will be
uploaded (the selection mixed down to mono) locally, with a moving playhead. Only
one file is decoded at a time in the whole app, across the soundboard panel's and the
settings card's dialogs (a WebView decode cannot be cancelled and keeps running after
its dialog closes); a file picked meanwhile, in either dialog, waits, and is dropped if
it is replaced first. On **Add sound** only the
selection is uploaded, as a mono 16-bit WAV at the decoding context's rate (48 kHz,
or the device rate when the WebView cannot open a 48 kHz context), so long or large
recordings work without editing them elsewhere. A clip from a context above 48 kHz is
first brought down to 48 kHz (`soundboard::clip_rate`, averaging the samples each
output sample covers), so five seconds always fit the 1 MiB upload limit (480 KB);
the preview plays those same samples. Files the WebView cannot decode are uploaded
unchanged if they are at most 1 MiB; the backend removes their leading and trailing
silence and then keeps the first five seconds. The upload contract itself is unchanged: `SoundboardRequest::Upload` accepts
WAV, MP3, Ogg Vorbis or FLAC up to 1 MiB.

The backend decodes uploads with pure-Rust codecs (Symphonia) on a bounded blocking
worker, after authorizing the actor and applying a six-uploads-per-minute account
limit, and without holding a database connection while decoding. It downmixes to
mono, trims leading/trailing silence, resamples to 48 kHz, cuts at 5 seconds with a
10 ms fade, and normalizes loudness (about −18 dBFS RMS, peak ≤ −1 dBFS, at most
+18 dB gain). Only the normalized 16-bit PCM (≤ 480 KB) is stored in the
`guild_sounds` table, so sounds are part of normal database backups. Original files
are not kept. Writes lock the guild row, recheck Manage server and the viewed guild
revision (stale writes return 409), and enforce the count limit in the same transaction.

## Permissions

**Use soundboard** controls who can see the grid and play sounds in a voice
channel. New servers grant it to Everyone; the soundboard migration adds it to every
existing Everyone role. Remove it from Everyone, or deny it with a channel override,
to restrict it. Like Speak, it is removed when a member lacks View channel or Join
voice in that channel. Playing additionally requires Speak, not being server-muted,
timed out or deafened.

Listeners do not need Use soundboard to hear a sound: anyone currently allowed in
the voice channel (View channel + Join voice) may download the clips that are played
there. Instance administrators have no implicit access.

## Playback path

1. The UI sends `voice_soundboard_play(guild, channel, sound)` to the desktop
   process. The command is accepted only for the current negotiated guild call.
2. The desktop sends `ClientEvent::Soundboard` over the voice signaling socket.
   Servers advertise support with `Offer.soundboard`; clients opt in with
   `Answer.soundboard`. Sending the event without opting in ends the connection.
3. The SFU drops plays closer than one second apart per connection, checks the
   participant's live state, and authorizes the play against current database
   permissions (and that the sound belongs to the guild). After that check it
   confirms the connection's access epoch is unchanged before broadcasting.
4. Each opted-in, non-deafened room member with current access receives
   `ServerEvent::Soundboard { sound_id, account_id }`. Older clients never receive it.
5. The desktop downloads `GET /api/v1/soundboard/{guild}/{channel}/{sound}` with
   its session token (bounded to 480 KB, `no-store`), validates the PCM and keeps up
   to 32 clips in memory for the call. Clips are dropped when the call ends.
   A clip that arrives more than 3 seconds after its play is cached but not played.
6. The audio worker hands the clip to the output callback through a fixed-capacity
   SPSC queue. Up to four clips overlap, and a clip is accepted only while one of
   the four mixing slots is free, so it starts at the next device callback; a fifth
   simultaneous sound is dropped rather than played late. Finished clips return
   through a second queue so memory is never freed in the callback. Sounds follow the output device,
   master volume and deafen, and are included in the echo reference. They are not
   inserted into anyone's microphone stream.

## Who is playing

While someone's sound plays on this device, their row in the voice channel list gets
a cyan ring (`--color-soundboard`) and a note right after their name, and the in-game
overlay shows the same ring and note on their row. Speaking keeps its green ring, so a person
who talks over their own sound shows both. The indicator follows what this device
actually plays: plays it skips (deafened, the person at 0%, all four mixing slots
busy, or a clip arriving more than 3 seconds late) show nothing, and deafening clears
it at once.

Playback timing and the minimum display time are separate rules:

- **Playback timing.** On desktop the device callback publishes which clip each of
  its four mixing slots is playing (`clips::Playing`: one atomic tag per slot,
  stored without locks or allocation when the callback starts mixing a clip and
  cleared when it ends, when the listener deafens or when the output closes). The
  roster maps those tags to the players (`native_soundboard::Mixing`), so it follows
  the mixer itself. The browser records each play (who, its end, and how long it stays
  shown) in `soundboard::Activity` once the `AudioBuffer` source has started, on the
  context's own clock (`AudioContext.currentTime`, which stands still while the
  context is suspended or interrupted, so a clip that pauses and resumes stays lit
  exactly as long as it plays, and nobody is shown while the context is not
  running). Its end is the start plus the buffer's duration on that same clock; the
  source plays once at rate 1 and is never stopped early, so this matches the
  source's `ended` to within the millisecond rounding. It skips new clips while the context is suspended (they would play late
  or not at all), and shows nobody while deafened (it only mutes its master bus, so a clip still
  running is shown again after undeafening, until it ends). The overlay polls every
  100 ms, so its ring appears within one poll of the clip starting and clears
  within one poll of it ending or of the listener deafening.
- **Minimum display time.** The main window's voice list refreshes about every
  500 ms in a call (its status loop waits 500 ms after each status request, so
  refreshes come slightly more than 500 ms apart). A sound shorter than 0.5 s
  (`SHORT_HOLD_MS`) therefore stays listed until 0.5 s after the first refresh
  that looked once it started, so the refresh after one that came just before it
  still shows it; the hold never lasts past a second after it started. On desktop
  (`native_soundboard::Play::held`) "started" means the mixer started it: the
  callback also records the tags it started in a small ring (`clips::started`), so
  a clip discarded unplayed (the listener deafened before the next callback) is
  never held, and deafening or closing the output clears the ring at once
  (`native_soundboard::Mixing::held_short`). Every `audio_status` caller shares the
  first look, since they all write the one status the voice list draws. In the
  browser (`Activity::shown`) a deafen drops the hold (`Activity::deafen`, called
  from the call's gain update, not only from a roster refresh), so it never returns
  after undeafening, even at the very start of the audio clock; sounds that ended
  while deafened are forgotten. Longer sounds are not extended and the overlay never
  holds.

The desktop reports the voice-list players in
`AudioStatus.soundboard` and the overlay's in `OverlayParticipant.soundboard`; the
browser reads the held list from its call state. The animation respects reduced motion.

## Per-person soundboard volume

Right-click another participant in a voice channel to find a **Soundboard volume**
slider (0-200%, default 100%) below their voice volume. It sets how loud that
person's sounds play on this device only: other participants are unaffected, and
the person is not notified. At 0% the desktop ignores their plays before downloading
anything. Levels are stored per account ID in `soundboard-volumes.json` in the app
config directory (only non-default levels, at most 1000). They apply in every server,
persist across restarts and are shared by accounts using this OS profile, like
speaker volumes. Each queued clip carries its own gain, so overlapping sounds from
different people keep their own levels.

On desktop, PCM never crosses Tauri IPC or WASM. Logs record that a sound was
played, without sound names or audio. Private calls and voice test bots have no soundboard.

## Web client

The browser web client opts into `Answer.soundboard` whenever the offer advertises
it, and the voice-bar grid sends `ClientEvent::Soundboard` through browser voice
(the same permission rules; one play per second is enforced locally too, with the
desktop's "Wait a moment" message). On `ServerEvent::Soundboard` it downloads the
clip from the same `GET /api/v1/soundboard/{guild}/{channel}/{sound}` endpoint as the
desktop. The session cookie authenticates the same-origin request; no token is
readable or sent. The body is bounded to 480 KB (`Content-Length` and actual length),
validated with `decode_pcm`, converted to floats in WASM outside any audio callback
and played as a 48 kHz `AudioBuffer` through the call's WebAudio graph: per-person
level (0–200%, 0% skips the download), master output volume, deafen, limiter and the
selected output device. Built-in sounds use the same endpoint. Up to 16 decoded clips
are cached per call (about 1 MB each as floats) and dropped when the call ends;
four downloads, four waiting plays per sound, four overlapping clips and the 3-second
lateness rule match the desktop. Per-person levels are stored in this browser's
`localStorage` (`thiscord.browser-soundboard-volumes.v1`, non-default levels only,
at most 1000) and edited from the same participant context menu.

## Limits and follow-ups

- The sound limit is a fixed constant; per-instance-role allowances are not
  implemented.
- There is no rename, per-sound volume, overall soundboard volume, preview of uploaded sounds or
  way for a server to hide built-in sounds.
- Playback timing differs by each client's download latency on first use.
- `use_soundboard` is a new permission name, and older clients reject unknown
  names. Until they update, older desktops cannot load Roles/Channels & permissions,
  lose permission-based channel context-menu items (Mark as read, voice test bots)
  and cannot resolve channel reports. Voice, chat and joining are unaffected.
  Install the update on all clients.
- Physical Windows/macOS/Linux listening and UI acceptance are still required.
