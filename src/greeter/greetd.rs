//! Minimal greetd IPC client (the protocol of greetd_ipc 0.10): every
//! message is a native-endian u32 length followed by a JSON body, over the
//! UNIX socket in $GREETD_SOCK (crate::framed).

use crate::framed;
use serde::{Deserialize, Serialize};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};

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

const WAITING: u8 = 0;
const STARTING: u8 = 1;
const STOPPED: u8 = 2;
const FAILED: u8 = 3; // the finger was right, the session did not start

/// A login that waits for a finger, next to the password field. greetd
/// prepares one login at a time, so a password login has to `stop` it first.
#[derive(Default)]
pub struct Finger {
    state: AtomicU8,
    done: AtomicBool,
}

impl Finger {
    /// Wait until `username` touches the reader and start the session, as
    /// `login` does. `tell` gets what PAM says meanwhile (true: an error, for
    /// example a finger that was not recognized). `before` is the one this
    /// one takes over from. Blocking, for as long as nobody touches it.
    pub fn wait(
        &self,
        before: Option<&Finger>,
        username: &str,
        cmd: &[String],
        env: &[String],
        tell: impl Fn(bool, String),
    ) -> Result<(), LoginError> {
        if let Some(before) = before {
            before.stop();
        }
        let result = self.run(username, cmd, env, tell);
        if result.is_err() {
            let _ = self.state.compare_exchange(STARTING, FAILED, SeqCst, SeqCst);
        }
        self.done.store(true, SeqCst);
        result
    }

    fn run(
        &self,
        username: &str,
        cmd: &[String],
        env: &[String],
        tell: impl Fn(bool, String),
    ) -> Result<(), LoginError> {
        if self.stopped() {
            return Err(LoginError::Other("stopped".into()));
        }
        let mut client = Client::connect()?;
        // SplashOS' greetd uses the PAM service greetd-fingerprint for this
        let username = &format!("fingerprint:{username}");
        let mut resp = client.call(&Request::CreateSession { username })?;
        loop {
            match resp {
                Response::Success => break,
                Response::Error { error_type, description } => {
                    return Err(fail(&mut client, &error_type, description))
                }
                Response::AuthMessage { auth_message_type, auth_message } => {
                    match auth_message_type.as_str() {
                        "info" => tell(false, auth_message),
                        "error" => tell(true, auth_message),
                        _ => {
                            client.cancel();
                            return Err(LoginError::Other(format!("unexpected prompt: {auth_message}")));
                        }
                    }
                    resp = client.call(&Request::PostAuthMessageResponse { response: None })?;
                }
            }
        }
        if self.state.compare_exchange(WAITING, STARTING, SeqCst, SeqCst).is_err() {
            client.cancel();
            return Err(LoginError::Other("stopped".into()));
        }
        match client.call(&Request::StartSession { cmd, env })? {
            Response::Success => Ok(()),
            Response::Error { error_type, description } => Err(fail(&mut client, &error_type, description)),
            Response::AuthMessage { .. } => Err(fail(
                &mut client,
                "error",
                "unexpected prompt when starting the session".into(),
            )),
        }
    }

    pub fn stopped(&self) -> bool {
        self.state.load(SeqCst) == STOPPED
    }

