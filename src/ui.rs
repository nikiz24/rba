//! An on-demand loopback UI. No web assets, settings or commands are ever
//! fetched from outside this executable. The HTML shell contains no user data.
use crate::{Result, cache::dashboard::Session};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn page() -> String {
    include_str!("ui/index.html")
        .replacen("/*css*/", include_str!("ui/dashboard.css"), 1)
        .replacen("/*js*/", include_str!("ui/dashboard.js"), 1)
}
const IDLE: Duration = Duration::from_secs(5 * 60);
const GRACE: Duration = Duration::from_secs(3);

fn export(path: &Path) -> Result<()> {
    let mut session = Session::new()?;
    let mut data = session.snapshot()?;
    data["report"]["unmanaged"] = session.external();
    // A project name can contain markup or line separators. Put only escaped
    // JSON in a non-executable element. Never overwrite a user-selected file.
    let text = data.to_string().replace('<', "\\u003c");
    let html = page().replacen("<!--snapshot-->", &text, 1);
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(path)?;
    if let Err(e) = output.write_all(html.as_bytes()) {
        drop(output);
        let _ = fs::remove_file(path);
        return Err(e.into());
    }
    println!("Saved local snapshot: {}", path.display());
    Ok(())
}

fn open(url: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut launch = Command::new("open");
    #[cfg(windows)]
    let mut launch = {
        let mut cmd = Command::new("rundll32.exe");
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut launch = Command::new("xdg-open");
    let mut child = launch.arg(url).spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn run(args: &[&str]) -> Result<()> {
    let no_open = match args {
        [] => false,
        ["--no-open"] => true,
        ["--export", file] => return export(Path::new(file)),
        _ => return Err("usage: rba ui [--no-open | --export FILE]".into()),
    };
    let mut session = Session::new()?;
    let mut key = [0u8; 16];
    getrandom::fill(&mut key).map_err(|_| "no session randomness")?;
    let token = u128::from_le_bytes(key);
    let token = format!("{token:032x}");
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let host = listener.local_addr()?.to_string();
    let url = format!("http://{host}/#{token}");
    println!("{url}");
    io::stdout().flush()?;
    if !no_open && let Err(err) = open(&url) {
        eprintln!("rba: open the URL above in a local browser ({err})");
    }
    // Sleep between requests. No timer loop or background daemon.
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            if send.send(stream).is_err() {
                break;
            }
        }
    });
    let mut deadline = Instant::now() + IDLE;
    while Instant::now() < deadline {
        let Ok(mut stream) =
            receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            break;
        };
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        match serve(&mut stream, &host, &token, &mut session) {
            Ok(Event::Active) => deadline = Instant::now() + IDLE,
            Ok(Event::Leaving) => deadline = Instant::now() + GRACE,
            Ok(Event::Exit) => break,
            _ => (),
        }
    }
    Ok(())
}

enum Event {
    Ignore,
    Active,
    Leaving,
    Exit,
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\
        Cache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\
        Referrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n\
        Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
        img-src data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body.as_bytes())
}

fn serve(stream: &mut TcpStream, host: &str, token: &str, session: &mut Session) -> Result<Event> {
    let mut buf = [0; 8192];
    let mut n = 0;
    let start = Instant::now();
    while n < buf.len() && !buf[..n].ends_with(b"\r\n\r\n") {
        if start.elapsed() >= Duration::from_secs(2) {
            return Ok(Event::Ignore);
        }
        let count = stream.read(&mut buf[n..])?;
        if count == 0 {
            return Ok(Event::Ignore);
        }
        n += count;
    }
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut headers);
    if !matches!(req.parse(&buf[..n]),Ok(httparse::Status::Complete(len)) if len==n) {
        return Ok(Event::Ignore);
    }
    let has = |name: &str, value: &str| {
        let mut it = req
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case(name));
        it.next().is_some_and(|h| h.value == value.as_bytes()) && it.next().is_none()
    };
    let path = req.path.unwrap_or("");
    let valid_host = has("host", host);
    if valid_host && req.method == Some("GET") && path == "/" {
        respond(stream, "200 OK", "text/html", &page())?;
        return Ok(Event::Ignore);
    }
    // The secret is delivered as a URL fragment, never in an HTTP request
    // target. No cookies, CORS, request bodies or filesystem paths accepted.
    if !valid_host
        || req.method != Some("POST")
        || !has("origin", &format!("http://{host}"))
        || !has("x-rba-session", token)
        || req.headers.iter().any(|h| {
            h.name.eq_ignore_ascii_case("transfer-encoding")
                || h.name.eq_ignore_ascii_case("content-length") && h.value != b"0"
        })
    {
        respond(stream, "403 Forbidden", "text/plain", "Forbidden")?;
        return Ok(Event::Ignore);
    }
    let mut event = Event::Active;
    let reply = match path {
        "/close" => {
            event = Event::Exit;
            Ok(Value::Null)
        }
        "/leave" => {
            event = Event::Leaving;
            Ok(Value::Null)
        }
        _ => api(path, session),
    };
    let (status, value) = match reply {
        Ok(value) => ("200 OK", value),
        Err(err) => ("400 Bad Request", json!({"error":err.to_string()})),
    };
    respond(stream, status, "application/json", &value.to_string())?;
    Ok(event)
}

fn api(path: &str, session: &mut Session) -> Result<Value> {
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["", "state"] => session.snapshot(),
        ["", "external"] => Ok(session.external()),
        ["", "preview", "reset"] => session.preview(None),
        ["", "preview", budget, reserve] => {
            session.preview(Some((budget.parse()?, reserve.parse()?)))
        }
        ["", "save", revision] => session.commit(revision.parse()?),
        _ => Err("unsupported operation".into()),
    }
}
