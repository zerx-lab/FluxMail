//! Asks for an account's password in the browser, so that an agent can set an
//! account up without ever seeing it: the page belongs to this process, on the
//! loopback interface, at an address nobody can guess.

use std::{
    io, mem,
    net::Ipv4Addr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use fluxmail_proto::{Event, Failure, FailureKind};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Handle,
    sync::{
        Notify,
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        watch,
    },
    task::JoinHandle,
    time::Instant,
};

use crate::{
    accounts::{Guidance, Person, Wanted, guidance, servers},
    ipc::{Events, random_token, unavailable},
};

/// Opens an address in the person's browser.
pub(crate) type Browse = Arc<dyn Fn(&str) + Send + Sync>;

/// How long the page waits for the person.
const DEADLINE: Duration = Duration::from_secs(10 * 60);
/// How long a browser may take over one request.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST: usize = 32 * 1024;

/// How far a setup has come.
#[derive(Default)]
pub(crate) struct Progress {
    /// Where the person has to go.
    pub(crate) url: Option<String>,
    pub(crate) outcome: Option<Result<String, String>>,
    /// When there was an outcome.
    pub(crate) ended: Option<Instant>,
}

/// The person at the browser. Its calls block, off the async threads.
pub(crate) struct Page {
    runtime: Handle,
    browse: Browse,
    progress: watch::Sender<Progress>,
    cancelled: Arc<Notify>,
    form: Option<Form>,
}

impl Page {
    pub(crate) fn new(
        runtime: Handle,
        browse: Browse,
        progress: watch::Sender<Progress>,
        cancelled: Arc<Notify>,
    ) -> Self {
        Self {
            runtime,
            browse,
            progress,
            cancelled,
            form: None,
        }
    }

    fn go(&self, url: &str) {
        self.progress
            .send_modify(|progress| progress.url = Some(url.to_owned()));
        (self.browse)(url);
    }

    /// Says on the page how the setup ended, and reports it.
    pub(crate) fn finish(mut self, outcome: Result<String, String>) {
        if let Some(form) = &mut self.form {
            self.runtime
                .block_on(form.answer(|chinese| ending(&outcome, chinese)));
        }
        self.progress.send_modify(|progress| {
            progress.outcome = Some(outcome);
            progress.ended = Some(Instant::now());
        });
    }
}

impl Person for Page {
    fn browse(&mut self, url: &str) -> Result<(), Failure> {
        self.go(url);
        Ok(())
    }

    fn enter_code(&mut self, _: &str, url: &str) -> Result<(), Failure> {
        self.go(url);
        Ok(())
    }

    fn secret(&mut self, wanted: &Wanted<'_>) -> Result<String, Failure> {
        let question = Question::new(wanted);
        if let Some(form) = &mut self.form {
            *form.asked() = question.clone();
            self.runtime
                .block_on(form.answer(|chinese| question.page(chinese)));
        } else {
            let form = self
                .runtime
                .block_on(Form::open(question))
                .map_err(|error| unavailable(format!("cannot open a page: {error}")))?;
            self.go(&form.url);
            self.form = Some(form);
        }
        let Some(form) = &mut self.form else {
            return Err(unavailable("the page is gone"));
        };
        let cancelled = &self.cancelled;
        self.runtime.block_on(async {
            tokio::select! {
                submission = form.submissions.recv() => {
                    let mut submission =
                        submission.ok_or_else(|| unavailable("the page is gone"))?;
                    let secret = mem::take(&mut submission.secret);
                    form.waiting.push(submission);
                    Ok(secret)
                }
                () = cancelled.notified() => Err(called_off()),
                () = tokio::time::sleep(DEADLINE) => Err(Failure::new(
                    FailureKind::Conflict,
                    "nobody filled in the page",
                )),
            }
        })
    }

    fn event(&mut self, events: &mut Events) -> Result<Option<Event>, Failure> {
        let cancelled = &self.cancelled;
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                () = cancelled.notified() => Err(called_off()),
                event = events.next() => Ok(event),
            }
        })
    }
}

fn called_off() -> Failure {
    Failure::new(FailureKind::Conflict, "this setup was called off")
}

/// What the page asks for.
#[derive(Clone)]
struct Question {
    address: String,
    servers: Vec<String>,
    /// The agent named the servers.
    given: bool,
    guidance: Option<Guidance>,
    refused: Option<String>,
}

