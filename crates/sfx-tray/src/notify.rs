//! Balloon notifications (D-62): `tray-icon` has no API for them, so they are sent to the
//! icon's own notification entry with `Shell_NotifyIconW`. Windows 11 shows them as toasts.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIF_INFO, NIIF_INFO, NIIF_NOSOUND, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};

/// The icon's entry could be at most this many ids in: `tray-icon` numbers its icons from 1 with
/// a process-wide counter and does not say which one it gave.
const MAX_ID_TRIED: u32 = 8;

#[derive(Debug, Clone, Copy)]
pub struct Balloons {
    window: HWND,
    id: u32,
}

impl Balloons {
    /// Finds out which id the icon has by asking Windows to modify each candidate with an empty
    /// balloon, which changes nothing. `None` when none answers: notifications are then off.
    pub fn find(window: isize) -> Option<Self> {
        let window = HWND(window as *mut _);
        (1..=MAX_ID_TRIED)
            .find(|&id| send(window, id, "", ""))
            .map(|id| Self { window, id })
    }

    /// Shows a balloon with the title and the text (cut to what Windows allows). `false` when
    /// Windows refused it.
    pub fn show(&self, title: &str, text: &str) -> bool {
        send(self.window, self.id, title, text)
    }

    pub fn id(&self) -> u32 {
        self.id
    }
}

fn send(window: HWND, id: u32, title: &str, text: &str) -> bool {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: id,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO | NIIF_NOSOUND,
        ..Default::default()
    };
    fill(&mut data.szInfoTitle, title);
    fill(&mut data.szInfo, text);
    // SAFETY: `data` is fully initialised, its size is the struct's, and `window` is the icon's
    // own window handle; Windows only reads the structure during the call.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
}

/// Copies `text` into a fixed wide buffer, leaving room for the closing NUL.
fn fill(buffer: &mut [u16], text: &str) {
    let room = buffer.len().saturating_sub(1);
    let mut written = 0;
    for (slot, unit) in buffer.iter_mut().zip(text.encode_utf16().take(room)) {
        *slot = unit;
        written += 1;
    }
    if let Some(end) = buffer.get_mut(written) {
        *end = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_copied_with_a_closing_nul_and_cut_to_fit() {
        let mut small = [9_u16; 4];
        fill(&mut small, "ab");
        assert_eq!(small, [97, 98, 0, 9]);
        fill(&mut small, "abcdef");
        assert_eq!(small, [97, 98, 99, 0]);
        fill(&mut small, "");
        assert_eq!(small[0], 0);
    }

    #[test]
    fn a_window_that_is_not_an_icon_has_no_balloons() {
        assert!(Balloons::find(0).is_none());
    }
}
