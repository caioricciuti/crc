//! The phone server against real session helpers: who is let in, what a
//! client sees of a session, and that what it types runs.

use crc::json::{self, Value};
use crc::phone::{Config, Server};
use crc::term::hold::{self, Frame, Spec};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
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
        hosts: vec!["phone.example.org".into()],
        held: held.to_path_buf(),
        shells,
        agent_home: Some(held.join("agent")),
    })
    .expect("the server starts")
}

/// A request sent, and everything answered until the server closes.
fn get(port: u16, target: &str, host: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connects");
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    write!(stream, "GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer
}

/// A WebSocket client: enough of one to talk to the server.
struct Client {
    stream: TcpStream,
}

impl Client {
    /// Asks for the WebSocket as a page at `origin` would; the status line
    /// if it is refused.
    fn ask(port: u16, host: &str, origin: Option<&str>) -> Result<Client, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connects");
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        let origin = origin.map_or(String::new(), |o| format!("Origin: {o}\r\n"));
        write!(
            stream,
            "GET /ws HTTP/1.1\r\nHost: {host}\r\n{origin}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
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
        let mut client =
            Client::ask(port, &host, Some(&format!("http://{host}"))).expect("upgraded");
        client.say(&format!(r#"{{"token":"{TOKEN}"}}"#));
        let ready = client.hear().expect("let in");
        assert_eq!(ready.get("ready"), Some(&Value::Bool(true)));
        client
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
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        "phone.example.org".to_owned(),
    ] {
        let answer = get(port, "/", &host);
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{host}: {answer}");
        assert!(answer.contains("<!doctype html>"), "{host}");
        assert!(answer.contains("frame-ancestors 'none'"), "{host}");
        assert!(!answer.contains(TOKEN), "the page holds no secret");
    }
    // Another name for this machine, as a page elsewhere would use to aim
    // a browser here.
    for host in ["evil.example.org", "127.0.0.1:1", "localhost"] {
        let answer = get(port, "/", host);
        assert!(answer.starts_with("HTTP/1.1 403"), "{host}: {answer}");
    }
    let answer = get(port, "/held", &format!("127.0.0.1:{port}"));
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
        let refused = Client::ask(port, &host, origin).err().expect("refused");
        assert!(refused.contains("403"), "{origin:?}: {refused}");
    }
    // The tunnel's name is the server's too.
    assert!(Client::ask(port, "phone.example.org", Some("https://phone.example.org")).is_ok());

    // The wrong token, a token of another length, and something asked
    // before any token: closed, and nothing said.
    for first in [
        r#"{"token":"0123456789abcdef0123456789abcdeX"}"#,
        r#"{"token":""}"#,
        r#"{"op":"list"}"#,
        "not json",
    ] {
        let mut client = Client::ask(port, &host, Some(&own)).expect("upgraded");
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
    assert_eq!(
        list[0].get("workspace").and_then(Value::as_str),
        Some("plants")
    );
    assert_eq!(
        list[0].get("project").and_then(Value::as_str),
        Some("garden")
    );
    assert_eq!(list[0].get("agent"), Some(&Value::Bool(false)));

    first.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    first.say(r#"{"op":"type","text":"echo seen-$((20+3))\r"}"#);
    let screen = first.see("seen-23");
    assert!(screen.contains("seen-23"), "{screen}");

    // A second one gets the screen as it stands, and both see what
    // either types.
    let mut second = Client::paired(port);
    second.say(&format!(r#"{{"op":"open","id":"{id}"}}"#));
    let screen = second.see("seen-23");
    assert!(screen.contains("seen-23"), "{screen}");
    second.say(r#"{"op":"type","text":"echo both-$((30+4))\r"}"#);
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
