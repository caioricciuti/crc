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
            flows: settings
                .phone_flows
                .then(crate::flow::store::default_dir)
                .flatten(),
            agent_home: crate::platform::home().map(|home| home.join(".claude")),
            workspaces: Some(support.join("agents/workspaces")),
        })
    };
    Some(started().map_err(|e| format!("Phone access could not start on port {port}: {e}")))
}

/// The tunnel `settings` asks for, which brings `phone_host` to `server`,
/// or why there is none, in words for the status line. `None` when no
/// tunnel is asked for. Started once, as the server is, and kept open for
/// as long as it is held. Without a listener of its own to forward to
/// there is no tunnel: never one to `phone_port`, where a local name is
/// served without the proxy's secret.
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
        let args = tunnel_args(settings, server, &key)?;
        Ok(Tunnel::start(
            crate::platform::remote::program(),
            args,
            &support,
        ))
    };
    Some(started().map_err(|e: std::io::Error| format!("Phone tunnel could not start: {e}")))
}

/// The arguments of the ssh that forwards to the listener `server` opens
/// for it.
fn tunnel_args(
    settings: &Settings,
    server: &crate::phone::Server,
    key: &std::path::Path,
) -> std::io::Result<Vec<String>> {
    let port = server
        .listen_for_tunnel()
        .map_err(|e| std::io::Error::other(format!("no port here to forward to: {e}")))?;
    Ok(tunnel::args(
        key,
        &settings.phone_tunnel,
        settings.phone_tunnel_port,
        port,
    ))
}

/// What the person at the computer had of the terminal before a session
/// was started for the phone, to be given back once it runs.
struct Before {
    open: bool,
    focus: bool,
    /// The session with the keyboard, when there was one.
    shown: Option<crate::platform::terminal::PaneId>,
    /// Every workspace's panes: the new session takes a pane of its own
    /// workspace's when it is shown.
    layouts: Vec<crate::platform::terminal::Panes>,
    /// The sessions there were, to tell the new one from.
    tabs: Vec<crate::platform::terminal::PaneId>,
    selected: Option<String>,
}

impl EditorView {
    /// Has the phone server wake this window when a client asks for what
    /// only the window can do. Once, when the view is there to be woken.
    pub(super) fn phone_listen(&self) {
        let wake = self.wake(EditorView::poll_phone);
        if let Some(state) = self.state()
            && let Some(server) = &state.phone
        {
            server.on_request(wake);
        }
    }

    /// Answers what the phone server's clients asked of the window. From
    /// its wake, and by the frame, which takes what a wake left while the
    /// state was busy.
    pub(super) fn poll_phone(&self) {
        let requests = {
            let Some(state) = self.state() else {
                // Busy: the next wake or frame tries again.
                self.resume_display_link();
                return;
            };
            match &state.phone {
                Some(server) => server.take_requests(),
                None => return,
            }
        };
        for request in requests {
            let crate::phone::Request::New {
                workspace,
                kind,
                reply,
            } = request;
            // A client that stopped waiting hears nothing; the session,
            // if one started, is in its list all the same.
            let _ = reply.send(self.phone_new_session(&workspace, kind));
        }
    }

