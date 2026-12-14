//! The three effect slots of an endpoint and the values our registration puts in one of them.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Our APO's class ID the way the registry spells it (`FxProperties` values hold it with braces).
/// `sfx_ipc::paths::APO_CLSID` is the same GUID in the form file names use.
pub const APO_CLSID: &str = "{C2F56748-6E41-4EA0-BE72-FB8C8CE9A401}";

/// `AUDIO_SIGNALPROCESSINGMODE_DEFAULT`: the processing mode our slot is registered for.
pub const DEFAULT_MODE: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";

/// Where an effect APO sits in an endpoint's graph (D-34: which one Windows runs depends on the
/// device).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    /// Endpoint effect, after the mix.
    Efx,
    /// Mode effect, after the mix, per processing mode.
    Mfx,
    /// Stream effect, before the mix.
    Sfx,
}

impl Slot {
    /// The order the rule of D-63 tries the slots in.
    pub const PREFERENCE: [Slot; 3] = [Slot::Efx, Slot::Mfx, Slot::Sfx];

    /// The `FxProperties` value that holds the class ID (`PKEY_FX_*EffectClsid`).
    pub fn clsid_value(self) -> &'static str {
        match self {
            Slot::Sfx => "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5",
            Slot::Mfx => "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6",
            Slot::Efx => "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7",
        }
    }

    /// The `FxProperties` value that holds the processing modes the slot is used for.
    pub fn modes_value(self) -> &'static str {
        match self {
            Slot::Sfx => "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5",
            Slot::Mfx => "{d3993a3f-99c2-4402-b5ec-a92a0367664b},6",
            Slot::Efx => "{d3993a3f-99c2-4402-b5ec-a92a0367664b},7",
        }
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Slot::Efx => "efx",
            Slot::Mfx => "mfx",
            Slot::Sfx => "sfx",
        })
    }
}

/// The two values of one slot. `None` means the value is not there, so the same type describes
/// what is registered now, what we want, and the original we saved (D-65).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotValues {
    pub clsid: Option<String>,
    pub modes: Option<Vec<String>>,
}

impl SlotValues {
    /// What a registered slot of ours holds.
    pub fn ours() -> Self {
        Self {
            clsid: Some(APO_CLSID.to_string()),
            modes: Some(vec![DEFAULT_MODE.to_string()]),
        }
    }

    /// Nobody has a class ID in this slot.
    pub fn is_free(&self) -> bool {
        self.clsid.is_none()
    }

    /// The class ID is ours (modes are not looked at).
    pub fn holds_our_apo(&self) -> bool {
        self.clsid.as_deref().is_some_and(same_guid_text)
    }

    /// The class ID is ours and the default mode is listed: the slot works.
    pub fn is_registered(&self) -> bool {
        self.holds_our_apo()
            && self
                .modes
                .as_ref()
                .is_some_and(|modes| modes.iter().any(|m| same_guid(m, DEFAULT_MODE)))
    }
}

fn same_guid_text(text: &str) -> bool {
    same_guid(text, APO_CLSID)
}

/// GUIDs compare without braces and without regard to case: the registry has both spellings.
pub fn same_guid(a: &str, b: &str) -> bool {
    fn bare(text: &str) -> &str {
        text.trim().trim_start_matches('{').trim_end_matches('}')
    }
    bare(a).eq_ignore_ascii_case(bare(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_class_id_is_the_one_the_tray_and_the_apo_use() {
        assert!(same_guid(APO_CLSID, sfx_ipc::paths::APO_CLSID));
    }

    #[test]
    fn the_slot_values_are_the_ones_the_scripts_wrote() {
        assert!(Slot::Efx.clsid_value().ends_with(",7"));
        assert!(Slot::Mfx.clsid_value().ends_with(",6"));
        assert!(Slot::Sfx.clsid_value().ends_with(",5"));
        for slot in Slot::PREFERENCE {
            let n = slot.clsid_value().rsplit(',').next();
            assert_eq!(n, slot.modes_value().rsplit(',').next());
        }
    }

    #[test]
    fn guids_compare_without_braces_and_case() {
        assert!(same_guid(
            "{c2f56748-6e41-4ea0-be72-fb8c8ce9a401}",
            "C2F56748-6E41-4EA0-BE72-FB8C8CE9A401"
        ));
        assert!(!same_guid(APO_CLSID, DEFAULT_MODE));
    }

    #[test]
    fn a_slot_is_registered_only_with_our_class_and_the_default_mode() {
        assert!(SlotValues::ours().is_registered());
        let no_modes = SlotValues {
            modes: None,
            ..SlotValues::ours()
        };
        assert!(no_modes.holds_our_apo());
        assert!(!no_modes.is_registered());
        let other_mode = SlotValues {
            modes: Some(vec!["{00000000-0000-0000-0000-000000000001}".into()]),
            ..SlotValues::ours()
        };
        assert!(!other_mode.is_registered());
        assert!(SlotValues::default().is_free());
        assert!(!SlotValues::ours().is_free());
    }

    #[test]
    fn the_slot_names_are_lowercase_in_json() {
        assert_eq!(serde_json::to_string(&Slot::Efx).unwrap(), "\"efx\"");
        assert_eq!(Slot::Mfx.to_string(), "mfx");
    }
}
