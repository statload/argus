//! SMTP delivery for the `email` alert channel.
//!
//! SMTP is operator configuration (environment), so the relay host is trusted and not subject
//! to the SSRF checks tenant-supplied webhook URLs get. Recipients come from the rule; the
//! message is a fixed plain-text summary, never tenant-authored content beyond the issue title.

use lettre::message::header::ContentType;
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use std::fmt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpTls {
    /// Plain connection upgraded with STARTTLS (submission, port 587). Refuses to continue without it.
    StartTls,
    /// TLS from the first byte (port 465).
    Tls,
    /// No TLS at all: local relays and tests.
    None,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// `alerts@example.com` or `Argus <alerts@example.com>`.
    pub from: String,
    pub tls: SmtpTls,
}

// WorkerConfig is Debug and gets logged: the password must not ride along.
impl fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("from", &self.from)
            .field("tls", &self.tls)
            .finish()
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl SmtpConfig {
    /// Builds the configuration from the `ARGUS_SMTP_*` values. `Ok(None)` when no host is set:
    /// e-mail is optional and its absence must not stop the process. A half-filled
    /// configuration is an error instead, so a typo does not silently disable alerts.
    pub fn from_parts(
        host: Option<&str>,
        port: Option<u16>,
        username: Option<&str>,
        password: Option<&str>,
        from: Option<&str>,
        tls: Option<&str>,
    ) -> Result<Option<SmtpConfig>, String> {
        fn clean(v: Option<&str>) -> Option<&str> {
            v.map(str::trim).filter(|s| !s.is_empty())
        }
        let (host, username, password, from, tls) = (clean(host), clean(username), password.filter(|p| !p.is_empty()), clean(from), clean(tls));
        let Some(host) = host else {
            if port.is_some() || username.is_some() || password.is_some() || from.is_some() || tls.is_some() {
                return Err("SMTP settings are present but ARGUS_SMTP_HOST is not set".into());
            }
            return Ok(None);
        };
        if host.contains(char::is_whitespace) || host.contains('/') {
            return Err("ARGUS_SMTP_HOST must be a host name or address (no scheme, no path)".into());
        }
        let tls = match tls.map(str::to_ascii_lowercase).as_deref() {
            None | Some("starttls") => SmtpTls::StartTls,
            Some("tls") => SmtpTls::Tls,
            Some("none") => SmtpTls::None,
            Some(_) => return Err("ARGUS_SMTP_TLS must be starttls, tls or none".into()),
        };
        let from = from.ok_or("ARGUS_SMTP_FROM is required when ARGUS_SMTP_HOST is set")?;
        from.parse::<Mailbox>().map_err(|_| "ARGUS_SMTP_FROM is not a valid address (use alerts@example.com or Name <alerts@example.com>)".to_string())?;
        if username.is_some() != password.is_some() {
            return Err("ARGUS_SMTP_USERNAME and ARGUS_SMTP_PASSWORD must be set together".into());
        }
        if tls == SmtpTls::None && username.is_some() && !is_loopback_host(host) {
            return Err("refusing to send SMTP credentials without TLS to a non-local host; use ARGUS_SMTP_TLS=starttls or tls".into());
        }
        let port = match port {
            Some(0) => return Err("ARGUS_SMTP_PORT must not be 0".into()),
            Some(p) => p,
            None => match tls {
                SmtpTls::StartTls => 587,
                SmtpTls::Tls => 465,
                SmtpTls::None => 25,
            },
        };
        Ok(Some(SmtpConfig {
            host: host.to_string(),
            port,
            username: username.map(str::to_string),
            password: password.map(str::to_string),
            from: from.to_string(),
            tls,
        }))
    }
}

pub(crate) struct Mail<'a> {
    pub to: &'a [String],
    pub subject: &'a str,
    pub body: &'a str,
    /// Stable per delivery, so a retry after a lost reply is recognisable as the same message.
    pub message_id: String,
}

fn build(cfg: &SmtpConfig, mail: &Mail<'_>) -> Result<Message, String> {
    let mut b = Message::builder().from(cfg.from.parse::<Mailbox>().map_err(|_| "configured from address is invalid")?);
    if mail.to.is_empty() {
        return Err("rule has no recipients".into());
    }
    for rcpt in mail.to {
        // Stored addresses were validated at rule creation; parse again so a bad row fails
        // this delivery instead of producing a malformed envelope.
        b = b.to(rcpt.parse::<Mailbox>().map_err(|_| "a recipient address is invalid")?);
    }
    b.subject(mail.subject)
        .message_id(Some(mail.message_id.clone()))
        .header(ContentType::TEXT_PLAIN)
        .body(mail.body.to_string())
        .map_err(|e| format!("cannot build message: {e}"))
}

