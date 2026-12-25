//! Keeps a call in the browser live. After an interrupted connection the
//! browser plays what waited on the way, slightly faster than it was spoken,
//! and then often stays late: its buffer gives up a delay it needed once only
//! over minutes. Nothing shortens such a buffer, but negotiating another source
//! for its stream and then the first one again replaces it.

/// A buffer this deep is heard as a delay.
const DEEP_MS: f64 = 250.0;
/// Packets arriving this evenly do not need a deep one.
const EVEN_MS: f64 = 40.0;
/// More sound made up than this: the interruption is not over.
const MADE_UP: f64 = 0.1;
/// How long a buffer stays deep before it is replaced: two reports in a row.
const DEEP_FOR_MS: f64 = 900.0;
/// The end of an interruption may fill it once more, and some connections do
/// so all the time: replace it ever more rarely there.
const PAUSES_MS: [f64; 4] = [4_000.0, 15_000.0, 60_000.0, 300_000.0];

/// Running totals of one received audio stream, from `getStats`.
#[derive(Debug, Clone, PartialEq)]
pub struct Buffer {
    pub mid: String,
    /// `jitterBufferDelay`, in seconds, summed over the samples played.
    pub delay: f64,
    /// Likewise what the page asks for beyond the network's needs, to keep sound
    /// and picture together: `jitterBufferTargetDelay - jitterBufferMinimumDelay`
    /// (0 where the browser does not report them).
    pub wanted: f64,
    /// `jitterBufferEmittedCount`.
    pub samples: f64,
    /// `concealedSamples`: played without having been received.
    pub made_up: f64,
    /// Current unevenness of arrivals, in seconds.
    pub jitter: f64,
}

#[derive(Debug, Default)]
pub struct Lag {
    streams: Vec<(Buffer, Option<f64>)>,
    replaced: usize,
    quiet_until: f64,
}

impl Lag {
    /// The streams whose buffers should be replaced now.
    pub fn observe(&mut self, buffers: Vec<Buffer>, now: f64) -> Vec<String> {
        let previous = std::mem::take(&mut self.streams);
        self.streams = buffers
            .into_iter()
            .map(|buffer| {
                let since = previous
                    .iter()
                    .find(|(last, _)| last.mid == buffer.mid)
                    .filter(|(last, _)| deep(last, &buffer))
                    .map(|(_, since)| since.unwrap_or(now));
                (buffer, since)
            })
            .collect();
        let due = |since: &Option<f64>| since.is_some_and(|since| now - since >= DEEP_FOR_MS);
        if now < self.quiet_until || !self.streams.iter().any(|(_, since)| due(since)) {
            return Vec::new();
        }
        if now > self.quiet_until + PAUSES_MS[PAUSES_MS.len() - 1] {
            self.replaced = 0;
        }
        self.quiet_until = now + PAUSES_MS[self.replaced.min(PAUSES_MS.len() - 1)];
        self.replaced += 1;
        // Whatever is late already goes along, so one negotiation is enough.
        self.streams
            .iter_mut()
            .filter_map(|(buffer, since)| since.take().map(|_| buffer.mid.clone()))
            .collect()
    }
}

fn deep(last: &Buffer, buffer: &Buffer) -> bool {
    let samples = buffer.samples - last.samples;
    if samples <= 0.0
        || buffer.jitter * 1_000.0 > EVEN_MS
        || buffer.made_up - last.made_up > MADE_UP * samples
    {
        return false;
    }
    let delay = (buffer.delay - last.delay) - (buffer.wanted - last.wanted);
    delay * 1_000.0 / samples >= DEEP_MS
}

