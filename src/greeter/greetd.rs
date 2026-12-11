//! Minimal greetd IPC client (the protocol of greetd_ipc 0.10): every
//! message is a native-endian u32 length followed by a JSON body, over the
//! UNIX socket in $GREETD_SOCK (crate::framed).

use crate::framed;
use serde::{Deserialize, Serialize};
use std::os::unix::net::UnixStream;

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    CreateSession { username: &'a str },
    PostAuthMessageResponse { response: Option<&'a str> },
    StartSession { cmd: &'a [String], env: &'a [String] },
    CancelSession,
}

#[derive(Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Success,
    Error {
        error_type: String,
        description: String,
    },
    AuthMessage {
        auth_message_type: String,
        auth_message: String,
    },
}

/// Why a login attempt did not start a session.
#[derive(Debug)]
pub enum LoginError {
    /// Wrong password (or another PAM authentication failure).
    Auth(String),
    /// Anything else: greetd unreachable, protocol trouble, session error.
    Other(String),
}

struct Client {
    sock: UnixStream,
}

impl Client {
    fn connect() -> Result<Self, LoginError> {
        let path = std::env::var("GREETD_SOCK")
            .map_err(|_| LoginError::Other("GREETD_SOCK is not set".into()))?;
        let sock = UnixStream::connect(&path)
            .map_err(|e| LoginError::Other(format!("cannot reach greetd: {e}")))?;
        Ok(Self { sock })
    }

    fn call(&mut self, req: &Request) -> Result<Response, LoginError> {
        framed::send(&mut self.sock, req).map_err(|e| LoginError::Other(format!("greetd IPC: {e}")))?;
        framed::recv(&mut self.sock).map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidData => LoginError::Other(format!("greetd reply: {e}")),
            _ => LoginError::Other(format!("greetd IPC: {e}")),
        })
    }

    fn cancel(&mut self) {
        let _ = self.call(&Request::CancelSession);
    }
}

fn fail(client: &mut Client, error_type: &str, description: String) -> LoginError {
    client.cancel();
    if error_type == "auth_error" {
        LoginError::Auth(description)
    } else {
        LoginError::Other(description)
    }
}