/// A page being served, until it is dropped.
struct Form {
    url: String,
    asked: Arc<Mutex<Question>>,
    submissions: UnboundedReceiver<Submission>,
    /// Browsers that wait for what became of what they sent.
    waiting: Vec<Submission>,
    serving: JoinHandle<()>,
}

struct Submission {
    secret: String,
    stream: TcpStream,
    chinese: bool,
}

impl Drop for Form {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Form {
    async fn open(question: Question) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let path = format!("/{}", random_token()?);
        let url = format!("http://{}{path}", listener.local_addr()?);
        let asked = Arc::new(Mutex::new(question));
        let (submit, submissions) = unbounded_channel();
        let path: Arc<str> = path.into();
        let shown = Arc::clone(&asked);
        let serving = tokio::spawn(async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(error) => {
                        log::warn!("the setup page stopped: {error}");
                        return;
                    }
                };
                let (path, asked, submit) = (Arc::clone(&path), Arc::clone(&shown), submit.clone());
                // On its own: browsers open connections they do not use.
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, &path, &asked, &submit).await {
                        log::debug!("setup page: {error}");
                    }
                });
            }
        });
        Ok(Self {
            url,
            asked,
            submissions,
            waiting: Vec::new(),
            serving,
        })
    }

    fn asked(&self) -> MutexGuard<'_, Question> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers every browser that waits. One that sent the form twice shows
    /// only the last answer, and what it sent again is not tried again.
    async fn answer(&mut self, page: impl Fn(bool) -> String) {
        while let Ok(again) = self.submissions.try_recv() {
            self.waiting.push(again);
        }
        for mut browser in mem::take(&mut self.waiting) {
            let page = page(browser.chinese);
            if let Err(error) = respond(&mut browser.stream, "200 OK", &page).await {
                log::debug!("setup page: the browser went away: {error}");
            }
        }
    }
}

struct Request {
    method: String,
    path: String,
    chinese: bool,
    body: Vec<u8>,
}

async fn serve(
    mut stream: TcpStream,
    path: &str,
    asked: &Mutex<Question>,
    submit: &UnboundedSender<Submission>,
) -> io::Result<()> {
    let request = tokio::time::timeout(IO_TIMEOUT, read_request(&mut stream)).await??;
    if request.path != path {
        return respond(&mut stream, "404 Not Found", "").await;
    }
    let chinese = request.chinese;
    let secret = match request.method.as_str() {
        "GET" => None,
        "POST" => form_urlencoded::parse(&request.body)
            .find(|(name, _)| name == "secret")
            // Copied text often brings white space along.
            .map(|(_, secret)| secret.trim().to_owned())
            .filter(|secret| !secret.is_empty()),
        _ => return respond(&mut stream, "405 Method Not Allowed", "").await,
    };
    let Some(secret) = secret else {
        let page = asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .page(chinese);
        return respond(&mut stream, "200 OK", &page).await;
    };
    submit
        .send(Submission {
            secret,
            stream,
            chinese,
        })
        .map_err(|_| io::ErrorKind::BrokenPipe.into())
}

async fn read_request(stream: &mut TcpStream) -> io::Result<Request> {
    let mut data = Vec::new();
    loop {
        if data.len() > MAX_REQUEST {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if stream.read_buf(&mut data).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut head = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(start) = head.parse(&data).map_err(io::Error::other)? else {
            continue;
        };
        let header = |name: &str| {
            head.headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case(name))
                .and_then(|header| std::str::from_utf8(header.value).ok())
                .unwrap_or_default()
        };
        let length = header("content-length").parse().unwrap_or(0);
        let Some(body) = data.get(start..).and_then(|rest| rest.get(..length)) else {
            continue;
        };
        return Ok(Request {
            method: head.method.unwrap_or_default().to_owned(),
            path: head.path.unwrap_or_default().to_owned(),
            chinese: header("accept-language").starts_with("zh"),
            body: body.to_vec(),
        });
    }
}