    /// Stop waiting, and return when greetd is free for another login. False:
    /// too late, the finger was right and the session is starting. Blocking.
    pub fn stop(&self) -> bool {
        if self.state.compare_exchange(WAITING, STOPPED, SeqCst, SeqCst) == Err(STARTING) {
            return false;
        }
        // again and again: the login may only be on its way to greetd
        for _ in 0..100 {
            if self.done.load(SeqCst) {
                break;
            }
            if let Ok(mut client) = Client::connect() {
                client.cancel();
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        true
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

    /// A greetd for the finger: one login at a time, waits for a touch until
    /// `touch` says so or another connection cancels.
    struct Reader {
        path: std::path::PathBuf,
        /// the login being prepared, and what was asked for
        log: std::sync::Arc<std::sync::Mutex<(Option<usize>, Vec<String>)>>,
        touch: std::sync::Arc<AtomicBool>,
    }

    fn reader() -> Reader {
        let path = std::env::temp_dir().join(format!("splash-greetd-finger-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let r = Reader { path, log: Default::default(), touch: Default::default() };
        let (log, touch) = (r.log.clone(), r.touch.clone());
        std::thread::spawn(move || {
            for (n, s) in listener.incoming().enumerate() {
                let (mut s, log, touch) = (s.unwrap(), log.clone(), touch.clone());
                std::thread::spawn(move || {
                    let mut finger = false;
                    while let Ok(req) = framed::recv::<serde_json::Value>(&mut s) {
                        let what = req["type"].as_str().unwrap();
                        let mut l = log.lock().unwrap();
                        let reply = match what {
                            "create_session" => {
                                let user = req["username"].as_str().unwrap().to_string();
                                finger = user.starts_with("fingerprint:");
                                l.1.push(user);
                                if l.0.is_some() {
                                    ERR
                                } else {
                                    l.0 = Some(n);
                                    if finger { INFO } else { SECRET }
                                }
                            }
                            "post_auth_message_response" if finger => {
                                drop(l);
                                loop {
                                    std::thread::sleep(std::time::Duration::from_millis(5));
                                    if log.lock().unwrap().0 != Some(n) {
                                        break ERR;
                                    }
                                    if touch.load(SeqCst) {
                                        break OK;
                                    }
                                }
                            }
                            "post_auth_message_response" => OK,
                            "cancel_session" => {
                                l.0 = None;
                                OK
                            }
                            other => {
                                l.1.push(other.into());
                                OK
                            }
                        };
                        let body = reply.unwrap();
                        s.write_all(&(body.len() as u32).to_ne_bytes()).unwrap();
                        s.write_all(body.as_bytes()).unwrap();
                    }
                });
            }
        });
        std::env::set_var("GREETD_SOCK", &r.path);
        r
    }

    #[test]
    fn finger() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = reader();
        let cmd = ["splash-session".to_string()];
        let start = |before: Option<std::sync::Arc<Finger>>| {
            let finger = std::sync::Arc::new(Finger::default());
            let (f, cmd) = (finger.clone(), cmd.clone());
            let (tx, said) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                f.wait(before.as_deref(), "splash", &cmd, &[], move |bad, text| tx.send((bad, text)).unwrap())
            });
            (finger, thread, said)
        };

        // a password while a finger is awaited: the finger makes way
        let (finger, thread, said) = start(None);
        assert_eq!(said.recv().unwrap(), (false, "Welcome".to_string()));
        assert!(finger.stop());
        assert!(matches!(thread.join().unwrap(), Err(LoginError::Other(_))));
        assert!(login("splash", "pw", &cmd, &[]).is_ok());
        assert_eq!(r.log.lock().unwrap().1, ["fingerprint:splash", "splash", "start_session"]);
        *r.log.lock().unwrap() = Default::default();

        // stopped before it began: greetd is not asked
        let finger = Finger::default();
        finger.state.store(STOPPED, SeqCst);
        assert!(finger.wait(None, "splash", &cmd, &[], |_, _| ()).is_err());
        assert!(r.log.lock().unwrap().1.is_empty());

        // another user: the new one takes over, and its finger starts the session
        let (first, one, said) = start(None);
        said.recv().unwrap();
        let (second, two, said) = start(Some(first.clone()));
        said.recv().unwrap();
        assert!(one.join().unwrap().is_err() && first.stopped() && !second.stopped());
        r.touch.store(true, SeqCst);
        assert!(two.join().unwrap().is_ok());
        assert!(!second.stop(), "too late for a password");
        assert_eq!(r.log.lock().unwrap().1.last().unwrap(), "start_session");

        std::env::remove_var("GREETD_SOCK");
        let _ = std::fs::remove_file(&r.path);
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