/// Authenticate `username` with `password` and ask greetd to start `cmd`
/// with `env` once the greeter exits. Blocking: run it off the UI thread.
pub fn login(
    username: &str,
    password: &str,
    cmd: &[String],
    env: &[String],
) -> Result<(), LoginError> {
    let mut client = Client::connect()?;
    let mut resp = client.call(&Request::CreateSession { username })?;
    let mut answered = false;

    loop {
        match resp {
            Response::Success => break,
            Response::Error {
                error_type,
                description,
            } => return Err(fail(&mut client, &error_type, description)),
            Response::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                let reply = match auth_message_type.as_str() {
                    // The one password prompt of pam_unix. A second prompt
                    // (expired password, OTP, ...) is not supported here.
                    "secret" | "visible" if !answered => {
                        answered = true;
                        Some(password)
                    }
                    "secret" | "visible" => {
                        client.cancel();
                        return Err(LoginError::Other(format!(
                            "unsupported extra login prompt: {auth_message}"
                        )));
                    }
                    // info / error: acknowledge and continue
                    _ => None,
                };
                resp = client.call(&Request::PostAuthMessageResponse { response: reply })?;
            }
        }
    }

    match client.call(&Request::StartSession { cmd, env })? {
        Response::Success => Ok(()),
        Response::Error {
            error_type,
            description,
        } => Err(fail(&mut client, &error_type, description)),
        Response::AuthMessage { .. } => Err(fail(
            &mut client,
            "error",
            "unexpected prompt when starting the session".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    /// A fake greetd: answers the requests with `replies` in order and
    /// returns the request types it saw. A reply of `None` closes the
    /// connection, `Some("")` answers with a body that is not JSON.
    fn fake_greetd(replies: Vec<Option<&'static str>>) -> (std::path::PathBuf, std::thread::JoinHandle<Vec<String>>) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("splash-greetd-{}-{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            for reply in replies {
                let mut len = [0u8; 4];
                if s.read_exact(&mut len).is_err() {
                    break;
                }
                let mut buf = vec![0u8; u32::from_ne_bytes(len) as usize];
                s.read_exact(&mut buf).unwrap();
                let req: serde_json::Value = serde_json::from_slice(&buf).unwrap();
                seen.push(req["type"].as_str().unwrap().to_string());
                let Some(body) = reply else { break };
                let body = if body.is_empty() { "not json" } else { body };
                s.write_all(&(body.len() as u32).to_ne_bytes()).unwrap();
                s.write_all(body.as_bytes()).unwrap();
            }
            seen
        });
        (path, handle)
    }

    const OK: Option<&str> = Some(r#"{"type":"success"}"#);
    const SECRET: Option<&str> = Some(r#"{"type":"auth_message","auth_message_type":"secret","auth_message":"Password:"}"#);
    const INFO: Option<&str> = Some(r#"{"type":"auth_message","auth_message_type":"info","auth_message":"Welcome"}"#);
    const AUTH_ERR: Option<&str> = Some(r#"{"type":"error","error_type":"auth_error","description":"bad"}"#);
    const ERR: Option<&str> = Some(r#"{"type":"error","error_type":"error","description":"no session"}"#);

    fn attempt(replies: Vec<Option<&'static str>>) -> (Result<(), LoginError>, Vec<String>) {
        let (path, server) = fake_greetd(replies);
        std::env::set_var("GREETD_SOCK", &path);
        let r = login("splash", "pw", &["splash-session".into()], &["A=1".into()]);
        let seen = server.join().unwrap();
        let _ = std::fs::remove_file(path);
        (r, seen)
    }

    #[test]
    fn protocol() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // info message, password, success, session started
        let (r, seen) = attempt(vec![INFO, SECRET, OK, OK]);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(seen, ["create_session", "post_auth_message_response", "post_auth_message_response", "start_session"]);

        // no prompt at all (passwordless)
        assert!(attempt(vec![OK, OK]).0.is_ok());

        // wrong password -> Auth, session cancelled
        let (r, seen) = attempt(vec![SECRET, AUTH_ERR, OK]);
        assert!(matches!(r, Err(LoginError::Auth(ref d)) if d == "bad"), "{r:?}");
        assert_eq!(seen.last().unwrap(), "cancel_session");

        // other errors -> Other
        assert!(matches!(attempt(vec![ERR, OK]).0, Err(LoginError::Other(_))));
        // a second password prompt is not supported
        let (r, seen) = attempt(vec![SECRET, SECRET, OK]);
        assert!(matches!(r, Err(LoginError::Other(ref d)) if d.contains("extra login prompt")), "{r:?}");
        assert_eq!(seen.last().unwrap(), "cancel_session");
        // starting the session fails / prompts
        assert!(matches!(attempt(vec![OK, ERR, OK]).0, Err(LoginError::Other(_))));
        assert!(matches!(attempt(vec![OK, SECRET, OK]).0, Err(LoginError::Other(ref d)) if d.contains("unexpected prompt")));
        // garbage and a dropped connection
        assert!(matches!(attempt(vec![Some("")]).0, Err(LoginError::Other(ref d)) if d.contains("greetd reply")));
        assert!(matches!(attempt(vec![None]).0, Err(LoginError::Other(ref d)) if d.contains("greetd IPC")));

        // greetd not there
        std::env::set_var("GREETD_SOCK", "/nonexistent/greetd.sock");
        assert!(matches!(login("a", "b", &[], &[]), Err(LoginError::Other(ref d)) if d.contains("cannot reach")));
        std::env::remove_var("GREETD_SOCK");
        assert!(matches!(login("a", "b", &[], &[]), Err(LoginError::Other(ref d)) if d.contains("not set")));
    }
}
