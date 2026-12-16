//! The icon, its menu and the Win32 message loop (D-52, D-59). Everything that decides
//! something is in `app` and `menu`; this file only shows it and passes clicks on.

use std::collections::HashMap;
use std::process::{Child, Command};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage, WM_QUIT,
};

use crate::app::{App, Outcome};
use crate::hotkeys::{self, Bound};
use crate::log;
use crate::menu::{
    AUTOSTART_ID, EXIT_ID, MenuModel, OPEN_FOLDER_ID, OPEN_INTERFACE_ID, OPEN_SOUND_SETTINGS_ID,
    PresetItem, Presets, action_for, preset_id,
};
use crate::notify::Balloons;

/// How often the presets folder is looked at (D-59).
const REFRESH: Duration = Duration::from_secs(2);
/// How often the audio sessions are looked at for application rules (D-61).
const LOOK: Duration = Duration::from_secs(1);
/// How long the loop sleeps when nothing happens; also the longest a click waits.
const TICK_MS: u32 = 100;
/// The resource id of the icon in `tray.rc`.
const ICON_RESOURCE: u16 = 1;

/// Shows the icon and runs until "Exit". Must be called on the thread that will own the icon.
pub fn run(app: &App) -> Result<(), String> {
    let (clicks_tx, clicks) = mpsc::channel::<String>();
    // Called from the message loop, on this thread, when an item is clicked.
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = clicks_tx.send(event.id.0);
    })));

    let mut shown = app.model();
    let icon = Icon::from_resource(ICON_RESOURCE, None).map_err(|e| format!("icon: {e}"))?;
    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip("System Audio FX")
        .with_menu(Box::new(
            build_menu(&shown).map_err(|e| format!("menu: {e}"))?,
        ))
        .build()
        .map_err(|e| format!("tray icon: {e}"))?;
    log::info("the tray icon is shown");
    let balloons = Balloons::find(tray.window_handle() as isize);
    match &balloons {
        Some(balloons) => log::info(&format!("balloons are sent to icon id {}", balloons.id())),
        None => log::warn("the icon's notification entry was not found: no balloons"),
    }
    let say = |text: &str| {
        if let Some(balloons) = &balloons
            && !balloons.show("System Audio FX", text)
        {
            log::warn("Windows refused a balloon");
        }
    };
    let shortcuts = Shortcuts::register(app, &say);

    let mut last_refresh = Instant::now();
    let mut last_look = Instant::now();
    let mut interface: Option<Child> = None;
    loop {
        if !pump_messages() {
            return Ok(());
        }
        let mut changed = false;
        while let Ok(id) = clicks.try_recv() {
            let Some(action) = action_for(&id) else {
                continue;
            };
            match app.perform(&action) {
                Ok(Outcome::Done) => {}
                Ok(Outcome::Exit) => return Ok(()),
                Ok(Outcome::Open(folder)) => {
                    if let Err(e) = Command::new("explorer").arg(&folder).spawn() {
                        log::error(&format!("cannot open {}: {e}", folder.display()));
                    }
                }
                Ok(Outcome::OpenUri(uri)) => {
                    // Explorer hands a `ms-settings:` address to the Settings app.
                    if let Err(e) = Command::new("explorer").arg(&uri).spawn() {
                        log::error(&format!("cannot open {uri}: {e}"));
                    }
                }
                Ok(Outcome::Launch(program)) => {
                    // One window: a second click while it is open does nothing.
                    let open = interface
                        .as_mut()
                        .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                    if !open {
                        match Command::new(&program).spawn() {
                            Ok(child) => interface = Some(child),
                            Err(e) => {
                                log::error(&format!("cannot start {}: {e}", program.display()));
                                say("The interface (sfx-ui.exe) is not next to the tray.");
                            }
                        }
                    }
                }
                Err(why) => log::error(&format!("{action:?} failed: {why}")),
            }
            changed = true;
        }
        changed |= shortcuts.handle(app, &say);
        if last_look.elapsed() >= LOOK {
            last_look = Instant::now();
            let lines = app.tick(last_look);
            changed |= !lines.is_empty();
            for line in lines {
                log::info(&line);
            }
            for line in app.install_notices(unix_now()) {
                log::info(&line);
                say(&line);
            }
        }
        if changed || last_refresh.elapsed() >= REFRESH {
            last_refresh = Instant::now();
            refresh(app, &tray, &mut shown);
        }
    }
}

/// The global shortcuts of `tray.json` that Windows accepted (D-62).
struct Shortcuts {
    /// Kept alive: dropping the manager gives the keys back.
    _manager: Option<GlobalHotKeyManager>,
    bound: HashMap<u32, Bound>,
}

