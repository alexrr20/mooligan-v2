//! Sending sign-in codes.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

pub const RESEND_API: &str = "https://api.resend.com";
pub const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";

#[derive(Clone)]
pub enum Mailer {
    /// Writes the code to the log instead. For development.
    Log,
    Resend(Resend),
    Cloudflare(Cloudflare),
}

#[derive(Clone)]
pub struct Resend {
    agent: ureq::Agent,
    url: String,
    key: String,
    from: String,
}

#[derive(Clone)]
pub struct Cloudflare {
    agent: ureq::Agent,
    url: String,
    token: String,
    from: String,
}

/// For the log: says why, but not to whom.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MailError {
    #[error("can't reach the email provider: {0}")]
    Unreachable(String),
    #[error("the email provider refused (HTTP {status}): {errors}")]
    Refused { status: u16, errors: String },
    #[error("the address bounced or is on the suppression list")]
    Undeliverable,
}

impl Mailer {
    /// `api` is [`RESEND_API`], except in tests.
    pub fn resend(api: &str, key: String, from: String) -> Mailer {
        Mailer::Resend(Resend {
            agent: agent(),
            url: format!("{api}/emails"),
            key,
            from,
        })
    }

    /// `api` is [`CLOUDFLARE_API`], except in tests.
    pub fn cloudflare(api: &str, account_id: &str, token: String, from: String) -> Mailer {
        Mailer::Cloudflare(Cloudflare {
            agent: agent(),
            url: format!("{api}/accounts/{account_id}/email/sending/send"),
            token,
            from,
        })
    }

    pub async fn send_code(&self, to: &str, code: &str) -> Result<(), MailError> {
        let (mailer, to, code) = (self.clone(), to.to_owned(), code.to_owned());
        // One small request now and then: not worth an async client.
        tokio::task::spawn_blocking(move || match mailer {
            Mailer::Log => {
                tracing::info!("sign-in code for {to}: {code}");
                Ok(())
            }
            Mailer::Resend(resend) => resend.send_code(&to, &code),
            Mailer::Cloudflare(cloudflare) => cloudflare.send_code(&to, &code),
        })
        .await
        .unwrap_or_else(|e| Err(MailError::Unreachable(e.to_string())))
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
}

/// The email, in the shape both providers take.
fn message(from: &str, to: &str, code: &str) -> serde_json::Value {
    let intro = "Your code to sign in to Scroll Rack:";
    let outro = "It works once, for 10 minutes. If you didn't ask for it, ignore this email: \
                 nobody can sign in without the code.";
    json!({
        "to": to,
        "from": from,
        "subject": format!("{code} is your Scroll Rack sign-in code"),
        "text": format!("{intro}\n\n{code}\n\n{outro}\n"),
        "html": format!(
            "<p>{intro}</p><p style=\"font-size:28px;letter-spacing:4px\"><b>{code}</b></p>\
             <p>{outro}</p>"
        ),
    })
}

/// The parts of Resend's answer that matter: an id, or what went wrong.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ResendAnswer {
    id: Option<String>,
    name: String,
    message: String,
}

impl Resend {
    /// Success only means Resend took the email: bounces come later, and show
    /// in its dashboard.
    fn send_code(&self, to: &str, code: &str) -> Result<(), MailError> {
        let unreachable = |e: ureq::Error| MailError::Unreachable(e.to_string());
        // Resend refuses requests without a User-Agent; ureq sends its own.
        let mut response = (self.agent.post(&self.url))
            .header("Authorization", format!("Bearer {}", self.key))
            .send_json(message(&self.from, to, code))
            .map_err(unreachable)?;
        let status = response.status();
        // Not JSON if something between us and the API answered.
        let answer: ResendAnswer = response.body_mut().read_json().unwrap_or_default();
        if !status.is_success() || answer.id.is_none() {
            return Err(MailError::Refused {
                status: status.as_u16(),
                errors: format!("{} {}", answer.name, answer.message).trim().into(),
            });
        }
        Ok(())
    }
}

/// The parts of Cloudflare's answer that matter.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    success: bool,
    errors: Vec<Problem>,
    result: Option<Delivery>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Problem {
    code: i64,
    message: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Delivery {
    permanent_bounces: Vec<String>,
    suppressed_recipients: Vec<String>,
}

impl Cloudflare {
    fn send_code(&self, to: &str, code: &str) -> Result<(), MailError> {
        let unreachable = |e: ureq::Error| MailError::Unreachable(e.to_string());
        let mut response = (self.agent.post(&self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(message(&self.from, to, code))
            .map_err(unreachable)?;
        let status = response.status();
        // Not JSON if something between us and the API answered.
        let answer: Answer = response.body_mut().read_json().unwrap_or_default();
        if !status.is_success() || !answer.success {
            let errors: Vec<String> = (answer.errors.iter())
                .map(|e| format!("{} {}", e.code, e.message))
                .collect();
            return Err(MailError::Refused {
                status: status.as_u16(),
                errors: errors.join(", "),
            });
        }
        // A single recipient, so anyone listed here is the one that matters.
        match answer.result {
            Some(d) if !d.permanent_bounces.is_empty() || !d.suppressed_recipients.is_empty() => {
                Err(MailError::Undeliverable)
            }
            _ => Ok(()),
        }
    }
}
