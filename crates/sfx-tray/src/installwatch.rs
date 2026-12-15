//! What the tray tells the owner about the install service (D-64, D-70): it reads
//! `state\install-status.json` and turns every change into a short line for a balloon.
//!
//! Pure: the file's content and the clock are passed in, so the rules are tested without a
//! service. The rule that matters: react to `events` and to what *changed* (`repaired_at`, a
//! state that was not there before), never to a state alone, because `repaired` shows for two
//! seconds only and a problem that stays must be said once, not at every look.

use sfx_ipc::install_status::{DeviceState, FilesStatus, StatusFile};

/// A status file this much older than the clock means the service is not running.
pub const STALE_SECS: u64 = 15 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The slot was put back on this device.
    Repaired {
        id: String,
    },
    Problem {
        id: String,
        state: DeviceState,
        detail: Option<String>,
    },
    EnhancementsOff {
        id: String,
    },
    FilesRepaired,
    FilesProblem,
    ServiceStopped,
    /// A driver update gave the device a new endpoint; the service registered the APO on it
    /// (D-71). `to` is the endpoint that counts now.
    Moved {
        to: String,
    },
    /// The service restarted the Windows Audio service to apply a repair (D-72); the sound
    /// stopped for a few seconds.
    AudioRestarted,
}

impl Notice {
    /// The balloon text. `name` turns an endpoint GUID into what the owner knows it by.
    pub fn text(&self, name: &dyn Fn(&str) -> String) -> String {
        match self {
            Notice::Repaired { id } => format!(
                "Registration restored on {} (a driver update removed it).",
                name(id)
            ),
            Notice::Problem { id, state, detail } => {
                let device = name(id);
                let detail = detail.as_deref().unwrap_or("no details");
                match state {
                    DeviceState::Missing => format!(
                        "{device} is gone from the registry (a new driver can make a new device). If it is the same hardware on a new endpoint, run `sfx-install-service device adopt <old> <new>`."
                    ),
                    DeviceState::SlotTaken => format!(
                        "Another audio effect took the place of ours on {device} ({detail}). Our effects are off there."
                    ),
                    DeviceState::Conflict => format!(
                        "The registration on {device} is removed again and again; repairs are paused for an hour."
                    ),
                    DeviceState::RepairFailed => {
                        format!("Could not restore the registration on {device}: {detail}")
                    }
                    DeviceState::Unreadable => {
                        format!("Cannot read the registration on {device}: {detail}")
                    }
                    DeviceState::Ok | DeviceState::Repaired => format!("{device}: {state:?}"),
                }
            }
            Notice::EnhancementsOff { id } => format!(
                "Audio enhancements are off for {}: our effects do nothing there. Turn them on in Settings > System > Sound (menu: Open sound settings).",
                name(id)
            ),
            Notice::Moved { to } => format!(
                "A driver update gave {} a new Windows identity. The effects were registered on it again and its settings moved.",
                name(to)
            ),
            Notice::AudioRestarted => {
                "Windows audio was restarted to apply the repair; the sound stopped for a few seconds.".to_string()
            }
            Notice::FilesRepaired => "The install files (DLL or registration) were restored.".to_string(),
            Notice::FilesProblem => {
                "The install files cannot be restored; see logs\\install-service.log.".to_string()
            }
            Notice::ServiceStopped => {
                "The install service is not running: effects will not be repaired after a driver update.".to_string()
            }
        }
    }
}

fn is_problem(state: DeviceState) -> bool {
    !matches!(state, DeviceState::Ok | DeviceState::Repaired)
}

#[derive(Debug, Default)]
pub struct InstallWatch {
    /// The last fresh status seen; `None` until the first.
    last: Option<StatusFile>,
    stale_said: bool,
}

impl InstallWatch {
    /// One look: `status` is the parsed file, `None` when there is none (no install service, or
    /// not started yet: nothing to say). `now` is unix seconds.
    pub fn look(&mut self, status: Option<StatusFile>, now: u64) -> Vec<Notice> {
        let Some(status) = status else {
            return Vec::new();
        };
        if now.saturating_sub(status.updated) > STALE_SECS {
            // Said once; what the old file holds is not news.
            return if std::mem::replace(&mut self.stale_said, true) {
                Vec::new()
            } else {
                vec![Notice::ServiceStopped]
            };
        }
        self.stale_said = false;

        let notices = match &self.last {
            // The first look after the tray starts: what is wrong now, not what was repaired.
            None => first_look(&status),
            Some(before) if before.events == status.events => Vec::new(),
            Some(before) => changes(before, &status),
        };
        self.last = Some(status);
        notices
    }
}

fn first_look(status: &StatusFile) -> Vec<Notice> {
    let mut notices = Vec::new();
    for device in &status.devices {
        if is_problem(device.state) {
            notices.push(problem(device));
        }
        if device.enhancements_off {
            notices.push(Notice::EnhancementsOff {
                id: device.id.clone(),
            });
        }
    }
    if matches!(status.files, FilesStatus::Failed | FilesStatus::Conflict) {
        notices.push(Notice::FilesProblem);
    }
    notices
}

