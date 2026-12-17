use super::*;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use std::{sync::OnceLock, time::Duration};

#[derive(Deserialize)]
pub(super) struct MailConfig {
    mail: Provider,
}

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
enum Provider {
    Smtp {
        host: String,
        port: u16,
        security: Security,
        username: String,
        password_env: String,
        from: String,
    },
    Resend { from: String },
    Capture { directory: std::path::PathBuf },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Security {
    Starttls,
}

#[derive(Clone)]
pub enum Mail {
    Smtp { from: Mailbox, client: AsyncSmtpTransport<Tokio1Executor> },
    Resend { from: String, key: String },
    Capture(std::path::PathBuf),
}

static CONFIGURED: OnceLock<Mail> = OnceLock::new();

fn secret(name: &str) -> anyhow::Result<String> {
    anyhow::ensure!(!name.is_empty() && !name.contains(['=', '\0']), "invalid mail environment variable");
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("missing mail credential"))
}

pub fn initialize() -> anyhow::Result<()> {
    let Some(path) = std::env::var_os("ACCOUNT_MAIL_CONFIG") else { return Ok(()) };
    let config: MailConfig = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|_| anyhow::anyhow!("invalid ACCOUNT_MAIL_CONFIG JSON"))?;
    let mail = match config.mail {
        Provider::Smtp { host, port, security: Security::Starttls, username, password_env, from } => {
            anyhow::ensure!(!host.trim().is_empty() && port != 0 && !username.trim().is_empty(), "invalid SMTP settings");
            let client = AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)?
                .port(port)
                .credentials(Credentials::new(username, secret(&password_env)?))
                .timeout(Some(Duration::from_secs(5)))
                .build();
            Mail::Smtp { from: from.parse()?, client }
        }
        Provider::Capture { directory } => {
            use std::os::unix::fs::PermissionsExt;
            anyhow::ensure!(matches!(std::env::var("EXCHANGE_ENV").as_deref(), Ok("development" | "test")),
                "mail capture is limited to development and test");
            anyhow::ensure!(directory.is_absolute() && directory.is_dir()
                && directory.metadata()?.permissions().mode() & 0o077 == 0, "private capture directory required");
            Mail::Capture(directory)
        }
        Provider::Resend { from } => {
            from.parse::<Mailbox>()?;
            Mail::Resend { from, key: secret("RESEND_API_KEY")? }
        }
    };
    CONFIGURED.set(mail).map_err(|_| anyhow::anyhow!("mail already configured"))
}

impl Mail {
    pub fn configured() -> Result<Self> {
        if let Some(mail) = CONFIGURED.get() {
            return Ok(mail.clone());
        }
        Ok(Self::Resend {
            from: secret("ACCOUNT_MAIL_FROM").map_err(|_| Failure::Busy)?,
            key: secret("RESEND_API_KEY").map_err(|_| Failure::Busy)?,
        })
    }

    // Only delivery metadata is retained. A reporting failure must not resend accepted mail.
    pub async fn report(&self, db:&PgPool, uid:i64, purpose:&str, notice:Option<i64>, ok:bool) {
        let status = if !ok {"failed"} else if matches!(self,Self::Capture(_)) {"captured"} else {"accepted"};
        if sqlx::query("INSERT INTO account_mail_delivery(user_id,purpose,notice_id,outcome) VALUES($1,$2,$3,$4)")
            .bind(uid).bind(purpose).bind(notice).bind(status).execute(db).await.is_err() {
            tracing::error!("mail status write failed");
        }
    }

    pub async fn send(&self, to: &str, subject: &str, text: &str, phrase: &str, notice: Option<i64>) -> Result<()> {
        let text = with_phrase(text, phrase);
        let result = self.deliver_message(to, subject, &text, notice).await;
        let counter = if result.is_ok() { &metrics::SENT } else { &metrics::FAILED };
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        result
    }

    async fn deliver_message(&self, to: &str, subject: &str, text: &str, notice: Option<i64>) -> Result<()> {
        match self {
            Self::Capture(directory) => {
                use tokio::io::AsyncWriteExt;
                let file = directory.join(format!("{}.json", uuid::Uuid::new_v4()));
                let mut out = tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
                    .open(file).await.map_err(|_| Failure::Busy)?;
                let content = json!({"to":to,"subject":subject,"text":text}).to_string();
                out.write_all(content.as_bytes()).await.map_err(|_| Failure::Busy)?;
                out.flush().await.map_err(|_| Failure::Busy)?;
            }
            Self::Smtp { from, client } => {
                let message = Message::builder()
                    .from(from.clone())
                    .to(to.parse().map_err(|_| Failure::Input)?)
                    .subject(subject)
                    .body(text.to_owned()).map_err(|_| Failure::Input)?;
                tokio::time::timeout(Duration::from_secs(5), client.send(message))
                    .await.map_err(|_| Failure::Busy)?.map_err(|_| Failure::Busy)?;
            }
            Self::Resend { from, key } => {
                let mut request = email::client()?.post(email::endpoint("https://api.resend.com/emails", "emails"))
                    .bearer_auth(key);
                if let Some(id) = notice {
                    request = request.header("Idempotency-Key", format!("account-notice-{id}"));
                }
                request.json(&json!({"from":from,"to":[to],"subject":subject,"text":text}))
                    .send().await.and_then(|r| r.error_for_status()).map_err(|_| Failure::Busy)?;
            }
        }
        Ok(())
    }
}

fn with_phrase(text: &str, phrase: &str) -> String {
    if phrase.is_empty() {
        text.to_owned()
    } else {
        format!("{text}\n\nAnti-phishing phrase: {phrase}")
    }
}

#[test]
fn anti_phishing_footer_is_optional() {
    assert_eq!(with_phrase("code", ""), "code");
    assert_eq!(with_phrase("code", "North-88"), "code\n\nAnti-phishing phrase: North-88");
}
