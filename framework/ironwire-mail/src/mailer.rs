//! The connections to the mail server.
//!
//! The pool of `lettre` takes a connection back in whatever state it is: if a client hangs
//! up while a mail is on its way, the next mail would find the rest of it. Here only a
//! connection on which a mail was accepted is used again, and what has begun goes on.

use crate::{Mail, MailConfig, MailError, Tls};
use ironwire_web::BoxError;
use ironwire_web::settings::invalid;
use lettre::Message;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Certificate, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::{Error, response::Severity};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout, timeout_at};

/// For how long a connection is kept that nobody uses. Servers close them after minutes.
const IDLE: Duration = Duration::from_secs(30);
/// How long such a one can take to say that it is still there.
const STILL_THERE: Duration = Duration::from_secs(3);

/// Sends mails. A clone is the same.
#[derive(Clone)]
pub struct Mailer(Arc<Inner>);

struct Inner {
    host: String,
    port: u16,
    tls: Option<TlsParameters>,
    starts_plain: bool,
    login: Option<Credentials>,
    from: Mailbox,
    hello: ClientId,
    timeout: Duration,
    turns: Semaphore,
    idle: Mutex<Vec<(AsyncSmtpConnection, Instant)>>,
}

impl fmt::Debug for Mailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mailer").field("host", &self.0.host).field("port", &self.0.port).finish_non_exhaustive()
    }
}

impl Mailer {
    /// Reads the certificates, and does not connect yet: an application can start while
    /// the mail server is away.
    pub fn new(config: &MailConfig) -> io::Result<Mailer> {
        config.check()?;
        let from: Mailbox = config.from.parse().map_err(|_| invalid("MAIL_FROM is no e-mail address"))?;
        let tls = if config.tls == Tls::None { None } else { Some(certificates(config)?) };
        Ok(Mailer(Arc::new(Inner {
            host: config.host.clone(),
            port: config.port(),
            tls,
            starts_plain: config.tls != Tls::Implicit,
            login: config.login.clone().map(|(user, password)| Credentials::new(user, password)),
            hello: ClientId::Domain(from.email.domain().to_string()),
            from,
            timeout: config.timeout,
            turns: Semaphore::new(config.connections),
            idle: Mutex::default(),
        })))
    }

    /// Sends a mail, and comes back when the server has accepted it. That does not say that
    /// somebody got it. All recipients get it or none.
    ///
    /// It never tries twice. What has begun goes on if the caller is dropped, such as when
    /// a client hangs up.
    pub async fn send(&self, mail: &Mail) -> Result<(), MailError> {
        let message = mail.message(&self.0.from)?;
        let inner = self.0.clone();
        tokio::spawn(async move { inner.send(&message).await }).await.unwrap_or(Err(MailError::Unsure))
    }

    /// Whether the server answers and takes the login, for a health check.
    pub async fn ping(&self) -> Result<(), BoxError> {
        let inner = self.0.clone();
        let ping = async move {
            let deadline = Instant::now() + inner.timeout;
            let _turn = inner.turn(deadline).await?;
            let connection = inner.connection(deadline).await?;
            inner.keep(connection);
            Ok(())
        };
        tokio::spawn(ping).await?.map_err(|it: MailError| it.to_string().into())
    }
}

fn certificates(config: &MailConfig) -> io::Result<TlsParameters> {
    let mut builder = TlsParameters::builder(config.host.clone());
    if let Some(path) = &config.ca_file {
        let file = std::fs::read(path).map_err(|it| invalid(format!("SMTP_CA_FILE: {it}")))?;
        let certificate = Certificate::from_pem(&file).map_err(|_| invalid("SMTP_CA_FILE is no PEM certificate"))?;
        builder = builder.add_root_certificate(certificate);
    }
    builder.build_rustls().map_err(|_| invalid("SMTP_HOST or SMTP_CA_FILE is not valid"))
}

impl Inner {
    async fn turn(&self, deadline: Instant) -> Result<tokio::sync::SemaphorePermit<'_>, MailError> {
        match timeout_at(deadline, self.turns.acquire()).await {
            Ok(Ok(it)) => Ok(it),
            _ => Err(MailError::Busy),
        }
    }

    async fn connection(&self, deadline: Instant) -> Result<AsyncSmtpConnection, MailError> {
        while let Some(mut connection) = self.take_idle() {
            if timeout(STILL_THERE, connection.test_connected()).await == Ok(true) {
                return Ok(connection);
            }
        }
        timeout_at(deadline, self.connect()).await.unwrap_or(Err(MailError::Unreachable))
    }

    fn take_idle(&self) -> Option<AsyncSmtpConnection> {
        let mut idle = self.idle.lock().unwrap_or_else(|it| it.into_inner());
        idle.retain(|it| it.1.elapsed() < IDLE);
        idle.pop().map(|it| it.0)
    }

    fn keep(&self, connection: AsyncSmtpConnection) {
        self.idle.lock().unwrap_or_else(|it| it.into_inner()).push((connection, Instant::now()));
    }

    async fn connect(&self) -> Result<AsyncSmtpConnection, MailError> {
        let is_away = |error: Error| later(&error).unwrap_or(MailError::Unreachable);
        let first = if self.starts_plain { None } else { self.tls.clone() };
        let server = (self.host.as_str(), self.port);
        let connect = AsyncSmtpConnection::connect_tokio1(server, None, &self.hello, first, None);
        let mut connection = connect.await.map_err(is_away)?;
        if self.starts_plain
            && let Some(tls) = self.tls.clone()
        {
            connection.starttls(tls, &self.hello).await.map_err(is_away)?;
        }
        if let Some(login) = &self.login {
            let auth = connection.auth(DEFAULT_MECHANISMS, login).await;
            auth.map_err(|error| later(&error).unwrap_or(MailError::Login))?;
        }
        Ok(connection)
    }

    async fn send(&self, message: &Message) -> Result<(), MailError> {
        let deadline = Instant::now() + self.timeout;
        let _turn = self.turn(deadline).await?;
        let mut connection = self.connection(deadline).await?;
        let formatted = message.formatted();
        // Dropped after an error, which closes it.
        match timeout_at(deadline, connection.send(message.envelope(), &formatted)).await {
            Ok(Ok(_)) => {
                self.keep(connection);
                Ok(())
            }
            Ok(Err(error)) if error.is_client() => Err(MailError::Mail("the server cannot take one like this")),
            Ok(Err(error)) => Err(later(&error).or(refused(&error)).unwrap_or(MailError::Unsure)),
            Err(_) => Err(MailError::Unsure),
        }
    }
}

fn code(error: &Error, severity: Severity) -> Option<u16> {
    let code = error.status().filter(|it| it.severity == severity)?;
    code.to_string().parse().ok()
}

fn later(error: &Error) -> Option<MailError> {
    code(error, Severity::TransientNegativeCompletion).map(MailError::Later)
}

fn refused(error: &Error) -> Option<MailError> {
    code(error, Severity::PermanentNegativeCompletion).map(MailError::Refused)
}