impl Shortcuts {
    /// Registers what `tray.json` asks for. What cannot be registered is logged and said in a
    /// balloon; the others work.
    fn register(app: &App, say: &dyn Fn(&str)) -> Self {
        let (wanted, problems) = hotkeys::parse(&app.hotkeys());
        for problem in &problems {
            log::warn(problem);
            say(problem);
        }
        if wanted.is_empty() {
            return Self {
                _manager: None,
                bound: HashMap::new(),
            };
        }
        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => manager,
            Err(error) => {
                log::error(&format!("global shortcuts are off: {error}"));
                return Self {
                    _manager: None,
                    bound: HashMap::new(),
                };
            }
        };
        let mut bound = HashMap::new();
        for entry in wanted {
            match manager.register(entry.hotkey) {
                Ok(()) => {
                    log::info(&format!("shortcut {} is ready", entry.keys));
                    bound.insert(entry.hotkey.id(), entry);
                }
                Err(error) => {
                    let text = format!("shortcut {}: cannot register: {error}", entry.keys);
                    log::error(&text);
                    say(&text);
                }
            }
        }
        Self {
            _manager: Some(manager),
            bound,
        }
    }

    /// Does what the pressed shortcuts mean. `true` when something was applied (the menu may
    /// have to change).
    fn handle(&self, app: &App, say: &dyn Fn(&str)) -> bool {
        let mut applied = false;
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if event.state != HotKeyState::Pressed {
                continue;
            }
            let Some(entry) = self.bound.get(&event.id) else {
                continue;
            };
            match app.press(&entry.command, entry.device.as_deref()) {
                Ok(done) => {
                    log::info(&format!("shortcut {}: {done}", entry.keys));
                    say(&done);
                    applied = true;
                }
                Err(why) => {
                    let text = format!("shortcut {}: {why}", entry.keys);
                    log::error(&text);
                    say(&text);
                }
            }
        }
        applied
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Rebuilds the menu when what it should show is not what it shows.
fn refresh(app: &App, tray: &TrayIcon, shown: &mut MenuModel) {
    let model = app.model();
    if model == *shown {
        return;
    }
    match build_menu(&model) {
        Ok(menu) => {
            tray.set_menu(Some(Box::new(menu)));
            *shown = model;
        }
        Err(e) => log::error(&format!("cannot rebuild the menu: {e}")),
    }
}

fn build_menu(model: &MenuModel) -> Result<Menu, tray_icon::menu::Error> {
    let menu = Menu::new();
    match &model.presets {
        Presets::Flat(presets) => {
            if presets.is_empty() {
                menu.append(&MenuItem::new("(no presets)", false, None))?;
            }
            for preset in presets {
                menu.append(&preset_item(None, preset))?;
            }
        }
        Presets::PerDevice(devices) => {
            for device in devices {
                let submenu = Submenu::new(device.label(), true);
                if device.presets.is_empty() {
                    submenu.append(&MenuItem::new("(no presets)", false, None))?;
                }
                for preset in &device.presets {
                    submenu.append(&preset_item(Some(&device.id), preset))?;
                }
                menu.append(&submenu)?;
            }
        }
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(
        OPEN_INTERFACE_ID,
        "Open interface",
        true,
        None,
    ))?;
    menu.append(&MenuItem::with_id(
        OPEN_FOLDER_ID,
        "Open presets folder",
        true,
        None,
    ))?;
    menu.append(&MenuItem::with_id(
        OPEN_SOUND_SETTINGS_ID,
        "Open sound settings",
        true,
        None,
    ))?;
    menu.append(&CheckMenuItem::with_id(
        AUTOSTART_ID,
        "Start with Windows",
        true,
        model.autostart,
        None,
    ))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(EXIT_ID, "Exit", true, None))?;
    Ok(menu)
}

fn preset_item(device: Option<&str>, preset: &PresetItem) -> CheckMenuItem {
    CheckMenuItem::with_id(
        preset_id(device, &preset.name),
        &preset.name,
        true,
        preset.current,
        None,
    )
}

/// Waits a little for input, then hands every waiting window message to its window (the icon's
/// hidden window and its menu live on this thread). `false` when the loop was told to quit.
fn pump_messages() -> bool {
    // SAFETY: no handles are waited for, only the message queue of this thread.
    let _ = unsafe { MsgWaitForMultipleObjects(None::<&[HANDLE]>, false, TICK_MS, QS_ALLINPUT) };
    let mut message = MSG::default();
    // SAFETY: `message` is a valid out-pointer; the calls run on the thread that owns the
    // windows, which is where `PeekMessageW` looks.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}
