//! The screen-share picker's remembered choices (docs/screen-sharing.md): the
//! last shared source, resolution, frame rate and system audio. Stored per
//! device in the WebView's or site's localStorage; the WASM pickers own storage,
//! these rules are unit tested natively.
use serde::{Deserialize, Serialize};
use thiscord_shared::screen::{Quality, Source, SourceId};

pub const STORAGE_KEY: &str = "thiscord.screen-share.v1";

/// A remembered source. Window titles can name documents or people, so only a
/// hash of the title is stored; matching needs nothing more than equality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSource {
    pub id: SourceId,
    /// FNV-1a of the title, `None` for an untitled source.
    #[serde(default)]
    pub title: Option<u64>,
    /// The app run that shared it: window and screen IDs are only trusted on
    /// their own within that run, since the system reuses them later.
    #[serde(default)]
    pub run: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedShare {
    /// Desktop only: browsers choose the source in their own dialog.
    #[serde(default)]
    pub source: Option<SavedSource>,
    #[serde(default = "yes")]
    pub audio: bool,
    #[serde(default)]
    pub quality: Quality,
}

fn yes() -> bool {
    true
}

/// Stable across Rust versions and platforms, unlike `DefaultHasher`.
fn title_hash(label: &str) -> Option<u64> {
    (!label.is_empty()).then(|| {
        label.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
    })
}

impl Default for SavedShare {
    fn default() -> Self {
        Self {
            source: None,
            audio: true,
            quality: Quality::default(),
        }
    }
}

impl SavedShare {
    /// A stored value; unreadable parts fall back to the picker's defaults.
    pub fn decode(text: Option<&str>) -> Self {
        let Some(mut saved) = text.and_then(|text| serde_json::from_str::<Self>(text).ok()) else {
            return Self::default();
        };
        if !saved.quality.valid() {
            saved.quality = Quality::default();
        }
        saved
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Remembers a started share during app run `run`.
    pub fn remember(&mut self, source: Option<&Source>, audio: bool, quality: Quality, run: u64) {
        if let Some(source) = source {
            self.source = Some(SavedSource {
                id: source.id.clone(),
                title: title_hash(&source.label),
                run,
            });
        }
        self.audio = audio;
        if quality.valid() {
            self.quality = quality;
        }
    }

    /// The remembered source in a freshly listed `sources`, of the same kind:
    /// the same ID and title, else the one window or screen with that title
    /// (IDs change when apps restart), else, within the same app run `run`
    /// only, the same ID (a window whose title changed). `None` when it is
    /// gone or ambiguous.
    pub fn pick(&self, sources: &[Source], run: u64) -> Option<usize> {
        let saved = self.source.as_ref()?;
        let monitor = matches!(saved.id, SourceId::Monitor(_));
        let same_kind = |s: &Source| matches!(s.id, SourceId::Monitor(_)) == monitor;
        let named = |s: &Source| saved.title.is_some() && title_hash(&s.label) == saved.title;
        let position =
            |f: &dyn Fn(&Source) -> bool| sources.iter().position(|s| same_kind(s) && f(s));
        position(&|s| s.id == saved.id && named(s))
            .or_else(|| {
                // An ambiguous title (two windows named alike) selects neither.
                (sources.iter().filter(|s| same_kind(s) && named(s)).count() == 1)
                    .then(|| position(&named))
                    .flatten()
            })
            .or_else(|| {
                (saved.run == run)
                    .then(|| position(&|s| s.id == saved.id))
                    .flatten()
            })
    }

    /// Whether the remembered source is a screen (`None` without one).
    pub fn monitor(&self) -> Option<bool> {
        self.source
            .as_ref()
            .map(|s| matches!(s.id, SourceId::Monitor(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, label: &str) -> Source {
        Source {
            id: SourceId::Window(id),
            label: label.into(),
        }
    }
    fn screen(id: u64, label: &str) -> Source {
        Source {
            id: SourceId::Monitor(id),
            label: label.into(),
        }
    }
    const RUN: u64 = 41;
    fn shared(source: &Source) -> SavedShare {
        let mut saved = SavedShare::default();
        saved.remember(
            Some(source),
            false,
            Quality {
                height: 1440,
                fps: 60,
            },
            RUN,
        );
        saved
    }

    #[test]
    fn finds_the_remembered_source_after_the_list_is_refreshed() {
        let editor = window(7, "notes.txt - Editor");
        let saved = shared(&editor);
        let list = [screen(7, "Display 1"), window(3, "Game"), editor.clone()];
        assert_eq!(
            saved.pick(&list, RUN),
            Some(2),
            "same id, never the screen with that id"
        );
        // After a restart the window has a new id but the same title.
        let restarted = [window(9, "notes.txt - Editor"), window(3, "Game")];
        assert_eq!(saved.pick(&restarted, RUN + 1), Some(0));
        // Same run, title changed: the id still identifies it.
        let renamed = [window(3, "Game"), window(7, "other.txt - Editor")];
        assert_eq!(saved.pick(&renamed, RUN), Some(1));
        // A later run reuses the id for an unrelated window: never preselected.
        assert_eq!(saved.pick(&renamed, RUN + 1), None);
        // Gone, or ambiguous by title with no id match: nothing preselected.
        assert_eq!(saved.pick(&[window(3, "Game")], RUN), None);
        let twins = [
            window(1, "notes.txt - Editor"),
            window(2, "notes.txt - Editor"),
        ];
        assert_eq!(saved.pick(&twins, RUN), None);
        assert_eq!(SavedShare::default().pick(&list, RUN), None);
        // Untitled sources only ever match by id within the run.
        let untitled = shared(&window(5, ""));
        assert_eq!(untitled.pick(&[window(6, ""), window(5, "")], RUN), Some(1));
        assert_eq!(
            untitled.pick(&[window(6, ""), window(5, "")], RUN + 1),
            None
        );
        assert_eq!(saved.monitor(), Some(false));
    }

    #[test]
    fn stored_choices_round_trip_and_bad_values_fall_back() {
        let saved = shared(&screen(1, "Display 1"));
        let decoded = SavedShare::decode(Some(&saved.encode()));
        assert_eq!(decoded, saved);
        assert!(!decoded.audio);
        assert_eq!(
            decoded.quality,
            Quality {
                height: 1440,
                fps: 60
            }
        );
        assert_eq!(decoded.monitor(), Some(true));
        assert_eq!(SavedShare::decode(None), SavedShare::default());
        assert_eq!(SavedShare::decode(Some("garbage")), SavedShare::default());
        let odd = SavedShare::decode(Some(r#"{"audio":false,"quality":{"height":999,"fps":5}}"#));
        assert_eq!(odd.quality, Quality::default());
        assert!(!odd.audio && odd.source.is_none());
        // The browser remembers only options and keeps a desktop source untouched.
        let mut browser = saved.clone();
        browser.remember(
            None,
            true,
            Quality {
                height: 720,
                fps: 15,
            },
            RUN + 1,
        );
        assert_eq!(browser.source, saved.source);
        assert!(browser.audio);
        // Titles are stored only as a hash.
        let titled = shared(&window(1, "secret plans.txt"));
        assert!(!titled.encode().contains("secret"));
    }
}
