//! Clipboard for a Mac over VNC.
//!
//! macOS Screen Sharing ignores VNC's clipboard messages, so for a Mac the
//! clipboard goes over the SSH side channel instead: `pbcopy` when text is
//! copied on this device (a paste waits for it), `pbpaste` shortly after a
//! copy or cut on the Mac. Commands, limits and timings are the ones the Apple
//! client used before this moved into the core.

use crate::DesktopOutput;
use crate::remote::SideChannel;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a paste (and the keys after it) waits for `pbcopy` to finish.
pub(crate) const PASTE_WAIT: Duration = Duration::from_secs(3);
/// How long after Cmd+C / Cmd+X the Mac's clipboard is read.
pub(crate) const COPY_PULL_DELAY: Duration = Duration::from_millis(500);
/// Clipboard text is only sent when its base64 form is shorter than this.
pub(crate) const MAX_CLIPBOARD_BASE64: usize = 400_000;
/// Reads the Mac's clipboard.
pub(crate) const PBPASTE_COMMAND: &str = "LANG=en_US.UTF-8 pbpaste 2>/dev/null";

const HID_C: u16 = 0x06;
const HID_X: u16 = 0x1B;
const HID_V: u16 = 0x19;
const HID_LEFT_CONTROL: u16 = 0xE0;
const HID_LEFT_COMMAND: u16 = 0xE3;
const HID_RIGHT_CONTROL: u16 = 0xE4;
const HID_RIGHT_COMMAND: u16 = 0xE7;

/// Something the person should know about the desktop session; the client words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DesktopNotice {
    /// Copy and paste with a Mac goes over SSH, and that needs Remote Login.
    MacClipboardNeedsRemoteLogin,
}

/// The command that puts `text` on the Mac's clipboard.
pub(crate) fn pbcopy_command(base64_text: &str) -> String {
    format!("printf %s '{base64_text}' | base64 -D | LANG=en_US.UTF-8 pbcopy")
}

/// Standard base64 with padding, no line breaks (as Foundation's `base64EncodedString()`).
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Where keys go once they are let through.
pub(crate) trait KeySink: Send + Sync {
    fn key(&self, hid_usage: u16, text: Option<String>, down: bool);
}

/// Waits used by `MacClipboard`; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timings {
    pub paste_wait: Duration,
    pub copy_pull_delay: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Timings { paste_wait: PASTE_WAIT, copy_pull_delay: COPY_PULL_DELAY }
    }
}

struct HeldKey {
    hid: u16,
    text: Option<String>,
    down: bool,
}

#[derive(Default)]
struct State {
    /// `pbcopy` runs not finished yet.
    pushing: usize,
    /// Keys held back until the clipboard has reached the Mac (a paste waits for it).
    held: Option<Vec<HeldKey>>,
    hold_id: u64,
    command_down: bool,
    control_down: bool,
}

/// Clipboard and key handling for one Mac desktop session.
pub(crate) struct MacClipboard {
    side_channel: Option<Arc<dyn SideChannel>>,
    keys: Arc<dyn KeySink>,
    output: Arc<dyn DesktopOutput>,
    timings: Timings,
    state: Mutex<State>,
    notice_shown: AtomicBool,
}

impl MacClipboard {
    pub(crate) fn new(
        side_channel: Option<Arc<dyn SideChannel>>,
        keys: Arc<dyn KeySink>,
        output: Arc<dyn DesktopOutput>,
        timings: Timings,
    ) -> Arc<Self> {
        Arc::new(MacClipboard { side_channel, keys, output, timings, state: Mutex::new(State::default()), notice_shown: AtomicBool::new(false) })
    }

    /// Starts `pbcopy` in the background and returns at once.
    pub(crate) fn set_clipboard(self: &Arc<Self>, text: String) {
        let Some(side_channel) = self.side_channel.clone() else {
            self.needs_remote_login();
            return;
        };
        let encoded = base64(text.as_bytes());
        if encoded.len() >= MAX_CLIPBOARD_BASE64 {
            return;
        }
        self.state.lock().unwrap().pushing += 1;
        let this = self.clone();
        std::thread::spawn(move || {
            if side_channel.run(&pbcopy_command(&encoded)).is_err() {
                this.needs_remote_login();
            }
            let mut st = this.state.lock().unwrap();
            st.pushing -= 1;
            if st.pushing == 0 {
                this.release_held(&mut st);
            }
        });
    }

    /// Every key goes through here (HID usage page 7).
    pub(crate) fn key(self: &Arc<Self>, hid: u16, text: Option<String>, down: bool) {
        let mut st = self.state.lock().unwrap();
        if let Some(held) = st.held.as_mut() {
            held.push(HeldKey { hid, text, down });
            return;
        }
        let shortcut = st.command_down || st.control_down;
        if down && hid == HID_V && shortcut && st.pushing > 0 {
            // Paste: wait until the Mac's clipboard has what was just copied here.
            st.held = Some(vec![HeldKey { hid, text, down }]);
            st.hold_id += 1;
            let id = st.hold_id;
            let this = self.clone();
            std::thread::spawn(move || {
                std::thread::sleep(this.timings.paste_wait);
                let mut st = this.state.lock().unwrap();
                if st.hold_id == id {
                    this.release_held(&mut st);
                }
            });
            return;
        }
        self.forward(&mut st, hid, text, down);
        // Copy or cut on the Mac: bring its clipboard here once it has changed.
        if down && (hid == HID_C || hid == HID_X) && st.command_down {
            let this = self.clone();
            std::thread::spawn(move || {
                std::thread::sleep(this.timings.copy_pull_delay);
                this.pull();
            });
        }
    }

    fn forward(&self, st: &mut State, hid: u16, text: Option<String>, down: bool) {
        match hid {
            HID_LEFT_COMMAND | HID_RIGHT_COMMAND => st.command_down = down,
            HID_LEFT_CONTROL | HID_RIGHT_CONTROL => st.control_down = down,
            _ => {}
        }
        self.keys.key(hid, text, down);
    }

    fn release_held(&self, st: &mut State) {
        let Some(keys) = st.held.take() else { return };
        for k in keys {
            self.forward(st, k.hid, k.text, k.down);
        }
    }

    fn pull(&self) {
        let Some(side_channel) = &self.side_channel else { return };
        if let Ok(text) = side_channel.run(PBPASTE_COMMAND)
            && !text.is_empty()
        {
            self.output.clipboard(text);
        }
    }

    fn needs_remote_login(&self) {
        if !self.notice_shown.swap(true, Ordering::SeqCst) {
            self.output.notice(DesktopNotice::MacClipboardNeedsRemoteLogin);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_foundation() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
            ("hei på deg", "aGVpIHDDpSBkZWc="),
            ("it's\n", "aXQncwo="),
        ];
        for (text, expected) in cases {
            assert_eq!(base64(text.as_bytes()), expected, "case: {text:?}");
        }
    }

    #[test]
    fn commands_are_unchanged() {
        assert_eq!(pbcopy_command("aGk="), "printf %s 'aGk=' | base64 -D | LANG=en_US.UTF-8 pbcopy");
        assert_eq!(PBPASTE_COMMAND, "LANG=en_US.UTF-8 pbpaste 2>/dev/null");
        assert_eq!(PASTE_WAIT, Duration::from_secs(3));
        assert_eq!(COPY_PULL_DELAY, Duration::from_millis(500));
        assert_eq!(MAX_CLIPBOARD_BASE64, 400_000);
    }
}
