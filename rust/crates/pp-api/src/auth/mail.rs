use anyhow::{Result, ensure};
use lettre::transport::smtp::{
    authentication::{Credentials, DEFAULT_MECHANISMS},
    commands,
    extension::{ClientId, Extension, MailBodyParameter, MailParameter, ServerInfo},
    response::{Response, Severity},
};
use lettre::{Message, address::Envelope, message::Mailbox};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::{fmt::Display, future::Future, pin::Pin, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::rustls::{self, pki_types::ServerName};

pub(super) const DELIVERY_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE_BYTES: usize = 100_000;
const MAX_RESPONSE_LINE_BYTES: usize = 1000;
type SmtpResult<T = ()> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy)]
pub enum SmtpSecurity {
    Tls,
    StartTls,
}

pub struct SmtpConfig {
    pub security: SmtpSecurity,
    pub host: String,
    pub port: u16,
    pub from: String,
    pub credentials: Option<(String, String)>,
}

pub type SmtpTlsConfig = rustls::ClientConfig;
pub(crate) type ConnectFuture<'a> = Pin<Box<dyn Future<Output = Result<TcpStream>> + Send + 'a>>;

/// Caller-supplied TCP dialer and explicit `rustls::ClientConfig` for SMTP.
pub trait SmtpConnector: Send + Sync {
    fn connect<'a>(&'a self, host: &'a str, port: u16) -> ConnectFuture<'a>;
    fn tls_config(&self) -> Arc<SmtpTlsConfig>;
}

#[derive(Clone)]
struct ConfiguredSmtp {
    security: SmtpSecurity,
    server_name: ServerName<'static>,
    port: u16,
    credentials: Option<Credentials>,
    connector: Arc<dyn SmtpConnector>,
}

#[derive(Clone)]
enum MailerBackend {
    Smtp(ConfiguredSmtp),
    LoopbackCleartext(u16),
}

#[derive(Clone)]
pub struct ResetMailer {
    transport: Option<(MailerBackend, Mailbox)>,
    failures: Arc<AtomicU64>,
    deliveries: Arc<Mutex<tokio::task::JoinSet<()>>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    Unsent,
    FailedOrUnknown,
}
impl ResetMailer {
    fn new(transport: Option<(MailerBackend, Mailbox)>) -> Self {
        Self {
            transport,
            failures: Arc::default(),
            deliveries: Arc::default(),
        }
    }

