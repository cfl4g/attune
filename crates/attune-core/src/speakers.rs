//! Speaker IDs through remaps, and as the language model writes them.
//!
//! The model's prompts write each speaker as a Participant Reference,
//! `{P1}` for the first voice and `{P0}` for the person at this computer,
//! and the model writes
//! the same references in what it returns. Saved topics and outcomes keep
//! them, so a voice named later shows by its name ([`with_names`]).

use std::collections::BTreeMap;

use crate::transcript::{SpeakerId, SpeakerRemap};

/// The remaps a meeting has accepted, so any ID resolves to the voice it
/// belongs to now. Remaps chain: `2 → 1` then `1 → 0` makes 2 resolve to 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeakerMap {
    into: BTreeMap<SpeakerId, SpeakerId>,
}

impl SpeakerMap {
    /// Records `remap`. A remap that would make a cycle (`0 → 1` after
    /// `1 → 0`) or remap an ID into itself is ignored: the earlier decision stands.
    pub fn remap(&mut self, remap: SpeakerRemap) {
        if self.resolve(remap.into) == self.resolve(remap.from) {
            return;
        }
        let from = self.resolve(remap.from);
        self.into.insert(from, self.resolve(remap.into));
    }

    /// The accepted remaps, each pointing at the voice it resolves to now.
    /// Recording them again into an empty map gives the same resolutions.
    pub fn remaps(&self) -> impl Iterator<Item = SpeakerRemap> + '_ {
        self.into.keys().map(|from| SpeakerRemap {
            from: *from,
            into: self.resolve(*from),
        })
    }

    /// The ID `speaker` stands for now.
    pub fn resolve(&self, speaker: SpeakerId) -> SpeakerId {
        let mut current = speaker;
        // Every insert points at a root, so chains are short; the bound only
        // guards against a map built some other way.
        for _ in 0..=self.into.len() {
            match self.into.get(&current) {
                Some(next) => current = *next,
                None => break,
            }
        }
        current
    }
}

/// Names voice `speaker` in `names`: the
/// name is trimmed, and an empty one takes the name away, so the voice is
/// "Speaker N" again. Used for a saved meeting's voices and a live one's.
pub fn rename(names: &mut BTreeMap<SpeakerId, String>, speaker: SpeakerId, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        names.remove(&speaker);
    } else {
        names.insert(speaker, name.to_string());
    }
}

/// How the prompts write a speaker: `{P1}` for the first voice, `{P0}` for
/// the person at this computer (Participant References).
pub fn reference(speaker: Option<SpeakerId>) -> String {
    match speaker {
        Some(SpeakerId::YOU) => "{P0}".into(),
        Some(SpeakerId(n)) => format!("{{P{}}}", n + 1),
        None => "{P?}".into(),
    }
}

/// The speaker a reference names, the inverse of [`reference`].
pub fn speaker_of_reference(number: u32) -> SpeakerId {
    match number {
        0 => SpeakerId::YOU,
        n => SpeakerId(n - 1),
    }
}

/// `text` with each `{Pn}` the model wrote replaced by `name` of that
/// speaker, and `{P?}` (unknown speaker) replaced by `"Someone"`. A model
/// sometimes writes a participant's name in the braces, as `{Maya}`; that
/// shows as the name too.
pub fn with_names(text: &str, name: impl Fn(SpeakerId) -> String) -> String {
    let replaced = replace_references(text, |number| name(speaker_of_reference(number)));
    unwrap_braced_names(&replaced.replace("{P?}", "Someone"), name)
}

/// How many speakers [`with_names`] asks for a name when it looks for one in
/// braces: more voices than a meeting holds.
const NAMED_SPEAKERS: u32 = 64;

/// `text` with each `{name}` that is a participant's current name, in any
/// letter case, replaced by that name; other braces stay as written.
fn unwrap_braced_names(text: &str, name: impl Fn(SpeakerId) -> String) -> String {
    if !text.contains('{') {
        return text.to_string();
    }
    let names: Vec<String> = std::iter::once(SpeakerId::YOU)
        .chain((0..NAMED_SPEAKERS).map(SpeakerId))
        .map(name)
        .filter(|name| !name.is_empty())
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let known = after.find(['{', '}']).and_then(|end| {
            let written = after[..end].trim().to_lowercase();
            let known = names.iter().find(|n| n.to_lowercase() == written)?;
            after[end..].starts_with('}').then_some((known, end))
        });
        match known {
            Some((known, end)) => {
                out.push_str(known);
                rest = &after[end + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `text` with each reference `{Pn}` replaced by `replacement` of its
/// number `n`; other braces stay as written.
pub fn replace_references(text: &str, replacement: impl Fn(u32) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("{P") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        match (digits, after[digits..].starts_with('}')) {
            (1.., true) => {
                let number = after[..digits].parse::<u32>().unwrap_or(u32::MAX);
                out.push_str(&replacement(number));
                rest = &after[digits + 1..];
            }
            _ => {
                out.push_str("{P");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_round_trip_and_you_is_p0() {
        assert_eq!(reference(Some(SpeakerId(0))), "{P1}");
        assert_eq!(reference(Some(SpeakerId::YOU)), "{P0}");
        assert_eq!(speaker_of_reference(1), SpeakerId(0));
        assert_eq!(speaker_of_reference(0), SpeakerId::YOU);
    }

    #[test]
    fn with_names_replaces_references_and_leaves_other_braces() {
        let name = |s: SpeakerId| s.to_string();
        assert_eq!(
            with_names("{P2} asked {P0} and {P?} about {P} and {Px}", name),
            "Speaker 2 asked You and Someone about {P} and {Px}"
        );
    }

    #[test]
    fn with_names_unwraps_a_name_the_model_wrote_in_braces() {
        let name = |s: SpeakerId| match s {
            SpeakerId::YOU => "You".to_string(),
            SpeakerId(0) => "Maya".to_string(),
            other => other.to_string(),
        };
        assert_eq!(
            with_names("{Maya} asked {you} and {Speaker 2} about {Northwind}", name),
            "Maya asked You and Speaker 2 about {Northwind}"
        );
    }

    fn remap(from: u32, into: u32) -> SpeakerRemap {
        SpeakerRemap {
            from: SpeakerId(from),
            into: SpeakerId(into),
        }
    }

    #[test]
    fn speaker_map_follows_chained_remaps() {
        let mut map = SpeakerMap::default();
        map.remap(remap(2, 1));
        map.remap(remap(1, 0));
        assert_eq!(map.resolve(SpeakerId(2)), SpeakerId(0));
        assert_eq!(map.resolve(SpeakerId(3)), SpeakerId(3));
    }

    #[test]
    fn speaker_map_ignores_a_remap_that_would_cycle() {
        let mut map = SpeakerMap::default();
        map.remap(remap(1, 0));
        map.remap(remap(0, 1));
        assert_eq!(map.resolve(SpeakerId(0)), SpeakerId(0));
        assert_eq!(map.resolve(SpeakerId(1)), SpeakerId(0));
    }
}