fn changes(before: &StatusFile, now: &StatusFile) -> Vec<Notice> {
    let mut notices = Vec::new();
    for device in &now.devices {
        let old = before.devices.iter().find(|d| d.id == device.id);
        if device.repaired_at.is_some() && old.map(|d| d.repaired_at) != Some(device.repaired_at) {
            notices.push(Notice::Repaired {
                id: device.id.clone(),
            });
        }
        if is_problem(device.state) && old.map(|d| d.state) != Some(device.state) {
            notices.push(problem(device));
        }
        if device.enhancements_off && !old.is_some_and(|d| d.enhancements_off) {
            notices.push(Notice::EnhancementsOff {
                id: device.id.clone(),
            });
        }
    }
    for moved in &now.moved {
        if !before.moved.contains(moved) {
            notices.push(Notice::Moved {
                to: moved.to.clone(),
            });
        }
    }
    if now.audio_restarted.is_some() && now.audio_restarted != before.audio_restarted {
        notices.push(Notice::AudioRestarted);
    }
    if now.files != before.files {
        match now.files {
            FilesStatus::Repaired => notices.push(Notice::FilesRepaired),
            FilesStatus::Failed | FilesStatus::Conflict => notices.push(Notice::FilesProblem),
            FilesStatus::Ok => {}
        }
    }
    notices
}

