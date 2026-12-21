//! What macOS lets Attune hear, and what a recording needs of it.
//!
//! A meeting needs two permissions: the microphone (the person) and system
//! audio (the other participants), each only when the meeting records it:
//! the microphone unless it records the other apps alone, system audio when
//! it records other apps (every app, or the call app: both are Core Audio
//! process taps under the same consent). This module is the model: plain values
//! that build and test on every OS. `shell` reads them from macOS
//! (`macos/permissions.rs`) and reports everything granted elsewhere, where
//! nothing asks.
//!
//! The rule for when to ask follows Hex's `ensure_system_audio`
//! (`src/meeting/macos.rs`, anomalyco/hex@e8cbeb9): nothing is asked at
//! launch; pressing Record asks macOS for any permission still undecided and
//! fails with what to do, and the person presses Record again once they
//! answered. A refused permission can only be turned on in System Settings,
//! so the failure says where, with the System Settings path in the message.

use attune_audio::SystemAudio;

/// A permission a recording needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Permission {
    /// The microphone (`AVCaptureDevice`, `NSMicrophoneUsageDescription`).
    Microphone,
    /// The other participants: macOS's System Audio Recording consent for a
    /// Core Audio process tap (`NSAudioCaptureUsageDescription`), or Screen
    /// Recording for the ScreenCaptureKit fallback, as Hex's
    /// `system_audio_permitted`.
    SystemAudio,
}

impl Permission {
    /// Every permission, in the order they are asked for.
    pub const ALL: [Permission; 2] = [Permission::Microphone, Permission::SystemAudio];

    /// What it lets Attune hear, for sentences such as "can't use the …".
    pub fn subject(self) -> &'static str {
        match self {
            Permission::Microphone => "the microphone",
            Permission::SystemAudio => "system audio",
        }
    }

    /// The list in System Settings › Privacy & Security that holds it.
    pub fn settings_pane(self) -> &'static str {
        match self {
            Permission::Microphone => "Microphone",
            Permission::SystemAudio => "Screen & System Audio Recording",
        }
    }

    /// Opens that list in System Settings (the anchors Hex's
    /// `native/permission_guide.m` opens).
    pub fn settings_url(self) -> &'static str {
        match self {
            Permission::Microphone => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Microphone"
            }
            Permission::SystemAudio => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AudioCapture"
            }
        }
    }
}

/// Where one permission stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Granted,
    /// macOS has not asked yet; asking shows its prompt.
    NotAsked,
    /// Refused: macOS won't ask again, only System Settings can turn it on.
    Denied,
}

/// Where every permission stands, read fresh from the OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub microphone: Access,
    pub system_audio: Access,
}

impl Permissions {
    /// Nothing to ask: off macOS, or when a WAV fixture stands in for capture.
    pub const GRANTED: Permissions = Permissions {
        microphone: Access::Granted,
        system_audio: Access::Granted,
    };

    pub fn access(&self, permission: Permission) -> Access {
        match permission {
            Permission::Microphone => self.microphone,
            Permission::SystemAudio => self.system_audio,
        }
    }

    /// The permissions refused, in [`Permission::ALL`] order.
    pub fn denied(&self) -> impl Iterator<Item = Permission> + '_ {
        Permission::ALL
            .into_iter()
            .filter(|&p| self.access(p) == Access::Denied)
    }

    /// Whether a recording of `source` may start, and if not, what stands
    /// in the way. A refusal outranks an open question: asking would not
    /// help. Only the permissions of what it records matter: no system
    /// audio for the microphone only, no microphone for the other apps
    /// alone.
    pub fn for_recording(&self, source: SystemAudio) -> Result<(), Blocked> {
        let needed = |p: &Permission| match p {
            Permission::Microphone => source.microphone(),
            Permission::SystemAudio => source.other_apps(),
        };
        if let Some(permission) = self.denied().find(needed) {
            return Err(Blocked::Denied(permission));
        }
        let ask: Vec<Permission> = Permission::ALL
            .into_iter()
            .filter(needed)
            .filter(|&p| self.access(p) == Access::NotAsked)
            .collect();
        if ask.is_empty() {
            Ok(())
        } else {
            Err(Blocked::Ask(ask))
        }
    }
}

/// Why a recording can't start yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// macOS has not asked about these yet: ask, then the person tries again.
    Ask(Vec<Permission>),
    /// Refused: the person turns it on in System Settings.
    Denied(Permission),
}

impl Blocked {
    /// What the person reads, naming the app as System Settings lists it.
    pub fn message(&self, app: &str) -> String {
        match self {
            Blocked::Ask(permissions) => {
                let subjects: Vec<&str> = permissions.iter().map(|p| p.subject()).collect();
                format!(
                    "Allow {app} to use {} when macOS asks, then press Record again.",
                    subjects.join(" and ")
                )
            }
            Blocked::Denied(permission) => format!(
                "{app} can't use {}. Allow it in System Settings › Privacy & Security › {}, \
                 then press Record again.",
                permission.subject(),
                permission.settings_pane()
            ),
        }
    }
}