async fn respond(stream: &mut TcpStream, status: &str, page: &str) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; \
         form-action 'self'; base-uri 'none'; frame-ancestors 'none'\r\n\
         Connection: close\r\n\r\n",
        page.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(page.as_bytes()).await?;
    stream.shutdown().await
}

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{font:1rem/1.6 system-ui,sans-serif;margin:0;padding:2rem 1.25rem}\
main{max-width:28rem;margin-inline:auto}\
h1{font-size:1.375rem;line-height:1.3}\
label{display:block;font-weight:600;margin-block-start:1.5rem}\
input,button{font:inherit;box-sizing:border-box;width:100%;min-height:48px;\
padding:.75rem;border-radius:.5rem;border:1px solid #767676}\
input{margin-block:.25rem .5rem}\
button{margin-block-start:.75rem;font-weight:600;cursor:pointer}\
:focus-visible{outline:3px solid Highlight;outline-offset:2px}\
.note{border-inline-start:4px solid;padding-inline-start:.75rem}\
code{overflow-wrap:anywhere}";

/// `body` is markup.
fn document(chinese: bool, title: &str, body: &str) -> String {
    let lang = if chinese { "zh-CN" } else { "en" };
    format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\"><title>FluxMail</title>\
         <style>{STYLE}</style></head><body><main><h1>{}</h1>{body}</main></body></html>",
        escape(title)
    )
}

fn ending(outcome: &Result<String, String>, chinese: bool) -> String {
    match (outcome, chinese) {
        (Ok(_), true) => document(true, "账户已登录", "<p>可以关闭此页面，回到 AI 对话。</p>"),
        (Ok(_), false) => document(
            false,
            "The account is signed in",
            "<p>You can close this page and go back to your AI chat.</p>",
        ),
        (Err(error), chinese) => document(
            chinese,
            if chinese {
                "没有登录成功"
            } else {
                "The account was not signed in"
            },
            &format!("<p role=\"alert\">{}</p>", escape(error)),
        ),
    }
}

impl Question {
    fn new(wanted: &Wanted<'_>) -> Self {
        Self {
            address: wanted.address.to_string(),
            servers: servers(wanted.settings),
            given: wanted.given,
            guidance: guidance(wanted.settings),
            refused: wanted.refused.map(ToString::to_string),
        }
    }

    fn page(&self, chinese: bool) -> String {
        let pick = |zh, en| if chinese { zh } else { en };
        let servers = self
            .servers
            .iter()
            .map(|server| format!("<code>{}</code>", escape(server)))
            .collect::<Vec<_>>()
            .join(pick("、", ", "));
        let mut body = String::new();
        if let Some(guidance) = self.guidance {
            body.push_str(&format!(
                "<p>{} <a href=\"{url}\" target=\"_blank\" rel=\"noreferrer\">{url}</a></p>",
                escape(pick(guidance.zh, guidance.en)),
                url = escape(guidance.url),
            ));
        }
        body.push_str(&format!(
            "<p>{} {servers}</p>",
            pick(
                "填写的内容只会发给下面的服务器并存入系统钥匙串，AI 看不到:",
                "What you enter goes only to these servers and this computer's keychain. The AI \
                 does not see it:",
            )
        ));
        if self.given {
            body.push_str(&format!(
                "<p class=\"note\"><strong>{}</strong></p>",
                pick(
                    "这些服务器是由 AI 指定的。请确认它们属于你的邮箱服务商，否则不要填写。",
                    "The AI named these servers. Go on only if they belong to your mail provider.",
                )
            ));
        }
        let mut described = "";
        if let Some(refused) = &self.refused {
            described = " aria-invalid=\"true\" aria-describedby=\"refused\"";
            body.push_str(&format!(
                "<p id=\"refused\" class=\"note\" role=\"alert\">{} {}</p>",
                pick(
                    "服务器拒绝了，请重新填写。",
                    "The server refused it. Try again."
                ),
                escape(refused)
            ));
        }
        body.push_str(&format!(
            "<form method=\"post\"><label for=\"secret\">{}</label>\
             <input id=\"secret\" name=\"secret\" type=\"password\" required autofocus \
             autocomplete=\"current-password\" autocapitalize=\"none\" spellcheck=\"false\" \
             enterkeyhint=\"done\"{described}><button type=\"submit\">{}</button></form>",
            pick("授权码或密码", "Password or app password"),
            pick("登录邮箱", "Sign in"),
        ));
        let title = if chinese {
            format!("登录 {}", self.address)
        } else {
            format!("Sign in {}", self.address)
        };
        document(chinese, &title, &body)
    }
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}
