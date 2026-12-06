//! "Add a sound" dialog, opened from the soundboard's + button and from Server
//! settings > Soundboard. A picked file is decoded by the WebView, shown as a
//! waveform and trimmed to at most five seconds that can be previewed; only the
//! trimmed clip is uploaded, as mono 16-bit WAV, so long or large recordings
//! work without editing them elsewhere. Files the WebView cannot decode upload
//! as they are (the backend keeps their first five seconds). Once a file is
//! picked, clicks outside the dialog no longer close it, so a trimmed selection
//! is not lost by accident; Cancel, Close and Escape still do. The backend still
//! decodes, normalizes and authorizes every upload (docs/soundboard.md).
use super::{
    Ui,
    icons::{Glyph, Icon},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use leptos::{prelude::*, wasm_bindgen::JsCast};
use std::cell::Cell;
use thiscord_frontend::soundboard::{
    Selection, clip_rate, decimals, peaks, slider_key, slider_snap, wav,
};
use thiscord_shared::{GuildId, soundboard::*};
use web_sys::{AudioBuffer, AudioBufferSourceNode, AudioContext};

thread_local! {
    /// One decode at a time across every Add dialog (the soundboard panel's and
    /// the settings card's): a WebView decode cannot be cancelled and keeps
    /// running after its dialog closes, so a file picked while one runs, in
    /// either dialog, waits for it (and is dropped if replaced meanwhile).
    static DECODING: Cell<bool> = const { Cell::new(false) };
}

/// Largest file the trimmer reads (10 MB, as the picker says); only the
/// trimmed clip is sent.
const MAX_SOURCE_BYTES: f64 = 10.0 * 1000.0 * 1000.0;
/// Longest recording the trimmer decodes. An upper bound on the length is read
/// from the file's own frames before decoding (`soundboard::bound`),
/// so even a small low-bitrate or crafted file cannot expand into more than
/// about 230 MB of float PCM (10 stereo minutes at 48 kHz); the decoded length
/// is checked again afterwards.
const MAX_SOURCE_MS: f64 = 10.0 * 60.0 * 1000.0;
const BARS: usize = 120;
const STEP_MS: u32 = 100;
const PREVIEW_FAILED: &str = "Can’t play a preview here. You can still add the sound.";

/// A picked file. Decoded audio stays a JS `AudioBuffer`; only the selected
/// part is copied into WASM when uploading.
#[derive(Clone)]
struct Picked {
    file: String,
    decoded: Option<AudioBuffer>,
    /// Original bytes for files the WebView cannot decode (at most 1 MiB).
    original: Option<std::rc::Rc<Vec<u8>>>,
    duration: u32,
    peaks: Vec<f32>,
}

/// A millisecond position as seconds in the interface language ("3.0 s",
/// "3,0 sn"), with more decimals only when needed to be exact ("7.95 s").
fn seconds(ms: u32) -> String {
    thiscord_frontend::localized_format!(
        crate::i18n::language(),
        "{} s",
        crate::i18n::number(f64::from(ms) / 1000.0, decimals(ms))
    )
}

fn file_stem(file: &str) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    stem.trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn context() -> Option<AudioContext> {
    let options = web_sys::AudioContextOptions::new();
    options.set_sample_rate(SAMPLE_RATE as f32);
    AudioContext::new_with_context_options(&options)
        .or_else(|_| AudioContext::new())
        .ok()
}

/// The selected part as the mono samples that are uploaded, and their rate.
/// Preview plays exactly these, so it sounds like the sound that is added.
fn clip(buffer: &AudioBuffer, range: Selection) -> (Vec<f32>, u32) {
    let rate = buffer.sample_rate();
    let from = (f64::from(range.start) / 1000.0 * f64::from(rate)) as u32;
    let frames = ((f64::from(range.length()) / 1000.0 * f64::from(rate)) as usize)
        .min((buffer.length().saturating_sub(from)) as usize);
    // At most 48 kHz, so the upload fits; the preview plays the same samples.
    clip_rate(mono(buffer, from, frames), rate)
}

/// Average of every channel over `frames` frames starting at `from`.
fn mono(buffer: &AudioBuffer, from: u32, frames: usize) -> Vec<f32> {
    let channels = buffer.number_of_channels().max(1);
    let mut sum = vec![0.0_f32; frames];
    let mut part = vec![0.0_f32; frames];
    for channel in 0..channels {
        if buffer
            .copy_from_channel_with_start_in_channel(&mut part, channel as i32, from)
            .is_ok()
        {
            for (total, sample) in sum.iter_mut().zip(&part) {
                *total += sample;
            }
        }
    }
    sum.iter_mut().for_each(|s| *s /= channels as f32);
    sum
}

/// Waveform bars, read one slice at a time so long files never sit in WASM whole.
fn waveform(buffer: &AudioBuffer) -> Vec<f32> {
    let length = buffer.length() as usize;
    (0..BARS)
        .map(|bar| {
            let from = length * bar / BARS;
            let to = (length * (bar + 1) / BARS).max(from);
            peaks(&mono(buffer, from as u32, to - from), 1)
                .first()
                .copied()
                .unwrap_or(0.0)
        })
        .collect()
}

async fn decode(context: &AudioContext, bytes: &[u8]) -> Option<AudioBuffer> {
    let array = js_sys::Uint8Array::from(bytes).buffer();
    let promise = context.decode_audio_data(&array).ok()?;
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .ok()?
        .dyn_into::<AudioBuffer>()
        .ok()
}

#[component]
pub(super) fn AddSound(
    ui: Ui,
    guild: GuildId,
    open: RwSignal<bool>,
    /// Called with the server's sounds after a successful upload.
    on_added: Callback<(SoundboardState, String)>,
) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let input = NodeRef::<leptos::html::Input>::new();
    let choose_button = NodeRef::<leptos::html::Button>::new();
    let change_button = NodeRef::<leptos::html::Button>::new();
    let state = RwSignal::new(None::<SoundboardState>);
    let picked = RwSignal::new_local(None::<Picked>);
    let audio = StoredValue::new_local(None::<AudioContext>);
    let preview = StoredValue::new_local(None::<AudioBufferSourceNode>);
    let selection = RwSignal::new(Selection { start: 0, end: 0 });
    let name = RwSignal::new(String::new());
    let emoji = RwSignal::new(String::new());
    let error = RwSignal::new(String::new());
    // Problems with the picked file or its preview, shown by the file picker.
    let file_error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let reading = RwSignal::new(false);
    let dragging = RwSignal::new(false);
    let over = RwSignal::new(false);
    // Preview playhead in ms within the file, while playing.
    let playhead = RwSignal::new(None::<u32>);
    let generation = StoredValue::new(0_u64);

    let stop = move || {
        if let Some(node) = preview.try_update_value(Option::take).flatten() {
            #[allow(deprecated)]
            let _ = node.stop();
        }
        playhead.set(None);
    };
    let reset = move || {
        stop();
        generation.update_value(|g| *g += 1);
        picked.set(None);
        name.set(String::new());
        emoji.set(String::new());
        error.set(String::new());
        file_error.set(String::new());
        reading.set(false);
        if let Some(context) = audio.try_update_value(Option::take).flatten() {
            let _ = context.close();
        }
        if let Some(input) = input.get_untracked() {
            input.set_value("");
        }
    };
    let refresh = move || {
        leptos::task::spawn_local(async move {
            let request = SoundboardRequest::List {
                guild_id: guild,
                channel_id: None,
            };
            let token = ui.token.get_untracked();
            match super::client::api_request::<_, SoundboardState>(
                SOUNDBOARD_PATH,
                &request,
                token.as_deref(),
            )
            .await
            {
                Ok(next) if !state.is_disposed() => state.set(Some(next)),
                Ok(_) => {}
                Err(message) if !error.is_disposed() => error.set(message),
                Err(_) => {}
            }
        });
    };
    Effect::new(move |_| {
        let Some(element) = dialog.get() else {
            return;
        };
        if open.get() {
            reset();
            state.set(None);
            refresh();
            super::dialog::open(&element);
            if let Some(button) = choose_button.get_untracked() {
                let _ = button.focus();
            }
        } else if element.open() {
            element.close();
        }
    });
    // Picking a file swaps the drop zone for the file card (and Change file
    // back again): keep keyboard focus on whichever button replaced the other.
    let keep_focus = move |button: Option<web_sys::HtmlButtonElement>| {
        let lost = document()
            .active_element()
            .is_none_or(|active| active.tag_name().eq_ignore_ascii_case("body"));
        if let Some(button) = button.filter(|_| lost && open.get_untracked()) {
            let _ = button.focus();
        }
    };
    Effect::new(move |_| keep_focus(change_button.get()));
    Effect::new(move |_| keep_focus(choose_button.get()));
    on_cleanup(move || {
        if let Some(context) = audio.try_update_value(Option::take).flatten() {
            let _ = context.close();
        }
    });

    let accept = move |file: web_sys::File| {
        stop();
        file_error.set(String::new());
        // The previous clip is gone as soon as another file is chosen, valid or
        // not, so Add sound can never upload it; any read still running is ignored.
        generation.update_value(|g| *g += 1);
        let current = generation.get_value();
        picked.set(None);
        reading.set(false);
        if file.size() == 0.0 || file.size() > MAX_SOURCE_BYTES {
            file_error.set(crate::i18n::t("Choose a sound file up to 10 MB").into());
            return;
        }
        let filename = file.name();
        let size = file.size();
        reading.set(true);
        leptos::task::spawn_local(async move {
            let bytes = match wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                Ok(buffer) => js_sys::Uint8Array::new(&buffer).to_vec(),
                Err(_) => {
                    if generation.try_get_value() == Some(current) {
                        file_error.set(
                            crate::i18n::t("Cannot read this file. Please choose it again").into(),
                        );
                        reading.set(false);
                    }
                    return;
                }
            };
            // Decode only with a known length and channel count inside the
            // budget, so the float PCM it produces is bounded before it exists.
            // Otherwise a small file is still added as it is (no trimming).
            if generation.try_get_value() != Some(current) {
                return;
            }
            let bound = thiscord_frontend::soundboard::bound(&bytes);
            if bound.is_some_and(|bound| bound.seconds * 1000.0 > MAX_SOURCE_MS) {
                reading.set(false);
                file_error.set(crate::i18n::t("This recording is longer than 10 minutes. Choose a shorter one, or shorten it first.").into());
                return;
            }
            let context = audio
                .try_with_value(Clone::clone)
                .flatten()
                .or_else(context);
            // Decoding fills a buffer at the file's own rate, then resamples it
            // to the context's rate (48 kHz unless the WebView refused it and
            // gave its own); the budget counts both.
            let rate = context
                .as_ref()
                .map_or(SAMPLE_RATE as f32, |c| c.sample_rate());
            if let Some(bound) =
                bound.filter(|bound| !thiscord_frontend::soundboard::decodable(*bound, rate))
            {
                reading.set(false);
                file_error.set(if bound.channels > 2 {
                    crate::i18n::t("This recording has too many channels to trim here. Choose a mono or stereo file.").into()
                } else {
                    crate::i18n::t("This recording is too large to trim here. Choose a shorter one, or save it at a lower sample rate.").into()
                });
                audio.set_value(context);
                return;
            }
            let bounded = bound.is_some();
            let decoded = match &context {
                Some(context) if bounded => {
                    while DECODING.with(Cell::get) {
                        gloo_timers::future::TimeoutFuture::new(50).await;
                    }
                    if generation.try_get_value() != Some(current) {
                        return;
                    }
                    DECODING.with(|d| d.set(true));
                    let decoded = decode(context, &bytes).await;
                    DECODING.with(|d| d.set(false));
                    decoded
                }
                _ => None,
            };
            if picked.is_disposed() || generation.try_get_value() != Some(current) {
                return;
            }
            audio.set_value(context);
            reading.set(false);
            let decoded = match decoded {
                Some(buffer) if buffer.duration() * 1000.0 > MAX_SOURCE_MS => {
                    file_error
                        .set(crate::i18n::t("This recording is longer than 10 minutes. Choose a shorter one, or shorten it first.").into());
                    return;
                }
                other => other,
            };
            let next = match decoded {
                Some(buffer) => {
                    let duration = (buffer.duration() * 1000.0).round() as u32;
                    Picked {
                        file: filename.clone(),
                        peaks: waveform(&buffer),
                        decoded: Some(buffer),
                        original: None,
                        duration,
                    }
                }
                None if size <= MAX_UPLOAD_BYTES as f64 => Picked {
                    file: filename.clone(),
                    decoded: None,
                    original: Some(std::rc::Rc::new(bytes)),
                    duration: 0,
                    peaks: vec![],
                },
                None => {
                    file_error.set(crate::i18n::t("This file can’t be read here. Choose a WAV, MP3, Ogg (Vorbis or Opus) or FLAC file.").into());
                    return;
                }
            };
            selection.set(Selection::initial(next.duration));
            if name.get_untracked().trim().is_empty() {
                name.set(file_stem(&filename));
            }
            picked.set(Some(next));
        });
    };
    let choose = move |event: leptos::ev::Event| {
        let target = event_target::<web_sys::HtmlInputElement>(&event);
        if let Some(file) = target.files().and_then(|files| files.get(0)) {
            accept(file);
        }
    };
    let duration = move || picked.with(|p| p.as_ref().map_or(0, |p| p.duration));
    let trimmable = move || picked.with(|p| p.as_ref().is_some_and(|p| p.decoded.is_some()));
    let full = move || {
        state.with(|s| {
            s.as_ref()
                .is_some_and(|s| s.sounds.iter().filter(|s| !s.builtin).count() >= s.limit as usize)
        })
    };
    let unnamed = move || picked.with(Option::is_some) && name.with(|n| n.trim().is_empty());
    let bad_emoji = move || emoji.with(|e| !e.trim().is_empty() && !valid_emoji(e.trim()));
    let ready = move || {
        let emoji = emoji.get();
        picked.with(Option::is_some)
            && state.with(Option::is_some)
            && valid_name(name.get().trim())
            && (emoji.trim().is_empty() || valid_emoji(emoji.trim()))
            && !full()
            && !busy.get()
    };

    let play = move || {
        if preview.with_value(Option::is_some) {
            stop();
            return;
        }
        let (Some(buffer), Some(context)) = (
            picked.with_untracked(|p| p.as_ref().and_then(|p| p.decoded.clone())),
            audio.with_value(Clone::clone),
        ) else {
            return;
        };
        file_error.set(String::new());
        let range = selection.get_untracked();
        let _ = context.resume();
        // The same mono clip that Add sound uploads, not the original channels.
        let (samples, rate) = clip(&buffer, range);
        let Some(mono) = context
            .create_buffer(1, samples.len().max(1) as u32, rate as f32)
            .ok()
            .filter(|mono| mono.copy_to_channel(&samples, 0).is_ok())
        else {
            file_error.set(PREVIEW_FAILED.into());
            return;
        };
        let Ok(node) = context.create_buffer_source() else {
            file_error.set(PREVIEW_FAILED.into());
            return;
        };
        node.set_buffer(Some(&mono));
        if node
            .connect_with_audio_node(&context.destination())
            .is_err()
        {
            file_error.set(PREVIEW_FAILED.into());
            return;
        }
        let begin = context.current_time();
        let length_s = mono.duration();
        if node.start().is_err() {
            file_error.set(PREVIEW_FAILED.into());
            return;
        }
        preview.set_value(Some(node.clone()));
        playhead.set(Some(range.start));
        leptos::task::spawn_local(async move {
            let mut ticks = 0u32;
            loop {
                gloo_timers::future::TimeoutFuture::new(40).await;
                ticks += 1;
                let still = preview
                    .try_with_value(|p| p.as_ref().is_some_and(|p| p == &node))
                    .unwrap_or(false);
                let elapsed = context.current_time() - begin;
                if !still {
                    return;
                }
                // A context the browser keeps suspended (autoplay policy, no
                // output device) never advances: say so instead of a frozen playhead.
                if ticks >= 25
                    && elapsed <= 0.0
                    && context.state() != web_sys::AudioContextState::Running
                {
                    #[allow(deprecated)]
                    let _ = node.stop();
                    preview.set_value(None);
                    playhead.set(None);
                    let _ = file_error.try_set(PREVIEW_FAILED.into());
                    return;
                }
                if elapsed >= length_s {
                    preview.set_value(None);
                    playhead.set(None);
                    return;
                }
                playhead.set(Some(range.start + (elapsed * 1000.0) as u32));
            }
        });
    };

    // Waveform: click to start the clip there, or drag the highlighted clip.
    let grab = StoredValue::new(None::<i64>);
    let at = move |event: &web_sys::PointerEvent| -> Option<u32> {
        let target = event
            .current_target()?
            .dyn_into::<web_sys::Element>()
            .ok()?;
        let rect = target.get_bounding_client_rect();
        let fraction = ((f64::from(event.client_x()) - rect.left()) / rect.width()).clamp(0.0, 1.0);
        Some((fraction * f64::from(duration())).round() as u32)
    };
    let drag_to = move |ms: u32| {
        let offset = grab.get_value().unwrap_or(0);
        let start = (i64::from(ms) - offset).max(0) as u32;
        let start = start / STEP_MS * STEP_MS;
        selection.update(|s| *s = s.starting_at(start, duration()));
    };
    // Keyboard equivalent of dragging: arrows move the whole clip by 0.1 s,
    // Page Up/Down by 1 s, Home/End to either end, keeping its length.
    let move_key = move |event: leptos::ev::KeyboardEvent| {
        let current = selection.get_untracked();
        let last = duration().saturating_sub(current.length());
        let start = match event.key().as_str() {
            "ArrowLeft" | "ArrowDown" => current.start.saturating_sub(STEP_MS),
            "ArrowRight" | "ArrowUp" => current.start + STEP_MS,
            "PageDown" => current.start.saturating_sub(1000),
            "PageUp" => current.start + 1000,
            "Home" => 0,
            "End" => last,
            _ => return,
        };
        event.prevent_default();
        stop();
        selection.update(|s| *s = s.starting_at(start.min(last), duration()));
    };
    let pointer_down = move |event: web_sys::PointerEvent| {
        if !trimmable() || event.button() != 0 {
            return;
        }
        let Some(ms) = at(&event) else { return };
        stop();
        let current = selection.get_untracked();
        let offset = if (current.start..current.end).contains(&ms) {
            i64::from(ms - current.start)
        } else {
            0
        };
        grab.set_value(Some(offset));
        dragging.set(true);
        if let Some(target) = event
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(event.pointer_id());
        }
        drag_to(ms);
    };
    let pointer_move = move |event: web_sys::PointerEvent| {
        if grab.get_value().is_some()
            && let Some(ms) = at(&event)
        {
            drag_to(ms);
        }
    };
    let pointer_up = move |_| {
        grab.set_value(None);
        dragging.set(false);
    };

    let submit = move || {
        if !ready() {
            return;
        }
        let Some(current) = state.get_untracked() else {
            return;
        };
        let Some(file) = picked.get_untracked() else {
            return;
        };
        let range = selection.get_untracked();
        let bytes = match (&file.decoded, &file.original) {
            (Some(buffer), _) => {
                let (samples, rate) = clip(buffer, range);
                wav(&samples, rate)
            }
            (None, Some(original)) => original.as_ref().clone(),
            (None, None) => return,
        };
        let sound_name = name.get_untracked().trim().to_owned();
        let emoji_text = emoji.get_untracked().trim().to_owned();
        stop();
        busy.set(true);
        error.set(String::new());
        let request = SoundboardRequest::Upload {
            guild_id: guild,
            revision: current.revision,
            name: sound_name.clone(),
            emoji: (!emoji_text.is_empty()).then_some(emoji_text),
            audio_base64: STANDARD.encode(bytes),
        };
        let session = ui.token.get_untracked();
        leptos::task::spawn_local(async move {
            let result = super::client::api_request::<_, SoundboardState>(
                SOUNDBOARD_PATH,
                &request,
                session.as_deref(),
            )
            .await;
            if busy.is_disposed() {
                return;
            }
            busy.set(false);
            match result {
                Ok(next) => {
                    open.set(false);
                    on_added.run((next, sound_name));
                }
                Err(message) => {
                    error.set(message);
                    // A stale revision or concurrent change needs a fresh snapshot.
                    refresh();
                }
            }
        });
    };

    let fraction = move |ms: u32| {
        let total = duration().max(1);
        f64::from(ms) / f64::from(total) * BARS as f64
    };
    view! {
        <dialog node_ref=dialog class="context-dialog sound-add" aria-labelledby="sound-add-title" aria-busy=move || busy.get().to_string()
            on:click=move |e| super::dialog::dismiss_outside(e, dialog, busy.get_untracked() || dragging.get_untracked() || picked.with_untracked(Option::is_some))
            on:cancel=move |e: web_sys::Event| if busy.get_untracked() { e.prevent_default(); }
            on:keydown=move |e: leptos::ev::KeyboardEvent| {
                // Escape belongs to this dialog, not to the soundboard popover behind it.
                if e.key() == "Escape" { e.stop_propagation(); }
                if e.key() == "Tab" { super::dialog::wrap_tab(&e); }
            }
            on:close=move |_| { reset(); open.set(false); }>
            <div class="sound-add-head">
                <h2 id="sound-add-title" class="text-xl font-semibold">{move || crate::i18n::t("Add a sound")}</h2>
                <button type="button" class="icon-button" aria-label=move || crate::i18n::t("Close") disabled=move || busy.get() on:click=move |_| open.set(false)><Icon kind=Glyph::Close/></button>
            </div>
            <p class="settings-hint">{move || state.get().map(|s| thiscord_frontend::localized_format!(crate::i18n::language(), "Pick a recording, choose up to 5 seconds of it, and everyone in the server can play it. {count} of {limit} custom sounds used.", count = s.sounds.iter().filter(|s| !s.builtin).count(), limit = s.limit)).unwrap_or_else(|| crate::i18n::t("Pick a recording, choose up to 5 seconds of it, and everyone in the server can play it.").to_owned())}</p>
            <p class="sr-only" role="status">{move || if reading.get() { crate::i18n::t("Reading the file…") } else { "" }}</p>
            <input node_ref=input type="file" class="sr-only" tabindex="-1" aria-hidden="true" accept="audio/*,.wav,.mp3,.ogg,.oga,.flac" on:change=choose/>
            <Show when=move || picked.with(Option::is_none) fallback=move || view! {
                <div class="sound-add-file">
                    <span class="sound-add-file-icon" aria-hidden="true"><Icon kind=Glyph::Soundboard/></span>
                    <div class="min-w-0 flex-1">
                        <strong class="block truncate">{move || picked.with(|p| p.as_ref().map(|p| p.file.clone()).unwrap_or_default())}</strong>
                        <span class="settings-hint">{move || if trimmable() { thiscord_frontend::localized_format!(crate::i18n::language(), "{} long", seconds(duration())) } else { crate::i18n::t("Preview and trimming aren’t available for this file. Its first 5 seconds will be used.").to_owned() }}</span>
                    </div>
                    <button node_ref=change_button type="button" class="settings-secondary" aria-describedby=move || file_error.with(|e| !e.is_empty()).then_some("sound-add-file-error") disabled=move || busy.get() on:click=move |_| if let Some(input) = input.get_untracked() { input.click(); }>{move || crate::i18n::t("Change file")}</button>
                </div>
            }>
                <button node_ref=choose_button type="button" class="sound-drop" class:over=move || over.get() aria-busy=move || reading.get().to_string()
                    aria-describedby=move || file_error.with(|e| !e.is_empty()).then_some("sound-add-file-error")
                    on:click=move |_| if let Some(input) = input.get_untracked() { input.click(); }
                    on:dragover=move |e: web_sys::DragEvent| { e.prevent_default(); over.set(true); }
                    on:dragleave=move |_| over.set(false)
                    on:drop=move |e: web_sys::DragEvent| {
                        e.prevent_default();
                        over.set(false);
                        if let Some(file) = e.data_transfer().and_then(|d| d.files()).and_then(|f| f.get(0)) { accept(file); }
                    }>
                    <span class="sound-drop-icon" aria-hidden="true"><Icon kind=Glyph::Plus/></span>
                    // The name stays the same while reading; the status region
                    // above announces "Reading the file…" once.
                    <strong aria-hidden="true">{move || if reading.get() { crate::i18n::t("Reading the file…") } else { crate::i18n::t("Choose an audio file") }}</strong>
                    <span class="sr-only">{move || crate::i18n::t("Choose an audio file")}</span>
                    <span>{move || crate::i18n::t("or drop it here · WAV, MP3, Ogg (Vorbis or Opus) or FLAC, up to 10 MB")}</span>
                </button>
            </Show>
            // File and preview problems sit by the picker that caused them.
            <p id="sound-add-file-error" class="sound-add-error" role="alert">{move || crate::i18n::message(file_error.get())}</p>
            <Show when=trimmable>
                <div class="sound-trim">
                    <div class="sound-trim-head">
                        <span class="sound-trim-title">{move || crate::i18n::t("Choose the part to play")}</span>
                        <span class="sound-trim-range">{move || { let s = selection.get(); thiscord_frontend::localized_format!(crate::i18n::language(), "{start} – {end} · {length}", start = seconds(s.start), end = seconds(s.end), length = seconds(s.length())) }}</span>
                    </div>
                    <svg class="sound-wave" class:dragging=move || dragging.get() viewBox=format!("0 0 {BARS} 100") preserveAspectRatio="none"
                        tabindex="0" role="slider" aria-label=move || crate::i18n::t("Move clip") aria-orientation="horizontal"
                        aria-valuemin="0" aria-valuemax=move || duration().saturating_sub(selection.get().length()).to_string() aria-valuenow=move || selection.get().start.to_string()
                        aria-valuetext=move || { let s = selection.get(); thiscord_frontend::localized_format!(crate::i18n::language(), "{start} – {end} · {length}", start = seconds(s.start), end = seconds(s.end), length = seconds(s.length())) }
                        on:keydown=move_key on:pointerdown=pointer_down on:pointermove=pointer_move on:pointerup=pointer_up on:pointercancel=pointer_up>
                        <rect class="sound-wave-window" y="0" height="100" x=move || fraction(selection.get().start).to_string() width=move || (fraction(selection.get().end) - fraction(selection.get().start)).max(0.4).to_string()/>
                        {move || {
                            let s = selection.get();
                            let total = duration().max(1);
                            picked.with(|p| p.as_ref().map(|p| p.peaks.clone()).unwrap_or_default()).into_iter().enumerate().map(|(bar, peak)| {
                                let middle = ((bar as f64 + 0.5) / BARS as f64 * f64::from(total)) as u32;
                                let inside = (s.start..s.end).contains(&middle);
                                let height = (f64::from(peak) * 92.0).max(2.0);
                                view! { <rect class=if inside { "sound-wave-bar inside" } else { "sound-wave-bar" } x=(bar as f64 + 0.15).to_string() width="0.7" y=(50.0 - height / 2.0).to_string() height=height.to_string() rx="0.3"/> }
                            }).collect_view()
                        }}
                        <Show when=move || playhead.get().is_some()>
                            <rect class="sound-wave-playhead" y="0" height="100" width="0.5" x=move || fraction(playhead.get().unwrap_or(0)).to_string()/>
                        </Show>
                    </svg>
                    <div class="sound-trim-scale" aria-hidden="true"><span>{move || seconds(0)}</span><span>{move || seconds(duration())}</span></div>
                    <div class="sound-trim-sliders">
                        <label class="sound-slider"><span>{move || crate::i18n::t("Start")}</span>
                            // Any millisecond, so limits between 100 ms steps are reachable;
                            // the keys still step 100 ms (`slider_key`).
                            // Its range is where a clip can start: up to 0.3 s before the end.
                            <input type="range" min="0" max=move || Selection::start_range(duration()).1.to_string() step="1"
                                prop:value=move || selection.get().start.to_string() aria-valuetext=move || seconds(selection.get().start)
                                on:keydown=move |e: leptos::ev::KeyboardEvent| {
                                    let s = selection.get_untracked();
                                    let (min, max) = Selection::start_range(duration());
                                    if let Some(value) = slider_key(&e.key(), s.start, min, max) {
                                        e.prevent_default(); stop(); selection.update(|s| *s = s.beginning_at(value, duration()));
                                    }
                                }
                                on:input=move |e| { stop(); let (min, max) = Selection::start_range(duration()); let value = slider_snap(event_target_value(&e).parse().unwrap_or(0), min, max); selection.update(|s| *s = s.beginning_at(value, duration())); }/>
                            <output aria-hidden="true">{move || seconds(selection.get().start)}</output></label>
                        <label class="sound-slider"><span>{move || crate::i18n::t("End")}</span>
                            // Only the ends the selection allows (0.3–5 s after Start).
                            <input type="range" min=move || selection.get().end_range(duration()).0.to_string() max=move || selection.get().end_range(duration()).1.to_string() step="1"
                                prop:value=move || selection.get().end.to_string() aria-valuetext=move || seconds(selection.get().end)
                                on:keydown=move |e: leptos::ev::KeyboardEvent| {
                                    let s = selection.get_untracked();
                                    let (min, max) = s.end_range(duration());
                                    if let Some(value) = slider_key(&e.key(), s.end, min, max) {
                                        e.prevent_default(); stop(); selection.update(|s| *s = s.ending_at(value, duration()));
                                    }
                                }
                                on:input=move |e| { stop(); let (min, max) = selection.get_untracked().end_range(duration()); let value = slider_snap(event_target_value(&e).parse().unwrap_or(0), min, max); selection.update(|s| *s = s.ending_at(value, duration())); }/>
                            <output aria-hidden="true">{move || seconds(selection.get().end)}</output></label>
                    </div>
                    <div class="sound-trim-actions">
                        <button type="button" class="settings-secondary sound-preview" aria-pressed=move || playhead.get().is_some().to_string() disabled=move || busy.get() on:click=move |_| play()>
                            {move || if playhead.get().is_some() { view! { <Icon kind=Glyph::Stop/> } } else { view! { <Icon kind=Glyph::Play/> } }}
                            <span>{move || if playhead.get().is_some() { crate::i18n::t("Stop preview") } else { crate::i18n::t("Preview clip") }}</span>
                        </button>
                        <span class="settings-hint">{move || crate::i18n::t("Click the waveform to start the clip there, or drag the highlighted part (or use the arrow keys). Clips are at most 5 seconds.")}</span>
                    </div>
                </div>
            </Show>
            <form class="sound-add-fields" on:submit=move |e: leptos::ev::SubmitEvent| { e.prevent_default(); submit(); }>
                // Each field says why Add sound is unavailable, tied to its input.
                <label class="settings-field"><span>{move || crate::i18n::t("Name")}</span>
                    <input class="field-input" type="text" maxlength=MAX_NAME_CHARS.to_string() prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e)) disabled=move || busy.get()
                        aria-invalid=move || unnamed().to_string() aria-describedby=move || unnamed().then_some("sound-add-name-hint")/>
                    <Show when=unnamed><span id="sound-add-name-hint" class="sound-add-field-error">{move || crate::i18n::t("Give the sound a name")}</span></Show></label>
                <label class="settings-field sound-add-emoji"><span>{move || crate::i18n::t("Emoji (optional)")}</span>
                    <input class="field-input" type="text" maxlength="8" placeholder=move || crate::i18n::t("e.g. 🔔") prop:value=move || emoji.get() on:input=move |e| emoji.set(event_target_value(&e)) disabled=move || busy.get()
                        aria-invalid=move || bad_emoji().to_string() aria-describedby=move || bad_emoji().then_some("sound-add-emoji-hint")/>
                    <Show when=bad_emoji><span id="sound-add-emoji-hint" class="sound-add-field-error">{move || crate::i18n::t("Use one emoji, not letters or numbers")}</span></Show></label>
                <p class="sound-add-error" role="alert">{move || {
                    if full() { crate::i18n::t("This server has used all its custom sound slots. Delete one in Server settings → Soundboard first.").to_owned() } else { crate::i18n::message(error.get()) }
                }}</p>
                <div class="settings-actions">
                    <button type="button" class="settings-secondary" disabled=move || busy.get() on:click=move |_| open.set(false)>{move || crate::i18n::t("Cancel")}</button>
                    <button type="submit" class="settings-primary" disabled=move || !ready()>{move || if busy.get() { crate::i18n::t("Adding…") } else { crate::i18n::t("Add sound") }}</button>
                </div>
            </form>
        </dialog>
    }
}