    /// A session of `kind` started for the phone in the workspace `key`:
    /// the id it is held under, or why there is none, in words for the
    /// client. The folder is the one the list has for that workspace and
    /// the command is the one New Claude Session runs, or the login shell
    /// of a new terminal; a workspace on a host is not one to start in.
    /// Its record says the phone started it, so the phone is offered it
    /// even as a plain terminal. Whoever is at the computer keeps what
    /// they had: the session with the keyboard, its panes, the panel open
    /// or shut, the selected workspace. The new one is a tab of its own
    /// workspace's strip.
    pub(super) fn phone_new_session(
        &self,
        key: &str,
        kind: crate::phone::Kind,
    ) -> Result<String, String> {
        let busy = || "crc is busy".to_owned();
        let (dir, before) = {
            let state = self.state().ok_or_else(busy)?;
            let task = state
                .agents
                .tasks
                .iter()
                .find(|task| task.host.is_none() && task.id() == key);
            let Some(task) = task else {
                return Err(if state.agents.listed() {
                    "no such workspace".to_owned()
                } else {
                    "the workspaces are not read yet".to_owned()
                });
            };
            let terminal = &state.terminal;
            let before = Before {
                open: terminal.open,
                focus: terminal.focus,
                shown: terminal.active_tab().map(|tab| tab.view.id),
                layouts: terminal.layouts.clone(),
                tabs: terminal.tabs.iter().map(|tab| tab.view.id).collect(),
                selected: state.agents.selected.clone(),
            };
            (task.dir(), before)
        };
        if !dir.is_dir() {
            return Err("the workspace's folder is not there".to_owned());
        }
        // No frame while the new session has the keyboard: what is drawn
        // next is the terminal as it was, with one tab more.
        self.ivars().holding_frame.set(true);
        let claude = kind == crate::phone::Kind::Agent;
        self.spawn_terminal_into(claude, Some(&dir), Some(key.to_owned()));
        self.ivars().holding_frame.set(false);
        let started = {
            let mut state = self.state_mut().ok_or_else(busy)?;
            // The spawn adds its tab at the end, or none at all.
            let started = state
                .terminal
                .tabs
                .last()
                .filter(|tab| !before.tabs.contains(&tab.view.id))
                .map(|tab| tab.held.clone());
            if started.is_some() {
                // The session that had the keyboard has it again, in the
                // pane it was in; with none before, the new one is all
                // there is to show.
                if let Some(at) = before.shown.and_then(|id| state.terminal.index_of(id)) {
                    state.terminal.layouts = before.layouts;
                    state.terminal.active = at;
                    state.terminal.settle();
                }
                if before.selected.is_some() {
                    state.agents.selected = before.selected;
                }
            }
            state.terminal.open = before.open;
            state.terminal.focus = before.focus;
            started
        };
        self.after_terminal_layout();
        match started {
            Some(Some(held)) => {
                // Before the client hears of it: its next list has it.
                if let Some(dir) = crate::term::hold::dir() {
                    crate::term::hold::set_phone(&dir, &held);
                }
                Ok(held)
            }
            // It runs in this window alone, where the phone cannot look.
            Some(None) => Err("the session could not be kept for the phone".to_owned()),
            None => Err("the session could not start".to_owned()),
        }
    }

    /// The self-test's `phone-new N` and `phone-new N shell`: a session
    /// of `kind` asked for as the phone server's client would, in the Nth
    /// workspace of the list (from 1), with the answer on the status
    /// line. A test instance has no server; this is its path.
    pub(super) fn selftest_phone_new(&self, number: usize, kind: crate::phone::Kind) {
        let key = self.state().and_then(|state| {
            let task = state.agents.tasks.get(number.checked_sub(1)?)?;
            Some(task.id())
        });
        let Some(key) = key else {
            eprintln!("selftest: no workspace {number}");
            return;
        };
        let said = match self.phone_new_session(&key, kind) {
            Ok(_) => "phone: started".to_owned(),
            Err(why) => format!("phone: refused: {why}"),
        };
        if let Some(mut state) = self.state_mut() {
            state.say(layout::Feedback::Info, said);
        }
        self.request_redraw();
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tunnel_forwards_to_its_own_listener_and_not_to_the_phone_port() {
        let server = crate::phone::Server::start(crate::phone::Config {
            port: 0,
            token: "0123456789abcdef0123456789abcdef".into(),
            hosts: vec!["phone.example.org".into()],
            proxy_secret: Some("fedcba9876543210fedcba9876543210".into()),
            held: std::path::PathBuf::from("/nonexistent"),
            shells: false,
            flows: None,
            agent_home: None,
            workspaces: None,
        })
        .unwrap();
        let settings = Settings {
            phone_tunnel: "tunnel@example.org".into(),
            phone_tunnel_port: 47800,
            ..Settings::default()
        };
        let args = tunnel_args(&settings, &server, std::path::Path::new("/key")).unwrap();
        let own = server.listen_for_tunnel().unwrap();
        assert_ne!(own, server.port());
        let at = args.iter().position(|arg| arg == "-R").unwrap();
        assert_eq!(args[at + 1], format!("127.0.0.1:47800:127.0.0.1:{own}"));
    }
}
