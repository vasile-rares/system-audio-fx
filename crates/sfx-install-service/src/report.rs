//! The text of `status`: what the install service sees, in a few lines per device.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::plan::{DeviceReport, FilesState, Plan, Registration};
use crate::system::{ClassState, DllState, Observed};

pub fn describe_dll(state: DllState) -> &'static str {
    match state {
        DllState::Ok => "ok",
        DllState::Missing => "missing",
        DllState::Different => "different from the source copy",
    }
}

pub fn describe_class(state: ClassState) -> &'static str {
    match state {
        ClassState::Ok => "ok",
        ClassState::Missing => "missing",
        ClassState::Wrong => "wrong values",
    }
}

pub fn describe_registration(registration: &Registration) -> String {
    match registration {
        Registration::Ok => "ok".to_string(),
        Registration::NeedsRepair => "lost: needs repair".to_string(),
        Registration::Missing => "missing: the endpoint is not in the registry".to_string(),
        Registration::SlotTaken { holder } => {
            format!("slot taken by {holder} (add the device again with --replace to take it)")
        }
        Registration::Conflict => "conflict: repaired too often, left alone for now".to_string(),
        Registration::Unreadable(why) => format!("unreadable: {why}"),
    }
}

/// One line per thing. `names` maps an endpoint GUID to its name, when the caller knows it.
pub fn format_status(observed: &Observed, plan: &Plan, names: &BTreeMap<String, String>) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "DLL           {}", describe_dll(observed.dll));
    let _ = writeln!(text, "COM class     {}", describe_class(observed.com_class));
    let _ = writeln!(text, "APO class     {}", describe_class(observed.apo_class));
    if plan.files == FilesState::Conflict {
        let _ = writeln!(
            text,
            "              (repaired too often: left alone for now)"
        );
    }
    if plan.devices.is_empty() {
        let _ = writeln!(text, "No managed devices. Add one with: device add <guid>");
    }
    for device in &plan.devices {
        let _ = writeln!(text, "{}", device_line(device, names));
    }
    text
}

fn device_line(device: &DeviceReport, names: &BTreeMap<String, String>) -> String {
    let name = names.get(&device.id).map_or("", String::as_str);
    let mut line = format!(
        "{}  {:<16} {}  {}",
        device.id,
        name,
        device.slot,
        describe_registration(&device.registration)
    );
    if device.enhancements_off {
        line.push_str("  [audio enhancements are OFF: nothing will run]");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, InstallConfig, VERSION};
    use crate::fake::FakeSystem;
    use crate::plan::plan;
    use crate::slot::{Slot, SlotValues};
    use crate::system::observe;

    const ID: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";

    fn status(system: &FakeSystem) -> String {
        let config = InstallConfig {
            version: VERSION,
            moved: Vec::new(),
            devices: vec![Device {
                id: ID.to_string(),
                slot: Slot::Efx,
                replace: false,
                original: SlotValues::default(),
                identity: None,
            }],
        };
        let observed = observe(system, &config).unwrap();
        let names = BTreeMap::from([(ID.to_string(), "HyperX Cloud 2".to_string())]);
        format_status(&observed, &plan(&config, &observed), &names)
    }

    #[test]
    fn a_healthy_machine_reads_ok_everywhere() {
        let mut system = FakeSystem::default().with_endpoint(ID);
        system
            .endpoint(ID)
            .slots
            .insert(Slot::Efx, SlotValues::ours());
        let text = status(&system);
        assert!(text.contains("DLL           ok"), "{text}");
        assert!(text.contains(&format!("{ID}  HyperX Cloud 2")), "{text}");
        assert!(text.trim_end().ends_with("efx  ok"), "{text}");
    }

    #[test]
    fn problems_are_named() {
        let mut system = FakeSystem::default().with_endpoint(ID);
        system.dll = DllState::Missing;
        system.com_class = ClassState::Wrong;
        system.endpoint(ID).enhancements_off = true;
        let text = status(&system);
        assert!(text.contains("DLL           missing"), "{text}");
        assert!(text.contains("COM class     wrong values"), "{text}");
        assert!(text.contains("lost: needs repair"), "{text}");
        assert!(text.contains("OFF"), "{text}");
    }

    #[test]
    fn no_devices_says_how_to_add_one() {
        let config = InstallConfig::default();
        let observed = observe(&FakeSystem::default(), &config).unwrap();
        let text = format_status(&observed, &plan(&config, &observed), &BTreeMap::new());
        assert!(text.contains("device add"), "{text}");
    }
}
