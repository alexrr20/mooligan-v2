//! Sending sign-in codes.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

pub const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";

#[derive(Clone)]
pub enum Mailer {
    /// Writes the code to the log instead. For development.
    Log,
    Cloudflare(Cloudflare),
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
    /// `api` is [`CLOUDFLARE_API`], except in tests.
    pub fn cloudflare(api: &str, account_id: &str, token: String, from: String) -> Mailer {
        Mailer::Cloudflare(Cloudflare {
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(15)))
                .build()
                .into(),
            url: format!("{api}/accounts/{account_id}/email/sending/send"),
            token,
            from,
        })
    }

    pub async fn send_code(&self, to: &str, code: &str) -> Result<(), MailError> {
        match self {
            Mailer::Log => {
                tracing::info!("sign-in code for {to}: {code}");
                Ok(())
            }
            Mailer::Cloudflare(cloudflare) => {
                let (cloudflare, to, code) = (cloudflare.clone(), to.to_owned(), code.to_owned());
                // One small request now and then: not worth an async client.
                tokio::task::spawn_blocking(move || cloudflare.send_code(&to, &code))
                    .await
                    .unwrap_or_else(|e| Err(MailError::Unreachable(e.to_string())))
            }
        }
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
        let intro = "Your code to sign in to Scroll Rack:";
        let outro = "It works once, for 10 minutes. If you didn't ask for it, ignore this email: \
                     nobody can sign in without the code.";
        let body = json!({
            "to": to,
            "from": self.from,
            "subject": format!("{code} is your Scroll Rack sign-in code"),
            "text": format!("{intro}\n\n{code}\n\n{outro}\n"),
            "html": format!(
                "<p>{intro}</p><p style=\"font-size:28px;letter-spacing:4px\"><b>{code}</b></p>\
                 <p>{outro}</p>"
            ),
        });
        let unreachable = |e: ureq::Error| MailError::Unreachable(e.to_string());
        let mut response = (self.agent.post(&self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(body)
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
