//! Shared clipboard (text) over the CLIPRDR static channel ([MS-RDPECLIP]).
//!
//! IronRDP calls the backend from inside `ActiveStage::process`, where the channel
//! itself can't be reached, so the backend only records what happened. The session
//! thread then acts on it with `drain` and sends the resulting frames.

use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_cliprdr::CliprdrClient;
use ironrdp_session::ActiveStage;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
enum Event {
    /// The channel is starting (or the server asks again): announce what we hold.
    Announce,
    /// The remote side copied something; this format holds its text.
    RemoteCopy(ClipboardFormatId),
    /// The remote side's text arrived.
    RemoteText(String),
    /// The remote side pastes: send our text in this format.
    Request(ClipboardFormatId),
}

#[derive(Debug, Default)]
struct State {
    events: Vec<Event>,
    /// The text last copied on this device (what the remote side may paste).
    local: Option<String>,
    /// The format of the remote text we asked for (responses don't say).
    asked: Option<ClipboardFormatId>,
}

/// The session's handle on the clipboard state; the backend shares it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Clipboard(Arc<Mutex<State>>);

impl Clipboard {
    pub(crate) fn channel(&self) -> CliprdrClient {
        CliprdrClient::new(Box::new(Backend(self.clone())))
    }

    /// Text copied on this device: offer it to the remote side.
    pub(crate) fn set_local(&self, text: String) {
        let mut s = self.0.lock().unwrap();
        s.local = Some(text);
        s.events.push(Event::Announce);
    }

    /// Acts on what the channel reported. Returns frames to send; remote text goes to `on_text`.
    pub(crate) fn drain(&self, stage: &mut ActiveStage, mut on_text: impl FnMut(String)) -> Result<Vec<Vec<u8>>, String> {
        let (events, local) = {
            let mut s = self.0.lock().unwrap();
            (std::mem::take(&mut s.events), s.local.clone())
        };
        let mut frames = Vec::new();
        for e in events {
            if let Event::RemoteText(t) = e {
                on_text(t);
                continue;
            }
            let Some(cliprdr) = stage.get_svc_processor_mut::<CliprdrClient>() else { return Ok(frames) };
            let msgs = match e {
                Event::Announce => {
                    let formats = if local.is_some() {
                        vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT), ClipboardFormat::new(ClipboardFormatId::CF_TEXT)]
                    } else {
                        vec![]
                    };
                    cliprdr.initiate_copy(&formats)
                }
                Event::RemoteCopy(f) if cliprdr.is_ready() => {
                    self.0.lock().unwrap().asked = Some(f);
                    cliprdr.initiate_paste(f)
                }
                Event::Request(f) if cliprdr.is_ready() => {
                    let rsp = match (&local, f) {
                        (Some(t), ClipboardFormatId::CF_UNICODETEXT) => OwnedFormatDataResponse::new_unicode_string(t),
                        (Some(t), ClipboardFormatId::CF_TEXT) => OwnedFormatDataResponse::new_string(t),
                        _ => OwnedFormatDataResponse::new_error(),
                    };
                    cliprdr.submit_format_data(rsp)
                }
                _ => continue,
            }
            .map_err(|e| format!("clipboard: {e}"))?;
            frames.push(stage.process_svc_processor_messages(msgs).map_err(|e| format!("clipboard: {e}"))?);
        }
        Ok(frames)
    }

    fn push(&self, e: Event) {
        self.0.lock().unwrap().events.push(e);
    }
}

#[derive(Debug)]
struct Backend(Clipboard);

impl ironrdp_core::AsAny for Backend {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        ".cliprdr"
    }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::empty()
    }
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) {
        self.0.push(Event::Announce);
    }
    fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        let has = |id| formats.iter().any(|f| f.id == id);
        if has(ClipboardFormatId::CF_UNICODETEXT) {
            self.0.push(Event::RemoteCopy(ClipboardFormatId::CF_UNICODETEXT));
        } else if has(ClipboardFormatId::CF_TEXT) {
            self.0.push(Event::RemoteCopy(ClipboardFormatId::CF_TEXT));
        }
    }
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.0.push(Event::Request(request.format));
    }
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() {
            return;
        }
        let asked = self.0.0.lock().unwrap().asked.take();
        let text = match asked {
            Some(ClipboardFormatId::CF_TEXT) => response.to_string(),
            _ => response.to_unicode_string(),
        };
        if let Ok(t) = text {
            self.0.push(Event::RemoteText(t));
        }
    }
    fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}
