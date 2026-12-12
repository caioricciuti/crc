//! Phone access in the window: the server started at launch, the tunnel
//! that brings its public name to it, and the link that pairs a browser
//! with it.

use super::*;
use crate::phone::tunnel::{self, Tunnel};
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

/// The tunnel `settings` asks for, which brings `phone_host` to `server`,
/// or why there is none, in words for the status line. `None` when no
/// tunnel is asked for. Started once, as the server is, and kept open for
/// as long as it is held.
pub(super) fn start_tunnel(
    settings: &Settings,
    server: &crate::phone::Server,
) -> Option<Result<Tunnel, String>> {
    if settings.phone_tunnel.is_empty() {
        return None;
    }
    // Without a public name the server refuses what comes through it.
    if settings.phone_host.is_empty() {
        return Some(Err(
            "phone_tunnel needs phone_host: the name the tunnel serves the page under".to_owned(),
        ));
    }
    let started = || {
        let no_home = || std::io::Error::other("no home directory");
        let support = crate::platform::app_support().ok_or_else(no_home)?;
        let key = tunnel::key(&support)?;
        let args = tunnel::args(
            &key,
            &settings.phone_tunnel,
            settings.phone_tunnel_port,
            server.port(),
        );
        Ok(Tunnel::start(
            crate::platform::remote::program(),
            args,
            &support,
        ))
    };
    Some(started().map_err(|e: std::io::Error| format!("Phone tunnel could not start: {e}")))
}

impl EditorView {
    /// View > Copy Phone Pairing Link: the address that pairs a browser
    /// with the server, token included, on the clipboard. A tunnel that
    /// is not up is said with it: the link opens nothing until it is.
    pub(super) fn copy_phone_pairing_link(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        let Some(link) = state.phone.as_ref().map(crate::phone::Server::link) else {
            return;
        };
        clipboard::write_text(&link);
        match state.phone_tunnel.as_ref().map(Tunnel::state) {
            None | Some(tunnel::State::Up) => {
                state.say(layout::Feedback::Success, "Phone pairing link copied");
            }
            Some(tunnel::State::Starting) => state.say(
                layout::Feedback::Info,
                "Phone pairing link copied; the tunnel is still connecting",
            ),
            Some(tunnel::State::Down(why)) => state.say(
                layout::Feedback::Failure,
                format!("Phone pairing link copied; the tunnel is not up: {why}"),
            ),
        }
        drop(state);
        self.request_redraw();
    }
}
