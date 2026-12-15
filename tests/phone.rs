//! The phone server against real session helpers: who is let in, what a
//! client sees of a session, and that what it types runs.

use crc::json::{self, Value};
use crc::phone::{Config, Kind, Server};
use crc::term::hold::{self, Frame, Spec};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// The name a tunnel serves the server under, and what its proxy presents.
const PUBLIC: &str = "phone.example.org";
const SECRET: &str = "fedcba9876543210fedcba9876543210";
const LIMIT: Duration = Duration::from_secs(20);

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("crc-phone-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn shell_spec(dir: &Path) -> Spec {
    Spec {
        program: "/bin/sh".into(),
        cwd: "/".into(),
        env: vec![("PS1".into(), "$ ".into())],
        cols: 40,
        rows: 6,
        title: "shell".into(),
        project: "/somewhere/garden".into(),
        workspace: "plants".into(),
        review: dir.join("review"),
        ..Spec::default()
    }
}

fn server(held: &Path, shells: bool) -> Server {
    Server::start(Config {
        port: 0,
        token: TOKEN.into(),
        hosts: vec![PUBLIC.into()],
        proxy_secret: Some(SECRET.into()),
        held: held.to_path_buf(),
        shells,
        flows: None,
        agent_home: Some(held.join("agent")),
        workspaces: Some(held.join("workspaces")),
    })
    .expect("the server starts")
}

/// The header a proxy adds, as a line of a request; nothing without one.
fn proxy_line(secret: Option<&str>) -> String {
    secret.map_or(String::new(), |s| format!("X-Crc-Proxy-Secret: {s}\r\n"))
}

/// A request sent, with `secret` as a proxy would add it, and everything
/// answered until the server closes.
fn get(port: u16, target: &str, host: &str, secret: Option<&str>) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connects");
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    let proxy = proxy_line(secret);
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {host}\r\n{proxy}\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer
}

/// A WebSocket client: enough of one to talk to the server.
struct Client {
    stream: TcpStream,
}

impl Client {
    /// Asks for the WebSocket as a page at `origin` would, with `secret`
    /// as a proxy would add it; the status line if it is refused.
    fn ask(
        port: u16,
        host: &str,
        origin: Option<&str>,
        secret: Option<&str>,
    ) -> Result<Client, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connects");
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        let origin = origin.map_or(String::new(), |o| format!("Origin: {o}\r\n"));
        let proxy = proxy_line(secret);
        write!(
            stream,
            "GET /ws HTTP/1.1\r\nHost: {host}\r\n{origin}{proxy}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read_exact(&mut byte).is_err() {
                break;
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let status = head.lines().next().unwrap_or("").to_owned();
        if status.contains(" 101 ") {
            Ok(Client { stream })
        } else {
            Err(status)
        }
    }

    /// Connected from the server's own page, and let in with the token.
    fn paired(port: u16) -> Client {
        let host = format!("127.0.0.1:{port}");
        let client =
            Client::ask(port, &host, Some(&format!("http://{host}")), None).expect("upgraded");
        client.let_in()
    }