/// The offer with other source numbers for these audio streams, or `None` if it
/// names none. A browser drops the buffer of a source that is gone, and connects
/// the track's listeners to a source it has not seen. Taking the stream out and
/// back in under its own number does the first only: Chrome's audio graph would
/// hear nothing from then on.
pub fn with_other_sources(offer: &str, mids: &[String]) -> Option<String> {
    let newline = if offer.contains("\r\n") { "\r\n" } else { "\n" };
    let lines = offer.split(newline).collect::<Vec<_>>();
    let mut chosen = false;
    let mut changed = false;
    let other = |line: &str| {
        let (source, rest) = line.strip_prefix("a=ssrc:")?.split_once(' ')?;
        // Far from every number the server uses.
        let source = source.parse::<u32>().ok()? ^ 0x4000_0000;
        Some(format!("a=ssrc:{source} {rest}"))
    };
    let mut result = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with("m=") {
            chosen = line.starts_with("m=audio ")
                && lines[index + 1..]
                    .iter()
                    .take_while(|line| !line.starts_with("m="))
                    .find_map(|line| line.strip_prefix("a=mid:"))
                    .is_some_and(|mid| mids.iter().any(|wanted| wanted == mid));
        }
        let other = if chosen { other(line) } else { None };
        changed |= other.is_some();
        result.push(other.unwrap_or_else(|| (*line).to_owned()));
    }
    changed.then(|| result.join(newline))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One report a second of a stream whose buffer is `depth` ms deep.
    struct Stream(Buffer);
    impl Stream {
        fn new(mid: &str) -> Self {
            Self(Buffer {
                mid: mid.into(),
                delay: 0.0,
                wanted: 0.0,
                samples: 0.0,
                made_up: 0.0,
                jitter: 0.004,
            })
        }
        fn report(&mut self, depth: f64, wanted: f64) -> Buffer {
            self.0.samples += 48_000.0;
            self.0.delay += depth / 1_000.0 * 48_000.0;
            self.0.wanted += wanted / 1_000.0 * 48_000.0;
            self.0.clone()
        }
    }

    #[test]
    fn a_buffer_left_deep_by_an_interruption_is_replaced_once() {
        let (mut lag, mut late, mut live) = (Lag::default(), Stream::new("1"), Stream::new("2"));
        let mut replaced = Vec::new();
        for second in 0..60 {
            let depth = if (10..14).contains(&second) {
                1_400.0
            } else {
                30.0
            };
            if second < 10 && second > 5 {
                late.0.made_up += 24_000.0; // Still interrupted.
            }
            let due = lag.observe(
                vec![late.report(depth, 0.0), live.report(30.0, 0.0)],
                f64::from(second) * 1_000.0,
            );
            if !due.is_empty() {
                assert_eq!(due, ["1"]);
                replaced.push(second);
            }
        }
        assert_eq!(replaced, [11]);
    }

    #[test]
    fn a_buffer_that_is_needed_stays() {
        let mut lag = Lag::default();
        // An uneven connection, a picture to keep up with, and one that breaks up.
        let (mut uneven, mut picture, mut broken) =
            (Stream::new("0"), Stream::new("8"), Stream::new("9"));
        uneven.0.jitter = 0.08;
        for second in 0..60 {
            broken.0.made_up += 9_600.0;
            let buffers = vec![
                uneven.report(400.0, 0.0),
                picture.report(500.0, 460.0),
                broken.report(400.0, 0.0),
            ];
            assert!(lag.observe(buffers, f64::from(second) * 1_000.0).is_empty());
        }
    }

    #[test]
    fn a_connection_that_keeps_needing_it_is_disturbed_ever_more_rarely() {
        let (mut lag, mut stream) = (Lag::default(), Stream::new("3"));
        let replaced = (0..900)
            .filter(|second| {
                let buffers = vec![stream.report(600.0, 0.0)];
                !lag.observe(buffers, f64::from(*second) * 1_000.0)
                    .is_empty()
            })
            .collect::<Vec<_>>();
        assert_eq!(replaced, [2, 6, 21, 81, 381, 681]);
        // Restarted counters are a new stream, not a late one.
        stream = Stream::new("3");
        assert!(lag.observe(vec![stream.report(900.0, 0.0)], 2e6).is_empty());
    }

    #[test]
    fn only_the_named_audio_streams_get_another_source() {
        let offer = "v=0\r\na=group:BUNDLE 0 1 8\r\nm=audio 9 X 111\r\na=mid:0\r\na=sendrecv\r\na=ssrc:10000 cname:x\r\na=ssrc:10000 msid:a b\r\nm=audio 9 X 111\r\na=mid:1\r\na=ssrc:10001 cname:y\r\nm=video 9 X 102\r\na=mid:8\r\na=ssrc:10008 cname:z\r\n";
        let changed = with_other_sources(offer, &["0".into(), "8".into()]).unwrap();
        assert_eq!(changed, offer.replace("ssrc:10000", "ssrc:1073751824"));
        assert_eq!(with_other_sources(offer, &["7".into()]), None);
        let unix = offer.replace("\r\n", "\n");
        assert_eq!(
            with_other_sources(&unix, &["1".into()]).unwrap(),
            unix.replace("ssrc:10001", "ssrc:1073751825")
        );
        // Nothing to change where an offer names no sources.
        let unnamed = "m=audio 9 X 111\na=mid:0\na=sendrecv\n";
        assert_eq!(with_other_sources(unnamed, &["0".into()]), None);
    }
}