fn problem(device: &sfx_ipc::install_status::DeviceStatus) -> Notice {
    Notice::Problem {
        id: device.id.clone(),
        state: device.state,
        detail: device.detail.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_ipc::install_status::{DeviceStatus, VERSION};

    const A: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const B: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";

    fn device(id: &str, state: DeviceState) -> DeviceStatus {
        DeviceStatus {
            id: id.into(),
            slot: "efx".into(),
            state,
            detail: None,
            enhancements_off: false,
            repaired_at: None,
        }
    }

    fn status(events: u64, updated: u64, devices: Vec<DeviceStatus>) -> StatusFile {
        StatusFile {
            version: VERSION,
            events,
            updated,
            files: FilesStatus::Ok,
            devices,
            moved: Vec::new(),
            audio_restarted: None,
        }
    }

    fn healthy(events: u64, updated: u64) -> StatusFile {
        status(
            events,
            updated,
            vec![device(A, DeviceState::Ok), device(B, DeviceState::Ok)],
        )
    }

    fn name(id: &str) -> String {
        if id == A { "HyperX" } else { "VG248" }.to_string()
    }

    #[test]
    fn no_file_and_a_healthy_first_look_say_nothing() {
        let mut watch = InstallWatch::default();
        assert!(watch.look(None, 1000).is_empty());
        assert!(watch.look(Some(healthy(1, 1000)), 1000).is_empty());
        assert!(watch.look(Some(healthy(1, 1030)), 1030).is_empty());
    }

    #[test]
    fn a_repair_is_told_once_even_though_the_state_is_ok_again_two_seconds_later() {
        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);

        let mut repaired = healthy(2, 1010);
        repaired.devices[0].state = DeviceState::Repaired;
        repaired.devices[0].repaired_at = Some(1010);
        assert_eq!(
            watch.look(Some(repaired), 1011),
            [Notice::Repaired { id: A.into() }]
        );

        // The echo look: back to ok, the repair time stays; nothing new to say.
        let mut echo = healthy(3, 1012);
        echo.devices[0].repaired_at = Some(1010);
        assert!(watch.look(Some(echo), 1013).is_empty());
    }

    #[test]
    fn a_repair_the_tray_never_saw_the_state_of_is_still_told_by_its_time() {
        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);
        // Two events passed between two looks: repaired and already ok again.
        let mut jumped = healthy(3, 1012);
        jumped.devices[1].repaired_at = Some(1010);
        assert_eq!(
            watch.look(Some(jumped), 1013),
            [Notice::Repaired { id: B.into() }]
        );
    }

    #[test]
    fn a_second_repair_is_told_again() {
        let mut watch = InstallWatch::default();
        let mut first = healthy(2, 1000);
        first.devices[0].repaired_at = Some(900);
        watch.look(Some(first), 1000);
        let mut second = healthy(4, 1100);
        second.devices[0].repaired_at = Some(1090);
        assert_eq!(
            watch.look(Some(second), 1100),
            [Notice::Repaired { id: A.into() }]
        );
    }

    #[test]
    fn what_was_already_wrong_when_the_tray_starts_is_told_once() {
        let mut watch = InstallWatch::default();
        let mut bad = healthy(5, 1000);
        bad.devices[0].state = DeviceState::SlotTaken;
        bad.devices[0].detail = Some("{1111}".into());
        bad.devices[1].enhancements_off = true;
        let notices = watch.look(Some(bad.clone()), 1000);
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(matches!(
            notices[0],
            Notice::Problem {
                state: DeviceState::SlotTaken,
                ..
            }
        ));
        assert_eq!(notices[1], Notice::EnhancementsOff { id: B.into() });

        // The same file again (a refresh of `updated`) is not news.
        bad.updated = 1060;
        assert!(watch.look(Some(bad), 1060).is_empty());
    }

    #[test]
    fn a_problem_is_told_when_it_begins_not_at_every_event() {
        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);

        let mut missing = healthy(2, 1010);
        missing.devices[0].state = DeviceState::Missing;
        let told = watch.look(Some(missing.clone()), 1010);
        assert!(matches!(
            &told[..],
            [Notice::Problem {
                state: DeviceState::Missing,
                ..
            }]
        ));

        // Another device changes later; the old problem is not told again.
        let mut other = missing;
        other.events = 3;
        other.devices[1].repaired_at = Some(1020);
        assert_eq!(
            watch.look(Some(other), 1020),
            [Notice::Repaired { id: B.into() }]
        );
    }

    #[test]
    fn enhancements_turned_off_while_the_tray_runs_is_told_and_turned_on_is_not() {
        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);
        let mut off = healthy(2, 1010);
        off.devices[0].enhancements_off = true;
        assert_eq!(
            watch.look(Some(off), 1010),
            [Notice::EnhancementsOff { id: A.into() }]
        );
        assert!(watch.look(Some(healthy(3, 1020)), 1020).is_empty());
    }

    #[test]
    fn the_files_are_told_when_repaired_or_failing() {
        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);
        let mut repaired = healthy(2, 1010);
        repaired.files = FilesStatus::Repaired;
        assert_eq!(watch.look(Some(repaired), 1010), [Notice::FilesRepaired]);
        let mut failed = healthy(3, 1020);
        failed.files = FilesStatus::Failed;
        assert_eq!(watch.look(Some(failed), 1020), [Notice::FilesProblem]);
        assert!(watch.look(Some(healthy(4, 1030)), 1030).is_empty());
    }

    #[test]
    fn a_dead_service_is_told_once_and_again_after_it_comes_back_and_dies() {
        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);
        let late = 1000 + STALE_SECS + 1;
        assert_eq!(
            watch.look(Some(healthy(1, 1000)), late),
            [Notice::ServiceStopped]
        );
        assert!(watch.look(Some(healthy(1, 1000)), late + 60).is_empty());

        assert!(
            watch
                .look(Some(healthy(1, late + 100)), late + 100)
                .is_empty()
        );
        let later = late + 100 + STALE_SECS + 1;
        assert_eq!(
            watch.look(Some(healthy(1, late + 100)), later),
            [Notice::ServiceStopped]
        );
    }

    #[test]
    fn the_texts_name_the_device_and_say_what_to_do() {
        let say = |notice: Notice| notice.text(&name);
        assert!(say(Notice::Repaired { id: A.into() }).contains("HyperX"));
        assert!(
            say(Notice::EnhancementsOff { id: B.into() }).contains("Settings > System > Sound")
        );
        let taken = say(Notice::Problem {
            id: A.into(),
            state: DeviceState::SlotTaken,
            detail: Some("{1111}".into()),
        });
        assert!(
            taken.contains("HyperX") && taken.contains("{1111}"),
            "{taken}"
        );
        assert!(say(Notice::ServiceStopped).contains("not running"));
        // Balloons hold at most 255 characters.
        for notice in [
            Notice::Repaired { id: A.into() },
            Notice::EnhancementsOff { id: A.into() },
            Notice::FilesProblem,
            Notice::ServiceStopped,
            Notice::Problem {
                id: A.into(),
                state: DeviceState::Missing,
                detail: None,
            },
            Notice::Problem {
                id: A.into(),
                state: DeviceState::Conflict,
                detail: None,
            },
        ] {
            let text = say(notice.clone());
            assert!(text.chars().count() <= 255, "{notice:?}: {text}");
        }
    }

    #[test]
    fn a_followed_device_is_told_once_and_not_at_the_first_look() {
        use sfx_ipc::install_status::Moved;
        let mut moved = healthy(2, 1000);
        moved.moved.push(Moved {
            from: B.into(),
            to: A.into(),
            at: 990,
        });

        let mut late = InstallWatch::default();
        assert!(
            late.look(Some(moved.clone()), 1001).is_empty(),
            "old news at the start"
        );

        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);
        assert_eq!(
            watch.look(Some(moved.clone()), 1001),
            vec![Notice::Moved { to: A.into() }]
        );
        let mut again = moved;
        again.events += 1;
        assert!(watch.look(Some(again), 1002).is_empty());
    }

    #[test]
    fn an_audio_restart_is_told_once_and_not_at_the_first_look() {
        let mut restarted = healthy(2, 1000);
        restarted.audio_restarted = Some(995);

        let mut late = InstallWatch::default();
        assert!(late.look(Some(restarted.clone()), 1001).is_empty());

        let mut watch = InstallWatch::default();
        watch.look(Some(healthy(1, 1000)), 1000);
        assert_eq!(
            watch.look(Some(restarted.clone()), 1001),
            vec![Notice::AudioRestarted]
        );
        let mut again = restarted;
        again.events += 1;
        assert!(watch.look(Some(again), 1002).is_empty());
    }
}
