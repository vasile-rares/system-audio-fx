//! A machine that lives in memory, for tests of the planner and of everything above it.

use std::collections::BTreeMap;

use crate::config::Identity;
use crate::slot::{Slot, SlotValues};
use crate::system::{ClassState, DllState, System, SystemError};

#[derive(Debug, Clone, Default)]
pub struct FakeEndpoint {
    pub slots: BTreeMap<Slot, SlotValues>,
    pub enhancements_off: bool,
    pub identity: Option<Identity>,
}

/// Starts healthy: DLL and classes fine, no endpoints. `fail_writes` makes every write fail.
#[derive(Debug, Clone)]
pub struct FakeSystem {
    pub endpoints: BTreeMap<String, FakeEndpoint>,
    pub dll: DllState,
    pub com_class: ClassState,
    pub apo_class: ClassState,
    pub fail_writes: bool,
    /// One line per write that happened, in order.
    pub writes: Vec<String>,
    /// How many times the audio service was restarted, and whether the next restarts fail.
    pub audio_restarts: u32,
    pub fail_audio_restart: bool,
}

impl Default for FakeSystem {
    fn default() -> Self {
        Self {
            endpoints: BTreeMap::new(),
            dll: DllState::Ok,
            com_class: ClassState::Ok,
            apo_class: ClassState::Ok,
            fail_writes: false,
            writes: Vec::new(),
            audio_restarts: 0,
            fail_audio_restart: false,
        }
    }
}

impl FakeSystem {
    pub fn with_endpoint(mut self, id: &str) -> Self {
        self.endpoints
            .insert(id.to_string(), FakeEndpoint::default());
        self
    }

    /// An endpoint on an adapter, as a driver names them.
    pub fn with_identity(mut self, id: &str, adapter: &str, name: &str) -> Self {
        self.endpoint(id).identity = Some(Identity {
            adapter: adapter.to_string(),
            name: name.to_string(),
        });
        self
    }

    pub fn endpoint(&mut self, id: &str) -> &mut FakeEndpoint {
        self.endpoints.entry(id.to_string()).or_default()
    }

    /// Another APO in a slot, as Microsoft's or a driver's would be.
    pub fn put_foreign(&mut self, id: &str, slot: Slot, clsid: &str) {
        self.endpoint(id).slots.insert(
            slot,
            SlotValues {
                clsid: Some(clsid.to_string()),
                modes: Some(vec![crate::slot::DEFAULT_MODE.to_string()]),
            },
        );
    }

    /// What a driver update does to us: our values go from every slot of the endpoint.
    pub fn driver_update(&mut self, id: &str) {
        for values in self.endpoint(id).slots.values_mut() {
            if values.holds_our_apo() {
                *values = SlotValues::default();
            }
        }
    }

    fn check_write(&mut self, what: String) -> Result<(), SystemError> {
        if self.fail_writes {
            return Err(SystemError(format!("write refused: {what}")));
        }
        self.writes.push(what);
        Ok(())
    }

    fn endpoint_ref(&self, id: &str) -> Result<&FakeEndpoint, SystemError> {
        self.endpoints
            .get(id)
            .ok_or_else(|| SystemError(format!("no endpoint {id}")))
    }
}

impl System for FakeSystem {
    fn endpoint_exists(&self, id: &str) -> Result<bool, SystemError> {
        Ok(self.endpoints.contains_key(id))
    }

    fn render_endpoints(&self) -> Result<Vec<String>, SystemError> {
        Ok(self.endpoints.keys().cloned().collect())
    }

    fn identity(&self, id: &str) -> Result<Option<Identity>, SystemError> {
        Ok(self.endpoint_ref(id)?.identity.clone())
    }

    fn read_slot(&self, id: &str, slot: Slot) -> Result<SlotValues, SystemError> {
        Ok(self
            .endpoint_ref(id)?
            .slots
            .get(&slot)
            .cloned()
            .unwrap_or_default())
    }

    fn write_slot(&mut self, id: &str, slot: Slot, values: &SlotValues) -> Result<(), SystemError> {
        self.endpoint_ref(id)?;
        self.check_write(format!("slot {id} {slot}"))?;
        self.endpoint(id).slots.insert(slot, values.clone());
        Ok(())
    }

    fn enhancements_off(&self, id: &str) -> Result<bool, SystemError> {
        Ok(self.endpoint_ref(id)?.enhancements_off)
    }

    fn com_class(&self) -> Result<ClassState, SystemError> {
        Ok(self.com_class)
    }

    fn write_com_class(&mut self) -> Result<(), SystemError> {
        self.check_write("com class".to_string())?;
        self.com_class = ClassState::Ok;
        Ok(())
    }

    fn apo_class(&self) -> Result<ClassState, SystemError> {
        Ok(self.apo_class)
    }

    fn write_apo_class(&mut self) -> Result<(), SystemError> {
        self.check_write("apo class".to_string())?;
        self.apo_class = ClassState::Ok;
        Ok(())
    }

    fn dll(&self) -> Result<DllState, SystemError> {
        Ok(self.dll)
    }

    fn restore_dll(&mut self) -> Result<(), SystemError> {
        self.check_write("dll".to_string())?;
        self.dll = DllState::Ok;
        Ok(())
    }

    fn restart_audio(&mut self) -> Result<(), SystemError> {
        if self.fail_audio_restart {
            return Err(SystemError("the audio service did not restart".to_string()));
        }
        self.audio_restarts += 1;
        Ok(())
    }
}