    /// Gives the token, and is let in.
    fn let_in(mut self) -> Client {
        self.say(&format!(r#"{{"token":"{TOKEN}"}}"#));
        let ready = self.hear().expect("let in");
        assert_eq!(ready.get("ready"), Some(&Value::Bool(true)));
        self
    }

    fn say(&mut self, text: &str) {
        let mask = [7u8, 11, 13, 17];
        let mut frame = vec![0x81];
        let len = text.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(text.bytes().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame).unwrap();
    }

    /// The next message, or `None` once the server has closed.
    fn hear(&mut self) -> Option<Value> {
        let mut head = [0u8; 2];
        self.stream.read_exact(&mut head).ok()?;
        let len = match head[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                self.stream.read_exact(&mut b).ok()?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                self.stream.read_exact(&mut b).ok()?;
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut payload = vec![0u8; len];
        self.stream.read_exact(&mut payload).ok()?;
        if head[0] & 0x0F != 0x1 {
            return None;
        }
        json::parse(&String::from_utf8(payload).ok()?).ok()
    }

    /// Screens until one shows `text`; the last screen seen otherwise.
    fn see(&mut self, text: &str) -> String {
        let deadline = Instant::now() + LIMIT;
        let mut last = String::new();
        while Instant::now() < deadline {
            let Some(message) = self.hear() else {
                break;
            };
            if let Some(screen) = message.path("screen.text").and_then(Value::as_str) {
                last = screen.to_owned();
                if last.contains(text) {
                    break;
                }
            }
        }
        last
    }

    fn sessions(&mut self) -> Vec<Value> {
        self.say(r#"{"op":"list"}"#);
        loop {
            let message = self.hear().expect("a list");
            if let Some(list) = message.get("sessions").and_then(Value::as_array) {
                return list.to_vec();
            }
        }
    }
}

fn end(socket: &mut std::os::unix::net::UnixStream, dir: &Path) {
    hold::send(socket, &Frame::Kill).unwrap();
    while !matches!(hold::receive(socket), Ok(Frame::Exited(_)) | Err(_)) {}
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_page_is_served_only_by_a_name_the_server_answers_to() {
    let dir = scratch("page");
    let server = server(&dir, false);
    let port = server.port();
    for (host, secret) in [
        (format!("127.0.0.1:{port}"), None),
        (format!("localhost:{port}"), None),
        (PUBLIC.to_owned(), Some(SECRET)),
    ] {
        let answer = get(port, "/", &host, secret);
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{host}: {answer}");
        assert!(answer.contains("<!doctype html>"), "{host}");
        assert!(answer.contains("frame-ancestors 'none'"), "{host}");
        assert!(!answer.contains(TOKEN), "the page holds no secret");
        assert!(!answer.contains(SECRET), "nor the proxy's");
    }
    // Another name for this machine, as a page elsewhere would use to aim
    // a browser here. What a proxy presents does not make it one of ours.
    for host in ["evil.example.org", "127.0.0.1:1", "localhost"] {
        for secret in [None, Some(SECRET)] {
            let answer = get(port, "/", host, secret);
            assert!(answer.starts_with("HTTP/1.1 403"), "{host}: {answer}");
        }
    }
    let answer = get(port, "/held", &format!("127.0.0.1:{port}"), None);
    assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_its_own_page_with_the_token_is_let_in() {
    let dir = scratch("door");
    let server = server(&dir, true);
    let port = server.port();
    let host = format!("127.0.0.1:{port}");
    let own = format!("http://{host}");

    // A page of another site, or no page at all.
    for origin in [Some("https://evil.example.org"), Some("null"), None] {
        let refused = Client::ask(port, &host, origin, None)
            .err()
            .expect("refused");
        assert!(refused.contains("403"), "{origin:?}: {refused}");
    }
    // The tunnel's name is the server's too, through its proxy.
    let public = format!("https://{PUBLIC}");
    assert!(Client::ask(port, PUBLIC, Some(&public), Some(SECRET)).is_ok());

    // The wrong token, a token of another length, and something asked
    // before any token: closed, and nothing said.
    for first in [
        r#"{"token":"0123456789abcdef0123456789abcdeX"}"#,
        r#"{"token":""}"#,
        r#"{"op":"list"}"#,
        "not json",
    ] {
        let mut client = Client::ask(port, &host, Some(&own), None).expect("upgraded");
        client.say(first);
        client.say(r#"{"op":"list"}"#);
        assert_eq!(client.hear(), None, "{first}");
    }

    // The token: let in, and an empty list is a list.
    let mut client = Client::paired(port);
    assert!(client.sessions().is_empty());
    // Something it does not know ends the connection.
    client.say(r#"{"op":"resize","cols":1}"#);
    assert_eq!(client.hear(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_public_name_is_served_only_through_its_proxy() {
    let dir = scratch("proxy");
    let server = server(&dir, false);
    let port = server.port();
    let public = format!("https://{PUBLIC}");

    // The page: not without what the proxy adds, nor with something else
    // of the same length, of another length, or nothing in it.
    let longer = format!("{SECRET}0");
    for wrong in [
        None,
        Some("fedcba9876543210fedcba987654321X"),
        Some(&SECRET[..31]),
        Some(longer.as_str()),
        Some(TOKEN),
        Some(""),
    ] {
        let answer = get(port, "/", PUBLIC, wrong);
        assert!(answer.starts_with("HTTP/1.1 403"), "{wrong:?}: {answer}");
        assert!(!answer.contains("<!doctype html>"), "{wrong:?}");
        // The socket no more than the page, from the right page or not.
        let refused = Client::ask(port, PUBLIC, Some(&public), wrong)
            .err()
            .expect("refused");
        assert!(refused.contains("403"), "{wrong:?}: {refused}");
    }
    // However the name is written, it is the public one.
    let answer = get(port, "/", "Phone.Example.Org", None);
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let answer = get(port, "/", "Phone.Example.Org", Some(SECRET));
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    // The secret given twice, once wrongly, is not the proxy's doing.
    let twice = format!("{SECRET}\r\nX-Crc-Proxy-Secret: {TOKEN}");
    let answer = get(port, "/", PUBLIC, Some(&twice));
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");

    // Through the proxy: the page, and the socket, where the token is
    // still asked for and still lets in.
    let answer = get(port, "/", PUBLIC, Some(SECRET));
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    assert!(answer.contains("<!doctype html>"));
    let mut client = Client::ask(port, PUBLIC, Some(&public), Some(SECRET)).expect("upgraded");
    client.say(r#"{"token":"0123456789abcdef0123456789abcdeX"}"#);
    client.say(r#"{"op":"list"}"#);
    assert_eq!(client.hear(), None, "the secret is not the token");
    let mut client = Client::ask(port, PUBLIC, Some(&public), Some(SECRET))
        .expect("upgraded")
        .let_in();
    assert!(client.sessions().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_page_under_one_name_cannot_ask_as_another() {
    let dir = scratch("names");
    let server = server(&dir, false);
    let port = server.port();
    let local = format!("127.0.0.1:{port}");
    let other = format!("localhost:{port}");
    let public = format!("https://{PUBLIC}");

    // The public name asked for by a page of a local one, and the
    // reverse, with what the proxy adds or without.
    for (host, origin, secret) in [
        (PUBLIC, format!("http://{local}"), Some(SECRET)),
        (PUBLIC, format!("http://{other}"), Some(SECRET)),
        (local.as_str(), public.clone(), None),
        (local.as_str(), public.clone(), Some(SECRET)),
        (other.as_str(), public.clone(), Some(SECRET)),
        // One local name is not the other either.
        (local.as_str(), format!("http://{other}"), None),
    ] {
        let refused = Client::ask(port, host, Some(&origin), secret)
            .err()
            .expect("refused");
        assert!(refused.contains("403"), "{host} from {origin}: {refused}");
    }

    // The local names ask nothing of the header: there or not, right or
    // wrong, the page is served and its own page is let in.
    for host in [&local, &other] {
        let own = format!("http://{host}");
        for secret in [None, Some(SECRET), Some("something else")] {
            let answer = get(port, "/", host, secret);
            assert!(
                answer.starts_with("HTTP/1.1 200 OK"),
                "{host} {secret:?}: {answer}"
            );
            let mut client = Client::ask(port, host, Some(&own), secret)
                .expect("upgraded")
                .let_in();
            assert!(client.sessions().is_empty(), "{host} {secret:?}");
        }
        // But the header lets no other page in under them.
        let refused = Client::ask(port, host, Some("https://evil.example.org"), Some(SECRET))
            .err()
            .expect("refused");
        assert!(refused.contains("403"), "{host}: {refused}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_tunnel_is_answered_only_by_the_public_name_with_the_secret() {
    let dir = scratch("tunnel");
    let server = server(&dir, false);
    let main = server.port();
    let port = server.listen_for_tunnel().expect("a second listener");
    assert_ne!(port, main);
    assert_eq!(server.listen_for_tunnel().unwrap(), port, "opened once");
    let public = format!("https://{PUBLIC}");

    // Through the proxy: the page, and the socket to the token's door.
    let answer = get(port, "/", PUBLIC, Some(SECRET));
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    assert!(answer.contains("<!doctype html>"));
    let mut client = Client::ask(port, PUBLIC, Some(&public), Some(SECRET))
        .expect("upgraded")
        .let_in();
    assert!(client.sessions().is_empty());

    // Past the proxy: the public name without its secret, or with another.
    for wrong in [None, Some(TOKEN), Some("")] {
        let answer = get(port, "/", PUBLIC, wrong);
        assert!(answer.starts_with("HTTP/1.1 403"), "{wrong:?}: {answer}");
        let refused = Client::ask(port, PUBLIC, Some(&public), wrong)
            .err()
            .expect("refused");
        assert!(refused.contains("403"), "{wrong:?}: {refused}");
    }

    // A local name, which any process at the far end can say: never, on
    // either port or none, secret or not.
    for name in ["127.0.0.1", "localhost"] {
        for host in [
            format!("{name}:{main}"),
            format!("{name}:{port}"),
            name.to_owned(),
        ] {
            for secret in [None, Some(SECRET)] {
                let answer = get(port, "/", &host, secret);
                assert!(
                    answer.starts_with("HTTP/1.1 403"),
                    "{host} {secret:?}: {answer}"
                );
                let own = format!("http://{host}");
                let refused = Client::ask(port, &host, Some(&own), secret)
                    .err()
                    .expect("refused");
                assert!(refused.contains("403"), "{host} {secret:?}: {refused}");
                // Nor does a local page ask under the public name.
                let refused = Client::ask(port, PUBLIC, Some(&own), Some(SECRET))
                    .err()
                    .expect("refused");
                assert!(refused.contains("403"), "from {own}: {refused}");
            }
        }
    }

    // The main listener is as it was, and its own name is no other's.
    let answer = get(main, "/", &format!("127.0.0.1:{main}"), None);
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    let answer = get(main, "/", &format!("127.0.0.1:{port}"), None);
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn both_listeners_share_the_clients_and_close_with_the_server() {
    let dir = scratch("both");
    let server = server(&dir, false);
    let main = server.port();
    let port = server.listen_for_tunnel().expect("a second listener");
    let public = format!("https://{PUBLIC}");

    // As many as are served at once, half at each: no more at either.
    let mut clients = Vec::new();
    for _ in 0..4 {
        clients.push(Client::paired(main));
        let through = Client::ask(port, PUBLIC, Some(&public), Some(SECRET));
        clients.push(through.expect("upgraded").let_in());
    }
    for at in [main, port] {
        let mut stream = TcpStream::connect(("127.0.0.1", at)).expect("connects");
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        // Closed unasked, with nothing said.
        assert!(matches!(stream.read(&mut [0u8; 1]), Ok(0) | Err(_)), "{at}");
    }
    drop(clients);

    drop(server);
    let deadline = Instant::now() + LIMIT;
    for at in [main, port] {
        while TcpStream::connect(("127.0.0.1", at)).is_ok() {
            assert!(Instant::now() < deadline, "{at} is still open");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_clients_see_a_session_and_what_one_types_runs() {
    let dir = scratch("look");
    let spec = shell_spec(&dir);
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, mut window) = hold::start(&dir, &spec, helper).expect("the helper starts");
    window.set_read_timeout(Some(LIMIT)).unwrap();
    let server = server(&dir, true);
    let port = server.port();

    let mut first = Client::paired(port);
    let list = first.sessions();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].get("id").and_then(Value::as_str), Some(id.as_str()));
    assert_eq!(list[0].get("title").and_then(Value::as_str), Some("shell"));
    // No workspace has the id it names: no name, rather than the id.
    assert_eq!(list[0].get("workspace").and_then(Value::as_str), Some(""));
    // The workspace is named as the person named it, not by its id.
    std::fs::write(
        dir.join("workspaces"),
        "Seedlings\t/somewhere/else\tws:1\nGarden beds\t/somewhere/garden\tplants\n",
    )
    .unwrap();
    let list = first.sessions();
    assert_eq!(
        list[0].get("workspace").and_then(Value::as_str),
        Some("Garden beds")
    );
    assert_eq!(list[0].get("folder").and_then(Value::as_str), Some(""));
    assert_eq!(list[0].get("agent"), Some(&Value::Bool(false)));

    first.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    for target in ["wrong", ""] {
        first.say(&format!(
            r#"{{"op":"input","ticket":"bad","id":"{target}","text":"echo wrong","enter":true}}"#
        ));
        loop {
            let reply = first.hear().expect("input refusal");
            if reply.get("ticket").and_then(Value::as_str) == Some("bad") {
                assert_eq!(reply.get("accepted").and_then(Value::as_bool), Some(false));
                break;
            }
        }
    }
    first.say(&format!(
        r#"{{"op":"input","ticket":"1","id":"{id}","text":"echo seen-$((20+3))","enter":true}}"#
    ));
    let mut seen = false;
    loop {
        let reply = first.hear().expect("input acknowledgement");
        seen |= reply
            .path("screen.text")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("seen-23"));
        if reply.get("ticket").and_then(Value::as_str) == Some("1") {
            assert_eq!(reply.get("accepted").and_then(Value::as_bool), Some(true));
            assert_eq!(reply.get("id").and_then(Value::as_str), Some(id.as_str()));
            break;
        }
    }
    assert!(seen || first.see("seen-23").contains("seen-23"));

    // A second one gets the screen as it stands, and both see what
    // either types.
    let mut second = Client::paired(port);
    second.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    let screen = second.see("seen-23");
    assert!(screen.contains("seen-23"), "{screen}");
    second.say(&format!(
        r#"{{"op":"input","ticket":"1","id":"{id}","text":"echo both-$((30+4))","enter":true}}"#
    ));
    let screen = first.see("both-34");
    assert!(screen.contains("both-34"), "the first: {screen}");
    let screen = second.see("both-34");
    assert!(screen.contains("both-34"), "the second: {screen}");

    // An id that is not in the list names nothing, whatever it looks like.
    let mut third = Client::paired(port);
    third.say(r#"{"op":"open","id":"../../etc/passwd"}"#);
    let gone = third.hear().expect("an answer");
    assert_eq!(
        gone.get("gone").and_then(Value::as_str),
        Some("../../etc/passwd")
    );

    // The program ends: those looking are told.
    hold::send(&mut window, &Frame::Input(b"exit 3\n".to_vec())).unwrap();
    let told = loop {
        match first.hear() {
            Some(message) if message.get("gone").is_some() => break Some(message),
            Some(_) => {}
            None => break None,
        }
    };
    let told = told.expect("told it ended");
    assert_eq!(told.get("gone").and_then(Value::as_str), Some(id.as_str()));
    assert_eq!(told.get("code").and_then(Value::as_i64), Some(3));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plain_terminal_is_not_offered_unless_asked_for() {
    let dir = scratch("shells");
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (shell, mut shell_window) =
        hold::start(&dir, &shell_spec(&dir), helper).expect("the helper starts");
    let agent_spec = Spec {
        claude: true,
        title: "agent".into(),
        ..shell_spec(&dir)
    };
    let (agent, mut agent_window) =
        hold::start(&dir, &agent_spec, helper).expect("the helper starts");
    shell_window.set_read_timeout(Some(LIMIT)).unwrap();
    agent_window.set_read_timeout(Some(LIMIT)).unwrap();
    let server = server(&dir, false);
    let port = server.port();

    let mut client = Client::paired(port);
    let list = client.sessions();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(
        list[0].get("id").and_then(Value::as_str),
        Some(agent.as_str())
    );
    assert_eq!(list[0].get("agent"), Some(&Value::Bool(true)));
    // Nor opened by one who knows its id.
    client.say(&format!(r#"{{"op":"open","id":"{shell}"}}"#));
    let gone = client.hear().expect("an answer");
    assert_eq!(
        gone.get("gone").and_then(Value::as_str),
        Some(shell.as_str())
    );

    // Listing removed nothing: both are still the window's.
    assert_eq!(hold::live(&dir).len(), 2);
    end(&mut shell_window, &dir);
    hold::send(&mut agent_window, &Frame::Kill).unwrap();
    while !matches!(
        hold::receive(&mut agent_window),
        Ok(Frame::Exited(_)) | Err(_)
    ) {}
}

#[test]
fn a_terminal_an_agent_was_typed_into_is_offered_while_it_runs() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("typed");
    // Something named as the agent is, that stays until it is told to go.
    let agent = dir.join("claude");
    std::fs::write(&agent, "#!/bin/sh\necho started\nread line\n").unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, mut window) = hold::start(&dir, &shell_spec(&dir), helper).expect("the helper starts");
    window.set_read_timeout(Some(LIMIT)).unwrap();
    let server = server(&dir, false);
    let mut client = Client::paired(server.port());

    // A shell on its own is a plain terminal.
    assert!(client.sessions().is_empty());

    // The agent typed into it, as a person does: the session is one.
    let typed = format!("{}\n", agent.display());
    hold::send(&mut window, &Frame::Input(typed.into_bytes())).unwrap();
    let deadline = Instant::now() + LIMIT;
    let mut list = client.sessions();
    while list.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        list = client.sessions();
    }
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].get("id").and_then(Value::as_str), Some(id.as_str()));
    assert_eq!(list[0].get("agent"), Some(&Value::Bool(true)));
    client.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    let screen = client.see("started");
    assert!(screen.contains("started"), "{screen}");

    // It ends, and the terminal is a plain one again.
    hold::send(&mut window, &Frame::Input(b"\n".to_vec())).unwrap();
    let deadline = Instant::now() + LIMIT;
    let mut list = client.sessions();
    while !list.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        list = client.sessions();
    }
    assert!(list.is_empty(), "{list:?}");
    end(&mut window, &dir);
}

#[test]
fn the_conversation_of_an_agent_is_followed_beside_its_screen() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("chat");
    let home = dir.join("agent");
    let session = "0a1b2c3d-1111-2222-3333-444455556666";
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("projects/-somewhere-garden")).unwrap();
    let transcript = home
        .join("projects/-somewhere-garden")
        .join(format!("{session}.jsonl"));
    let line = |kind: &str, content: &str, uuid: &str| {
        format!(
            r#"{{"type":"{kind}","uuid":"{uuid}","timestamp":"2026-05-01T10:00:00Z","message":{{"role":"{kind}","content":{content}}}}}"#
        ) + "\n"
    };
    std::fs::write(
        &transcript,
        line("user", r#""When do the tomatoes go out?""#, "u1")
            + &line(
                "assistant",
                r#"[{"type":"tool_use","name":"Read","input":{"file_path":"beds/plan.md"}}]"#,
                "a1",
            )
            + &line(
                "assistant",
                r#"[{"type":"text","text":"After the last frost."}]"#,
                "a2",
            ),
    )
    .unwrap();
    // Something named as the agent is, that notes which session it is in
    // as the agent does, and stays until it is told to go.
    let agent = dir.join("claude");
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\nprintf '{{\"pid\":%s,\"sessionId\":\"{session}\"}}' $$ > '{}'/sessions/$$.json\necho started\nread line\n",
            home.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, mut window) = hold::start(&dir, &shell_spec(&dir), helper).expect("the helper starts");
    window.set_read_timeout(Some(LIMIT)).unwrap();
    let server = server(&dir, true);
    let mut client = Client::paired(server.port());

    // Opened before the agent runs: the screen, and no conversation yet.
    client.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    let typed = format!("{}\n", agent.display());
    hold::send(&mut window, &Frame::Input(typed.into_bytes())).unwrap();

    // The agent starts: what was said so far arrives, in order.
    let chat = |client: &mut Client| loop {
        let message = client.hear().expect("a conversation");
        if let Some(chat) = message.get("chat") {
            break chat.clone();
        }
    };
    let first = chat(&mut client);
    assert_eq!(first.get("id").and_then(Value::as_str), Some(id.as_str()));
    assert_eq!(first.get("anew"), Some(&Value::Bool(true)));
    let items = first.get("items").and_then(Value::as_array).unwrap();
    assert_eq!(items.len(), 3, "{items:?}");
    assert_eq!(items[0].get("by").and_then(Value::as_str), Some("person"));
    assert_eq!(
        items[0].get("text").and_then(Value::as_str),
        Some("When do the tomatoes go out?")
    );
    assert_eq!(items[1].get("tool").and_then(Value::as_str), Some("Read"));
    assert_eq!(
        items[1].get("what").and_then(Value::as_str),
        Some("beds/plan.md")
    );
    assert_eq!(items[2].get("by").and_then(Value::as_str), Some("agent"));

    // More is said: only that arrives.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    file.write_all(line("user", r#""And the beans?""#, "u2").as_bytes())
        .unwrap();
    let next = chat(&mut client);
    assert_eq!(next.get("anew"), Some(&Value::Bool(false)));
    let items = next.get("items").and_then(Value::as_array).unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        items[0].get("text").and_then(Value::as_str),
        Some("And the beans?")
    );
    end(&mut window, &dir);
}

#[test]
fn a_session_of_an_older_helper_is_reached_through_the_window_that_has_it() {
    use std::os::unix::fs::MetadataExt;
    let dir = scratch("window");
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, socket) = hold::start(&dir, &shell_spec(&dir), helper).expect("the helper starts");
    // A helper as an earlier version left it: no socket to look on by.
    let uid = std::fs::metadata(&dir).unwrap().uid();
    std::fs::remove_file(format!("/tmp/crc-held-{uid}/{id}.watch")).expect("its watch socket");
    assert!(!hold::can_watch(&id));
    let server = server(&dir, true);
    let mut client = Client::paired(server.port());

    // No window has it: there is no way to it, so it is not offered.
    assert!(client.sessions().is_empty());

    // A window attaches, as crc does at launch, and offers what it has.
    let mut session =
        crc::term::pty::Session::attach(socket, Box::new(|| {})).expect("the window attaches");
    session.offer_as(&id);
    let list = client.sessions();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].get("id").and_then(Value::as_str), Some(id.as_str()));

    // What the window types is seen, and what the client types runs and
    // reaches the window's own screen.
    session.write(b"echo window-$((40+1))\n");
    client.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    let screen = client.see("window-41");
    assert!(screen.contains("window-41"), "{screen}");
    client.say(&format!(
        r#"{{"op":"input","ticket":"1","id":"{id}","text":"echo phone-$((50+2))","enter":true}}"#
    ));
    let screen = client.see("phone-52");
    assert!(screen.contains("phone-52"), "{screen}");
    let deadline = Instant::now() + LIMIT;
    while !session
        .term
        .lock()
        .unwrap()
        .screen_text()
        .contains("phone-52")
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        session
            .term
            .lock()
            .unwrap()
            .screen_text()
            .contains("phone-52")
    );

    // The program ends: the client is told, with its code.
    session.write(b"exit 4\n");
    let told = loop {
        match client.hear() {
            Some(message) if message.get("gone").is_some() => break Some(message),
            Some(_) => {}
            None => break None,
        }
    };
    let told = told.expect("told it ended");
    assert_eq!(told.get("code").and_then(Value::as_i64), Some(4));

    // The window lets go: nothing is offered in its name.
    drop(session);
    assert!(crc::term::tap::of(&id).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The workspaces file of these tests: two on this machine, one of them
/// from before keys existed, and one on a host.
const KEPT: &str = "Garden beds\t/somewhere/garden\tws:garden\nRecipes\t/somewhere/recipes\nGreenhouse\t/srv/greenhouse\tws:greenhouse\tshed.example.org\n";

/// Stands in for the window: every request the server leaves is taken on
/// a thread and answered with an id of its own, `held-1` on. What was
/// asked for, in order, is what comes back: the workspace and the kind.
fn answering(
    server: &std::sync::Arc<Server>,
) -> std::sync::Arc<std::sync::Mutex<Vec<(String, Kind)>>> {
    use crc::phone::Request;
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (woken, wakes) = std::sync::mpsc::channel::<()>();
    server.on_request(Box::new(move || {
        let _ = woken.send(());
    }));
    // Not kept alive by the thread: it ends once the server is gone.
    let (server, noted) = (std::sync::Arc::downgrade(server), asked.clone());
    std::thread::spawn(move || {
        while wakes.recv().is_ok() {
            let Some(server) = server.upgrade() else {
                break;
            };
            for request in server.take_requests() {
                let Request::New {
                    workspace,
                    kind,
                    reply,
                } = request;
                let mut noted = noted.lock().unwrap();
                noted.push((workspace, kind));
                let _ = reply.send(Ok(format!("held-{}", noted.len())));
            }
        }
    });
    asked
}

/// What the server says to `{"op":"new"}` for `key`.
fn start(client: &mut Client, key: &str) -> Value {
    client.say(&format!(r#"{{"op":"new","workspace":"{key}"}}"#));
    client.hear().expect("an answer")
}

#[test]
fn the_workspaces_offered_are_the_local_ones_by_key_and_name() {
    let dir = scratch("workspaces");
    let server = server(&dir, false);
    let mut client = Client::paired(server.port());
    // No file yet: none, and the connection goes on.
    client.say(r#"{"op":"workspaces"}"#);
    let none = client.hear().expect("a list");
    assert_eq!(
        none.get("workspaces")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(0)
    );
    std::fs::write(dir.join("workspaces"), KEPT).unwrap();
    client.say(r#"{"op":"workspaces"}"#);
    let said = client.hear().expect("a list");
    let list = said
        .get("workspaces")
        .and_then(Value::as_array)
        .expect("a list");
    let pairs: Vec<(&str, &str)> = list
        .iter()
        .map(|entry| {
            (
                entry.get("key").and_then(Value::as_str).unwrap_or(""),
                entry.get("name").and_then(Value::as_str).unwrap_or(""),
            )
        })
        .collect();
    // The one on a host is not offered; the one without a key has the id
    // its sessions hold.
    assert_eq!(
        pairs,
        [("ws:garden", "Garden beds"), ("folder:Recipes", "Recipes")]
    );
    // Nothing of where they are: not a folder, not the host.
    let text = json::compact(&said);
    for kept in ["somewhere", "/", "greenhouse", "shed.example.org"] {
        assert!(!text.contains(kept), "{kept}: {text}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_session_is_asked_of_the_window_by_key_alone() {
    let dir = scratch("new");
    std::fs::write(dir.join("workspaces"), KEPT).unwrap();
    let server = std::sync::Arc::new(server(&dir, false));
    let asked = answering(&server);
    let mut client = Client::paired(server.port());

    // A key no workspace has, one on a host, a folder, and none at all:
    // refused, and the window never hears of it.
    for key in ["ws:orchard", "ws:greenhouse", "/somewhere/garden", ""] {
        let said = start(&mut client, key);
        assert_eq!(
            said.get("refused").and_then(Value::as_str),
            Some("no such workspace"),
            "{key}: {said:?}"
        );
        assert!(said.get("started").is_none(), "{key}: {said:?}");
    }
    assert!(asked.lock().unwrap().is_empty());
    assert!(server.take_requests().is_empty());

    // A known one: asked once, and the id is the one the window gave.
    // Whatever else the client sends with it is not looked at.
    client.say(r#"{"op":"new","workspace":"ws:garden","folder":"/etc","command":"sh"}"#);
    let said = client.hear().expect("an answer");
    assert_eq!(
        said.path("started.id").and_then(Value::as_str),
        Some("held-1"),
        "{said:?}"
    );
    assert_eq!(
        *asked.lock().unwrap(),
        [("ws:garden".to_owned(), Kind::Agent)]
    );
    assert!(server.take_requests().is_empty());

    // One kept from before keys existed is known by the id it has.
    let said = start(&mut client, "folder:Recipes");
    assert_eq!(
        said.path("started.id").and_then(Value::as_str),
        Some("held-2")
    );
    assert_eq!(
        *asked.lock().unwrap(),
        [
            ("ws:garden".to_owned(), Kind::Agent),
            ("folder:Recipes".to_owned(), Kind::Agent)
        ]
    );

    // A workspace that has gone from the file since is not one any more.
    std::fs::write(dir.join("workspaces"), "Recipes\t/somewhere/recipes\n").unwrap();
    let said = start(&mut client, "ws:garden");
    assert_eq!(
        said.get("refused").and_then(Value::as_str),
        Some("no such workspace")
    );
    assert_eq!(asked.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_session_is_a_terminal_or_an_agent_as_asked() {
    let dir = scratch("kinds");
    std::fs::write(dir.join("workspaces"), KEPT).unwrap();
    let server = std::sync::Arc::new(server(&dir, false));
    let asked = answering(&server);
    let mut client = Client::paired(server.port());

    // A kind that is not one, however it is written: refused in words,
    // the window never hears of it and it counts for nothing.
    for kind in [
        r#""editor""#,
        r#""Shell""#,
        r#""""#,
        "7",
        "true",
        "null",
        r#"["shell"]"#,
    ] {
        client.say(&format!(
            r#"{{"op":"new","workspace":"ws:garden","kind":{kind}}}"#
        ));
        let said = client.hear().expect("an answer");
        assert_eq!(
            said.get("refused").and_then(Value::as_str),
            Some("no such kind of session"),
            "{kind}: {said:?}"
        );
        assert!(said.get("started").is_none(), "{kind}: {said:?}");
    }
    assert!(asked.lock().unwrap().is_empty());
    assert!(server.take_requests().is_empty());

    // A plain terminal, an agent, and no kind at all, which is an agent:
    // what a page from before there were two asks for.
    for (n, message) in [
        r#"{"op":"new","workspace":"ws:garden","kind":"shell"}"#,
        r#"{"op":"new","workspace":"folder:Recipes","kind":"agent"}"#,
        r#"{"op":"new","workspace":"ws:garden"}"#,
    ]
    .into_iter()
    .enumerate()
    {
        client.say(message);
        let said = client.hear().expect("an answer");
        assert_eq!(
            said.path("started.id").and_then(Value::as_str),
            Some(format!("held-{}", n + 1).as_str()),
            "{message}: {said:?}"
        );
    }
    assert_eq!(
        *asked.lock().unwrap(),
        [
            ("ws:garden".to_owned(), Kind::Shell),
            ("folder:Recipes".to_owned(), Kind::Agent),
            ("ws:garden".to_owned(), Kind::Agent)
        ]
    );

    // Both kinds are counted together: a fourth, of either, is refused.
    for kind in ["shell", "agent"] {
        client.say(&format!(
            r#"{{"op":"new","workspace":"ws:garden","kind":"{kind}"}}"#
        ));
        let said = client.hear().expect("an answer");
        let why = said.get("refused").and_then(Value::as_str).unwrap_or("");
        assert!(why.contains("too many sessions"), "{kind}: {said:?}");
    }
    assert_eq!(asked.lock().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_terminal_the_page_started_is_offered_with_shells_off() {
    use crc::phone::Request;
    let dir = scratch("page-shell");
    std::fs::write(dir.join("workspaces"), KEPT).unwrap();
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    // A terminal opened at the computer, which the phone is not shown.
    let (other, mut other_window) =
        hold::start(&dir, &shell_spec(&dir), helper).expect("the helper starts");
    other_window.set_read_timeout(Some(LIMIT)).unwrap();
    let server = server(&dir, false);
    let (woken, wakes) = std::sync::mpsc::channel::<()>();
    server.on_request(Box::new(move || {
        let _ = woken.send(());
    }));
    let mut client = Client::paired(server.port());
    assert!(client.sessions().is_empty());

    // The page asks for a terminal. The window starts one as it starts
    // any other, and writes into its record who asked for it.
    client.say(r#"{"op":"new","workspace":"ws:garden","kind":"shell"}"#);
    wakes.recv_timeout(LIMIT).expect("the window is woken");
    let mut requests = server.take_requests();
    assert_eq!(requests.len(), 1);
    let Request::New {
        workspace,
        kind,
        reply,
    } = requests.remove(0);
    assert_eq!((workspace.as_str(), kind), ("ws:garden", Kind::Shell));
    let spec = Spec {
        workspace,
        ..shell_spec(&dir)
    };
    let (started, mut started_window) = hold::start(&dir, &spec, helper).expect("it starts");
    started_window.set_read_timeout(Some(LIMIT)).unwrap();
    hold::set_phone(&dir, &started);
    reply.send(Ok(started.clone())).unwrap();
    let said = client.hear().expect("an answer");
    assert_eq!(
        said.path("started.id").and_then(Value::as_str),
        Some(started.as_str()),
        "{said:?}"
    );

    // It is listed, as the plain terminal it is, and the other is not.
    let list = client.sessions();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(
        list[0].get("id").and_then(Value::as_str),
        Some(started.as_str())
    );
    assert_eq!(list[0].get("agent"), Some(&Value::Bool(false)));
    assert_eq!(
        list[0].get("workspace").and_then(Value::as_str),
        Some("Garden beds")
    );

    // The other is not opened by one who knows its id, and what is typed
    // after that goes nowhere.
    client.say(&format!(r#"{{"op":"open","id":"{other}"}}"#));
    let gone = client.hear().expect("an answer");
    assert_eq!(
        gone.get("gone").and_then(Value::as_str),
        Some(other.as_str())
    );
    client.say(&format!(
        r#"{{"op":"input","ticket":"1","id":"{other}","text":"echo stray-$((60+5))","enter":true}}"#
    ));

    // The one it started is opened and typed into.
    client.say(&format!(r#"{{"op":"open","id":"{started}"}}"#));
    client.say(&format!(r#"{{"op":"input","ticket":"1","id":"{started}","text":"echo mine-$((70+6))","enter":true}}"#));
    let screen = client.see("mine-76");
    assert!(screen.contains("mine-76"), "{screen}");
    assert!(!screen.contains("stray-65"), "{screen}");

    // The mark is in the record, where the next run of crc reads it, and
    // only in that one.
    let found = hold::live(&dir);
    let marked: Vec<&str> = found
        .iter()
        .filter(|(_, spec, _)| spec.phone)
        .map(|(id, _, _)| id.as_str())
        .collect();
    assert_eq!(found.len(), 2);
    assert_eq!(marked, [started.as_str()]);

    hold::send(&mut started_window, &Frame::Kill).unwrap();
    while !matches!(
        hold::receive(&mut started_window),
        Ok(Frame::Exited(_)) | Err(_)
    ) {}
    end(&mut other_window, &dir);
}

#[test]
fn a_fourth_session_within_the_minute_is_refused() {
    let dir = scratch("starts");
    std::fs::write(dir.join("workspaces"), KEPT).unwrap();
    let server = std::sync::Arc::new(server(&dir, false));
    let asked = answering(&server);
    let mut first = Client::paired(server.port());
    // One that is refused for its key counts for nothing.
    assert!(start(&mut first, "ws:orchard").get("refused").is_some());
    for n in 1..=2 {
        let said = start(&mut first, "ws:garden");
        assert_eq!(
            said.path("started.id").and_then(Value::as_str),
            Some(format!("held-{n}").as_str())
        );
    }
    // Counted for the server whole, not for each connection.
    let mut second = Client::paired(server.port());
    let said = start(&mut second, "folder:Recipes");
    assert_eq!(
        said.path("started.id").and_then(Value::as_str),
        Some("held-3")
    );
    for client in [&mut first, &mut second] {
        let said = start(client, "ws:garden");
        let why = said.get("refused").and_then(Value::as_str).unwrap_or("");
        assert!(why.contains("too many sessions"), "{said:?}");
    }
    assert_eq!(asked.lock().unwrap().len(), 3);
    assert!(server.take_requests().is_empty());
    // The connection is as it was.
    assert!(first.sessions().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_is_started_while_no_window_listens() {
    let dir = scratch("no-window");
    std::fs::write(dir.join("workspaces"), KEPT).unwrap();
    let server = server(&dir, false);
    let mut client = Client::paired(server.port());
    for _ in 0..5 {
        let said = start(&mut client, "ws:garden");
        assert_eq!(
            said.get("refused").and_then(Value::as_str),
            Some("crc cannot start sessions"),
            "{said:?}"
        );
    }
    // Nothing was left for a window to find later, and nothing counted.
    assert!(server.take_requests().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