    /// Number of failed or uncertain deliveries, shared by all clones.
    /// No recipient, reset token, or URL is retained in this counter.
    pub fn delivery_failure_count(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    pub(super) fn schedule_reset(
        &self,
        email: String,
        url: Option<String>,
        deadline: tokio::time::Instant,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) {
        let mail = self.clone();
        let mut deliveries = match self.deliveries.lock() {
            Ok(deliveries) => deliveries,
            Err(_) => panic!("reset delivery lock poisoned"),
        };
        while let Some(result) = deliveries.try_join_next() {
            if result.is_err() {
                self.failed("delivery_task");
            }
        }
        deliveries.spawn(async move {
            let _permit = permit;
            tokio::join!(tokio::time::sleep_until(deadline), async {
                if let Some(url) = url {
                    mail.deliver_until(&email, &url, deadline).await;
                }
            });
        });
    }

    /// Call after the HTTP server has stopped accepting and drained requests,
    /// before shutting down the runtime. Each delivery has its original deadline.
    pub async fn drain_deliveries(&self) {
        let mut deliveries = {
            let mut pending = match self.deliveries.lock() {
                Ok(pending) => pending,
                Err(_) => panic!("reset delivery lock poisoned"),
            };
            std::mem::take(&mut *pending)
        };
        while let Some(result) = deliveries.join_next().await {
            if result.is_err() {
                self.failed("delivery_task");
            }
        }
    }

    fn failed(&self, error_class: &str) -> Delivery {
        self.failures.fetch_add(1, Ordering::Relaxed);
        // Never format the provider error: it can contain recipient or message data.
        log::warn!(target: "pp_api::reset_mail", "Password reset mail delivery failed; provider=smtp error_class={error_class}");
        Delivery::FailedOrUnknown
    }

    pub fn disabled() -> Self {
        Self::new(None)
    }

    /// Cleartext SMTP on 127.0.0.1 for the reset-request parity test.
    /// The desktop binary does not call this, and it is not a product transport.
    #[doc(hidden)]
    pub fn loopback_cleartext_for_tests(port: u16) -> Result<Self> {
        let from: Mailbox = "Print Partner <fixture-mailer@example.test>".parse()?;
        let b = MailerBackend::LoopbackCleartext(port);
        Ok(Self::new(Some((b, from))))
    }

    pub fn with_connector(config: SmtpConfig, connector: Arc<dyn SmtpConnector>) -> Result<Self> {
        let host = config.host.trim();
        ensure!(!host.is_empty(), "SMTP host is required");
        let name = ServerName::try_from(host.to_owned())
            .map_err(|_| anyhow::anyhow!("Invalid SMTP host"))?;
        let smtp = ConfiguredSmtp {
            security: config.security,
            server_name: name,
            port: config.port,
            credentials: config.credentials.map(|(u, p)| Credentials::new(u, p)),
            connector,
        };
        let b = MailerBackend::Smtp(smtp);
        Ok(Self::new(Some((b, config.from.parse()?))))
    }

    pub(super) fn configured(&self) -> bool {
        self.transport.is_some()
    }
    pub async fn deliver(&self, to: &str, url: &str) -> Delivery {
        self.deliver_until(to, url, tokio::time::Instant::now() + DELIVERY_TIMEOUT)
            .await
    }
    pub(super) async fn deliver_until(
        &self,
        to: &str,
        url: &str,
        deadline: tokio::time::Instant,
    ) -> Delivery {
        let Some((backend, from)) = &self.transport else {
            return Delivery::Unsent;
        };
        let Ok(to) = to.parse::<Mailbox>() else {
            return self.failed("invalid_recipient");
        };
        let Ok(message) = Message::builder()
            .from(from.clone())
            .to(to)
            .subject("Reset your Print Partner password")
            .body(format!(
                "You requested a password reset for your Print Partner account.\n\nOpen this link to choose a new password (valid for 1 hour):\n{url}\n\nIf you did not request this, you can ignore this email.\n"
            ))
        else {
            return self.failed("message_build");
        };
        match tokio::time::timeout_at(deadline, send_via(backend, &message)).await {
            Ok(Ok(())) => Delivery::Sent,
            Ok(Err(error_class)) => self.failed(error_class),
            Err(_) => self.failed("timeout"),
        }
    }
}

async fn send_via(backend: &MailerBackend, message: &Message) -> SmtpResult {
    let hello = ClientId::default();
    match backend {
        MailerBackend::LoopbackCleartext(port) => {
            let s = TcpStream::connect(("127.0.0.1", *port)).await;
            let mut c = SmtpStream(BufReader::new(s.map_err(|_| "transport")?));
            c.finish(&hello, true, None, message).await
        }
        MailerBackend::Smtp(smtp) => {
            let host = smtp.server_name.to_str();
            let tcp = smtp.connector.connect(&host, smtp.port).await;
            let tcp = tcp.map_err(|_| "transport")?;
            let tls = tokio_rustls::TlsConnector::from(smtp.connector.tls_config());
            let starttls = matches!(smtp.security, SmtpSecurity::StartTls);
            let raw = if !starttls {
                tcp
            } else {
                let mut p = SmtpStream(BufReader::new(tcp));
                let info = p.ehlo(&hello, true).await?;
                if !info.supports_feature(Extension::StartTls) {
                    return Err("client");
                }
                p.cmd(commands::Starttls, Some(220)).await?;
                if !p.0.buffer().is_empty() {
                    return Err("tls");
                }
                p.0.into_inner()
            };
            let tls_s = tls.connect(smtp.server_name.clone(), raw).await;
            let mut c = SmtpStream(BufReader::new(tls_s.map_err(|_| "tls")?));
            c.finish(&hello, !starttls, smtp.credentials.as_ref(), message)
                .await
        }
    }
}

struct SmtpStream<S>(BufReader<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> SmtpStream<S> {
    async fn finish(
        &mut self,
        hello: &ClientId,
        banner: bool,
        creds: Option<&Credentials>,
        message: &Message,
    ) -> SmtpResult {
        let info = self.ehlo(hello, banner).await?;
        if let Some(creds) = creds {
            self.authenticate(&info, creds).await?;
        }
        self.send_message(&info, message.envelope(), &message.formatted())
            .await?;
        let _ = self.cmd(commands::Quit, None).await;
        Ok(())
    }

    async fn write_bytes(&mut self, bytes: &[u8]) -> SmtpResult {
        let inner = self.0.get_mut();
        inner.write_all(bytes).await.map_err(|_| "transport")?;
        inner.flush().await.map_err(|_| "transport")
    }

    async fn read_response(&mut self) -> SmtpResult<Response> {
        let mut buf = String::with_capacity(128);
        loop {
            let before = buf.len();
            self.0.read_line(&mut buf).await.map_err(|_| "transport")?;
            let line = &buf[before..];
            let too_long = line.len() > MAX_RESPONSE_LINE_BYTES || buf.len() > MAX_RESPONSE_BYTES;
            if too_long || !line.ends_with("\r\n") {
                return Err("smtp_response");
            }
            let b = line.as_bytes();
            if b.len() >= 4 && b[..3].iter().all(u8::is_ascii_digit) && b[3] == b'-' {
                continue;
            }
            let r = buf.parse::<Response>().map_err(|_| "smtp_response")?;
            return match r.code().severity {
                Severity::PositiveCompletion | Severity::PositiveIntermediate => Ok(r),
                Severity::TransientNegativeCompletion => Err("smtp_transient"),
                Severity::PermanentNegativeCompletion => Err("smtp_permanent"),
            };
        }
    }

    async fn cmd<C: Display>(&mut self, cmd: C, code: Option<u16>) -> SmtpResult<Response> {
        self.write_bytes(cmd.to_string().as_bytes()).await?;
        let resp = self.read_response().await?;
        let bad = match code {
            Some(0) => resp.code().severity != Severity::PositiveCompletion,
            Some(c) => !resp.has_code(c),
            None => false,
        };
        (!bad).then_some(resp).ok_or("smtp_response")
    }

    async fn ehlo(&mut self, hello: &ClientId, banner: bool) -> SmtpResult<ServerInfo> {
        if banner && !self.read_response().await?.has_code(220) {
            return Err("smtp_response");
        }
        let cmd = commands::Ehlo::new(hello.clone());
        let resp = self.cmd(cmd, Some(250)).await?;
        ServerInfo::from_response(&resp).map_err(|_| "smtp_response")
    }

    async fn authenticate(&mut self, info: &ServerInfo, creds: &Credentials) -> SmtpResult {
        let mech = info.get_auth_mechanism(DEFAULT_MECHANISMS);
        let mech = mech.ok_or("client")?;
        let mut auth = commands::Auth::new(mech, creds.clone(), None).map_err(|_| "client")?;
        for _ in 0..10 {
            let resp = self.cmd(auth, None).await?;
            if !resp.has_code(334) {
                let ok = resp.code().severity == Severity::PositiveCompletion;
                return ok.then_some(()).ok_or("smtp_response");
            }
            let next = commands::Auth::new_from_response(mech, creds.clone(), &resp);
            auth = next.map_err(|_| "smtp_response")?;
        }
        Err("smtp_response")
    }

    async fn send_message(
        &mut self,
        info: &ServerInfo,
        env: &Envelope,
        email: &[u8],
    ) -> SmtpResult {
        fn ascii(a: &impl AsRef<str>) -> bool {
            a.as_ref().is_ascii()
        }
        let utf8 = env.from().is_some_and(|a| !ascii(a)) || !env.to().iter().all(ascii);
        let u8_ok = !utf8 || info.supports_feature(Extension::SmtpUtfEight);
        let b8_ok = email.is_ascii() || info.supports_feature(Extension::EightBitMime);
        if !u8_ok || !b8_ok {
            return Err("client");
        }
        let mut opts = Vec::new();
        if utf8 {
            opts.push(MailParameter::SmtpUtfEight);
        }
        if !email.is_ascii() {
            opts.push(MailParameter::Body(MailBodyParameter::EightBitMime));
        }
        let mail = commands::Mail::new(env.from().cloned(), opts);
        self.cmd(mail, Some(0)).await?;
        for addr in env.to() {
            let rcpt = commands::Rcpt::new(addr.clone(), Vec::new());
            self.cmd(rcpt, Some(0)).await?;
        }
        self.cmd(commands::Data, Some(354)).await?;
        let stuffed = dot_stuff(email);
        self.write_bytes(&stuffed).await?;
        let end = ["\r\n.\r\n", ".\r\n"][usize::from(stuffed.ends_with(b"\r\n"))];
        self.cmd(end, Some(0)).await.map(|_| ())
    }
}

fn dot_stuff(frame: &[u8]) -> Vec<u8> {
    let (mut start, mut cr, mut out) = (true, false, Vec::with_capacity(frame.len() + 16));
    for &b in frame {
        if start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        (start, cr) = (cr && b == b'\n', b == b'\r');
    }
    out
}

#[cfg(test)]
#[path = "tests/mail_tests.rs"]
mod tests;
