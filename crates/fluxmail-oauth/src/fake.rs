//! A scripted endpoint on loopback HTTP, standing in for a provider's token,
//! revocation and account lookup endpoints: answers the requests it gets with
//! the replies the test queued, and records what it was asked.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::redirect;

/// One request the server received.
#[derive(Debug, Clone)]
pub(crate) struct Recorded {
    pub(crate) method: String,
    pub(crate) path: String,
    /// The request headers, names as sent.
    pub(crate) headers: Vec<(String, String)>,
    /// The decoded form fields of the body.
    pub(crate) form: Vec<(String, String)>,
    /// The body as sent, for a request that is not a form.
    pub(crate) body: String,
}

impl Recorded {
    /// The value of a form field.
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.form
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// The value of a header.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(sent, _)| sent.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub(crate) struct FakeToken {
    addr: SocketAddr,
    script: Arc<Mutex<VecDeque<(u16, String)>>>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    closed: Arc<AtomicBool>,
}

impl FakeToken {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let script = Arc::new(Mutex::new(VecDeque::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        {
            let script = Arc::clone(&script);
            let requests = Arc::clone(&requests);
            let closed = Arc::clone(&closed);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if closed.load(Ordering::Acquire) {
                        return;
                    }
                    if let Ok(stream) = stream {
                        serve(stream, &script, &requests);
                    }
                }
            });
        }
        Self {
            addr,
            script,
            requests,
            closed,
        }
    }

    /// The server's address, `http://host:port`: where an authorizer under
    /// test is pointed.
    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Queues the answer to the next request.
    pub(crate) fn reply(&self, status: u16, body: &str) {
        self.script
            .lock()
            .unwrap()
            .push_back((status, body.to_owned()));
    }

    /// Every request so far, oldest first.
    pub(crate) fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    /// The newest request.
    pub(crate) fn last(&self) -> Recorded {
        self.requests().pop().unwrap()
    }
}

impl Drop for FakeToken {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        drop(TcpStream::connect(self.addr));
    }
}

fn serve(
    mut stream: TcpStream,
    script: &Mutex<VecDeque<(u16, String)>>,
    requests: &Mutex<Vec<Recorded>>,
) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut data = Vec::new();
    let mut chunk = [0_u8; 2048];
    let (head_end, length) = loop {
        let read = stream.read(&mut chunk).unwrap();
        if read == 0 {
            return;
        }
        data.extend_from_slice(&chunk[..read]);
        if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..position]).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            break (position + 4, length);
        }
    };
    while data.len() < head_end + length {
        let read = stream.read(&mut chunk).unwrap();
        if read == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let body = String::from_utf8_lossy(&data[head_end..]).into_owned();
    let mut words = head.lines().next().unwrap().split(' ');
    requests.lock().unwrap().push(Recorded {
        method: words.next().unwrap().to_owned(),
        path: words.next().unwrap().to_owned(),
        headers: head
            .lines()
            .skip(1)
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.to_owned(), value.trim().to_owned()))
            })
            .collect(),
        form: redirect::pairs(&body).collect(),
        body,
    });
    let (status, body) = script
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or((500, "no scripted reply".to_owned()));
    let response = format!(
        "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).unwrap();
}
