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

    pub async fn send(&self, to: &str, subject: &str, text: &str, notice: Option<i64>) -> Result<()> {
        match self {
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
