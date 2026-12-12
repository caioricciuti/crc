//! Phone access in the window: the server started at launch, and the link
//! that pairs a browser with it.

use super::*;
use crate::platform::settings::Settings;

/// The server `settings` asks for, or why it could not start, in words for
/// the status line. `None` when phone access is off, and in a test
/// instance, which must not listen on the Mac it runs on. Started once:
/// a change to the settings takes effect when crc is started again.
pub(super) fn start(settings: &Settings) -> Option<Result<crate::phone::Server, String>> {
    if !settings.phone || std::env::var_os("CRC_SELFTEST").is_some() {
        return None;
    }
    let port = settings.phone_port;
    let started = || {
        let no_home = || std::io::Error::other("no home directory");
        let support = crate::platform::app_support().ok_or_else(no_home)?;
        let held = crate::term::hold::dir().ok_or_else(no_home)?;
        // Only a public name has a proxy in front of it to present one.
        let proxy_secret = if settings.phone_host.is_empty() {
            None
        } else {
            Some(crate::phone::proxy_secret(&support)?)
        };
        crate::phone::Server::start(crate::phone::Config {
            port,
            token: crate::phone::token(&support)?,
            hosts: Some(settings.phone_host.clone())
                .filter(|host| !host.is_empty())
                .into_iter()
                .collect(),
            proxy_secret,
            held,
            shells: settings.phone_shells,
            agent_home: crate::platform::home().map(|home| home.join(".claude")),
            workspaces: Some(support.join("agents/workspaces")),
        })
    };
    Some(started().map_err(|e| format!("Phone access could not start on port {port}: {e}")))
}

impl EditorView {
    /// View > Copy Phone Pairing Link: the address that pairs a browser
    /// with the server, token included, on the clipboard.
    pub(super) fn copy_phone_pairing_link(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        let Some(link) = state.phone.as_ref().map(crate::phone::Server::link) else {
            return;
        };
        clipboard::write_text(&link);
        state.say(layout::Feedback::Success, "Phone pairing link copied");
        drop(state);
        self.request_redraw();
    }
}