/// Sends one message. `Ok(code)` is the SMTP reply code of the accepted message; `Err` carries
/// the reply code when the server answered and a short reason safe to store.
pub(crate) async fn send(cfg: &SmtpConfig, mail: &Mail<'_>) -> Result<u16, (Option<u16>, String)> {
    let message = build(cfg, mail).map_err(|e| (None, e))?;
    let builder = match cfg.tls {
        SmtpTls::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&cfg.host),
        SmtpTls::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&cfg.host),
        SmtpTls::None => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(cfg.host.as_str())),
    }
    .map_err(|_| (None, "cannot set up TLS for the SMTP relay".to_string()))?;
    let mut builder = builder.port(cfg.port).timeout(Some(Duration::from_secs(15)));
    if let (Some(u), Some(p)) = (&cfg.username, &cfg.password) {
        builder = builder.credentials(Credentials::new(u.clone(), p.clone()));
    }
    match builder.build().send(message).await {
        Ok(res) => Ok(res.code().to_string().parse().unwrap_or(250)),
        Err(e) => {
            let code = e.status().and_then(|c| c.to_string().parse::<u16>().ok());
            let kind = if e.is_timeout() {
                "timeout"
            } else if e.is_permanent() {
                "rejected by the SMTP server"
            } else if e.is_transient() {
                "temporarily refused by the SMTP server"
            } else if e.is_tls() {
                "TLS failure"
            } else {
                "connection or protocol failure"
            };
            // Only the class and reply code are kept: server reply text can echo addresses.
            Err((code, format!("smtp: {kind}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(tls: Option<&str>, user: Option<&str>, pw: Option<&str>, host: &str) -> Result<Option<SmtpConfig>, String> {
        SmtpConfig::from_parts(Some(host), None, user, pw, Some("Argus <alerts@example.com>"), tls)
    }

    #[test]
    fn absent_smtp_is_not_an_error_but_a_partial_one_is() {
        assert_eq!(SmtpConfig::from_parts(None, None, None, None, None, None), Ok(None));
        assert_eq!(SmtpConfig::from_parts(Some("  "), None, None, None, None, None), Ok(None));
        assert!(SmtpConfig::from_parts(None, None, None, None, Some("a@b.co"), None).unwrap_err().contains("ARGUS_SMTP_HOST"));
        assert!(SmtpConfig::from_parts(Some("smtp.example.com"), None, None, None, None, None).unwrap_err().contains("ARGUS_SMTP_FROM"));
        assert!(SmtpConfig::from_parts(Some("smtp.example.com"), None, None, None, Some("not an address"), None).is_err());
        assert!(SmtpConfig::from_parts(Some("smtp://example.com"), None, None, None, Some("a@b.co"), None).is_err());
    }

    #[test]
    fn tls_mode_picks_the_default_port_and_guards_credentials() {
        assert_eq!(cfg(None, None, None, "smtp.example.com").unwrap().unwrap().port, 587);
        assert_eq!(cfg(Some("TLS"), None, None, "smtp.example.com").unwrap().unwrap().port, 465);
        assert_eq!(cfg(Some("none"), None, None, "relay.internal").unwrap().unwrap().port, 25);
        assert!(cfg(Some("ssl"), None, None, "smtp.example.com").is_err());
        assert!(cfg(None, Some("u"), None, "smtp.example.com").unwrap_err().contains("together"));
        assert!(cfg(Some("none"), Some("u"), Some("p"), "smtp.example.com").unwrap_err().contains("without TLS"));
        assert!(cfg(Some("none"), Some("u"), Some("p"), "127.0.0.1").is_ok());
        let c = SmtpConfig::from_parts(Some("smtp.example.com"), Some(2525), Some("u"), Some("s3cret"), Some("a@b.co"), None).unwrap().unwrap();
        assert_eq!((c.port, c.tls), (2525, SmtpTls::StartTls));
        assert!(!format!("{c:?}").contains("s3cret"), "password must never reach logs");
    }

    #[test]
    fn message_has_stable_id_and_cannot_be_header_injected() {
        let c = cfg(Some("none"), None, None, "127.0.0.1").unwrap().unwrap();
        let to = vec!["ops@example.com".to_string(), "dev@example.com".to_string()];
        let mail = Mail { to: &to, subject: "[Argus] New issue\r\nBcc: evil@example.com", body: "line", message_id: "<d1@argus>".into() };
        let raw = String::from_utf8(build(&c, &mail).unwrap().formatted()).unwrap();
        let (head, _) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.contains("Message-ID: <d1@argus>") && head.contains("To: ops@example.com, dev@example.com"));
        assert!(!head.lines().any(|l| l.to_ascii_lowercase().starts_with("bcc:")), "{head}");
        let bad = vec!["nobody".to_string()];
        assert!(build(&c, &Mail { to: &bad, subject: "s", body: "b", message_id: "<x@argus>".into() }).is_err());
    }
}
