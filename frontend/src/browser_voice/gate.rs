//! Voice activation on the browser's audio thread, built from standard nodes.
//!
//! The page only sets the threshold. A busy computer may keep the page from
//! running for a second; the gate still opens on the first loud sample, because
//! nothing on the page takes part in opening or closing it.
//!
//! ```text
//! voice ─┬────────────────────────────────────────────────────── level ─ out
//!        └─ sense ─ step ─ hold ladder ─ clamp ─ ramp ──► level.gain
//!                               "open" constant ──┘
//! ```
//!
//! `sense` scales the voice so the threshold meets the curve's step, which turns
//! every louder sample into 1 and the rest into 0. Each rung of the ladder adds a
//! delayed copy of its input to it, so one loud sample stays positive for
//! `ACTIVATION_HOLD_MS`; the clamp makes any positive sum 1. The ramp turns that
//! switch into a fade of a few milliseconds, so opening and closing do not click.
use super::media::set_param;
use thiscord_frontend::browser_call as rules;
use wasm_bindgen::JsCast;
use web_sys::{
    AudioContext, AudioNode, BiquadFilterNode, BiquadFilterType, ChannelCountMode,
    ConstantSourceNode, DelayNode, GainNode, WaveShaperNode,
};

pub(super) struct Gate {
    sense: GainNode,
    step: WaveShaperNode,
    ladder: Vec<(DelayNode, GainNode)>,
    clamp: WaveShaperNode,
    open: ConstantSourceNode,
    ramp: BiquadFilterNode,
    /// The gated voice; also its input.
    level: GainNode,
}
impl Gate {
    pub fn new(context: &AudioContext) -> Option<Self> {
        let sense = context.create_gain().ok()?;
        // One mono decision for every channel, like the level meters.
        sense.set_channel_count(1);
        sense.set_channel_count_mode(ChannelCountMode::Explicit);
        let step = context.create_wave_shaper().ok()?;
        step.set_curve_opt_f32_slice(Some(&mut rules::gate_step()));
        sense.connect_with_audio_node(&step).ok()?;
        let mut last: AudioNode = step.clone().into();
        let rate = f64::from(context.sample_rate());
        let mut ladder = Vec::new();
        for samples in rules::hold_delays(rate) {
            let seconds = f64::from(samples) / rate;
            let delay = context.create_delay_with_max_delay_time(seconds).ok()?;
            delay.delay_time().set_value(seconds as f32);
            let sum = context.create_gain().ok()?;
            last.connect_with_audio_node(&delay).ok()?;
            last.connect_with_audio_node(&sum).ok()?;
            delay.connect_with_audio_node(&sum).ok()?;
            last = sum.clone().into();
            ladder.push((delay, sum));
        }
        // A sample within the step's slope yields a fraction: amplify it to a full 1.
        ladder.last()?.1.gain().set_value(1_000.0);
        let clamp = context.create_wave_shaper().ok()?;
        clamp.set_curve_opt_f32_slice(Some(&mut [0.0, 0.0, 1.0]));
        last.connect_with_audio_node(&clamp).ok()?;
        let open = context.create_constant_source().ok()?;
        open.offset().set_value(1.0);
        open.connect_with_audio_node(&clamp).ok()?;
        open.start().ok()?;
        let ramp = context.create_biquad_filter().ok()?;
        ramp.set_type(BiquadFilterType::Lowpass);
        ramp.frequency().set_value(rules::GATE_RAMP_HZ);
        ramp.q().set_value(rules::GATE_RAMP_Q_DB);
        clamp.connect_with_audio_node(&ramp).ok()?;
        let level = context.create_gain().ok()?;
        level.gain().set_value(0.0);
        ramp.connect_with_audio_param(&level.gain()).ok()?;
        Some(Self {
            sense,
            step,
            ladder,
            clamp,
            open,
            ramp,
            level,
        })
    }
    /// Where the voice is measured (after boost, before the limiter).
    pub fn sense(&self) -> &AudioNode {
        &self.sense
    }
    /// Where the voice to send enters and leaves.
    pub fn level(&self) -> &AudioNode {
        &self.level
    }
    /// Opens at `threshold`; `None` keeps the gate open.
    pub fn set(&self, threshold: Option<f32>) {
        if let Some(threshold) = threshold {
            set_param(&self.sense.gain(), rules::gate_sense(threshold));
        }
        set_param(
            &self.open.offset(),
            if threshold.is_some() { 0.0 } else { 1.0 },
        );
    }
    pub fn close(&self) {
        let _ = self.open.stop();
        for node in [
            self.sense.unchecked_ref::<AudioNode>(),
            self.step.unchecked_ref(),
            self.clamp.unchecked_ref(),
            self.open.unchecked_ref(),
            self.ramp.unchecked_ref(),
            self.level.unchecked_ref(),
        ]
        .into_iter()
        .chain(
            self.ladder
                .iter()
                .flat_map(|(delay, sum)| [delay.unchecked_ref(), sum.unchecked_ref()]),
        ) {
            let _ = node.disconnect();
        }
    }
}
