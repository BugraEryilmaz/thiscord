//! Native worker-only Opus policy. See docs/audio.md for the fixed FEC budget.
use super::{
    jitter::Playout,
    mixer::{FRAME, RATE},
};

#[cfg(test)]
#[path = "fec_tests.rs"]
mod tests;

pub(super) fn microphone_encoder() -> Result<opus::Encoder, opus::Error> {
    let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)?;
    encoder.set_bitrate(opus::Bitrate::Bits(32_000))?;
    encoder.set_inband_fec(true)?;
    encoder.set_packet_loss_perc(5)?;
    Ok(encoder)
}

/// Successful FEC calls can contain PLC: libopus does not report which was used.
/// These counters intentionally never claim a verified recovery count.
#[derive(Default, serde::Serialize)]
pub(super) struct DecodeStats {
    #[serde(skip)]
    pub reset_failed: bool,
    pub normal_frames: u64,
    pub fec_attempts: u64,
    pub fec_output_frames: u64,
    pub plc_frames: u64,
    pub decode_errors: u64,
    pub silence_frames: u64,
    pub dred_attempts: u64,
    pub dred_output_frames: u64,
}

/// Failures poison this stream until a successful reset. No old neural state
/// can feed a later PLC call after a failed boundary/error reinitialization.
pub(super) fn reset(decoder: &mut opus::Decoder, stats: &mut DecodeStats) -> bool {
    let result = decoder.get_complexity().and_then(|complexity| {
        if complexity >= 5 {
            decoder.reset_full_state()
        } else {
            decoder.reset_state()
        }
    });
    stats.reset_failed = result.is_err();
    !stats.reset_failed
}

/// Whether a packet holds a copy of the sound before it.
pub(super) fn carries_fec(packet: &[u8]) -> bool {
    opus::packet::has_lbrr(packet).unwrap_or(false)
}

/// Whether `decode` had nothing received to make this sound from: Opus fills in
/// for redundancy a packet does not carry. `dred` is what it counted before.
pub(super) fn guessed(decision: &Playout, stats: &DecodeStats, dred: u64) -> bool {
    match decision {
        Playout::Packet(_) => false,
        Playout::Conceal(_) => true,
        Playout::Fec(packet) => !carries_fec(packet),
        Playout::Dred(packet, offset) => {
            stats.dred_output_frames == dred && (*offset != FRAME as u32 || !carries_fec(packet))
        }
    }
}

/// Returns true only for a successfully decoded normal packet (activity input).
/// Full intervals produce FRAME samples, including failures; fractional gaps
/// produce silence without advancing the Opus state by an invented full frame.
pub(super) fn decode(
    decoder: &mut opus::Decoder,
    decision: &Playout,
    pcm: &mut [f32; FRAME],
    stats: &mut DecodeStats,
) -> bool {
    if stats.reset_failed {
        pcm.fill(0.0);
        return false;
    }
    let (packet, fec) = match decision {
        Playout::Dred(packet, offset) => {
            if super::dred::decode(decoder, packet, *offset, pcm, stats) {
                return false; // Synthesized recovery never refreshes activity.
            }
            if stats.reset_failed {
                pcm.fill(0.0);
                return false;
            }
            // Older/no-DRED peers: ordinary adjacent FEC or PLC, safely.
            if *offset == FRAME as u32 {
                return decode(decoder, &Playout::Fec(packet.clone()), pcm, stats);
            }
            return decode(decoder, &Playout::Conceal(FRAME), pcm, stats);
        }
        Playout::Packet(packet) => (packet.as_ref(), false),
        Playout::Fec(packet) => {
            stats.fec_attempts += 1;
            (packet.as_ref(), true)
        }
        Playout::Conceal(FRAME) => (&[][..], false),
        Playout::Conceal(_) => {
            pcm.fill(0.0);
            return false;
        }
    };
    if !matches!(decision, Playout::Conceal(_)) {
        // Reject malformed/variable-duration packets before changing decoder state.
        // Our transport emits one 20 ms frame; FEC/PLC must use that exact duration.
        if !packet.is_empty() && decoder.get_nb_samples(packet).is_ok_and(|n| n == FRAME) {
            if decoder
                .decode_float(packet, pcm, fec)
                .is_ok_and(|n| n == FRAME)
                && pcm.iter().all(|s| s.is_finite())
            {
                if fec {
                    stats.fec_output_frames += 1;
                } else {
                    stats.normal_frames += 1;
                }
                return !fec;
            }
            // A failed decode may have touched state. Do not reuse partial output.
            if !reset(decoder, stats) {
                stats.decode_errors += 1;
                pcm.fill(0.0);
                return false;
            }
        }
        stats.decode_errors += 1;
    }
    if decoder
        .decode_float(&[], pcm, false)
        .is_ok_and(|n| n == FRAME)
        && pcm.iter().all(|s| s.is_finite())
    {
        stats.plc_frames += 1;
    } else {
        stats.decode_errors += 1;
        stats.silence_frames += 1;
        reset(decoder, stats);
        pcm.fill(0.0);
    }
    false
}
