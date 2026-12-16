//! Whether the audio engine installed in Windows understands what this window writes.

use sfx_engine::CONFIG_FORMAT;
use sfx_ipc::protocol::{EndpointStatus, EngineState};

/// `true` when an engine is running on this endpoint but is older than this build: it would refuse
/// or ignore newer config fields, so some edits are not heard (D-81). An engine that is not
/// running says nothing: the format in its file may be left over from a stream long gone.
pub fn is_outdated(status: &EndpointStatus) -> bool {
    matches!(
        status.engine,
        EngineState::Active | EngineState::Bypass | EngineState::Faulted
    ) && status.config_format < CONFIG_FORMAT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(engine: EngineState, config_format: u32) -> EndpointStatus {
        EndpointStatus {
            engine,
            config_format,
            ..EndpointStatus::not_running("default")
        }
    }

    #[test]
    fn a_running_engine_older_than_the_window_is_outdated() {
        assert!(is_outdated(&status(EngineState::Active, 0)));
        assert!(is_outdated(&status(EngineState::Bypass, CONFIG_FORMAT - 1)));
    }

    #[test]
    fn an_engine_as_new_as_the_window_is_fine() {
        assert!(!is_outdated(&status(EngineState::Active, CONFIG_FORMAT)));
        assert!(!is_outdated(&status(
            EngineState::Active,
            CONFIG_FORMAT + 1
        )));
    }

    #[test]
    fn an_engine_that_is_not_running_says_nothing() {
        assert!(!is_outdated(&status(EngineState::NotRunning, 0)));
        assert!(!is_outdated(&status(EngineState::Stopped, 0)));
    }
}
