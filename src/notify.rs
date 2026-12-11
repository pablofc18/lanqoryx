//! Push notifications through ntfy (<https://ntfy.sh> or a self-hosted server).

use std::time::Duration;

use anyhow::{Result, bail};

use crate::config::NotifyConfig;

#[derive(Clone)]
pub struct Notifier {
    url: Option<String>,
    token: Option<String>,
    http: reqwest::Client,
}

impl Notifier {
    pub fn new(cfg: &NotifyConfig) -> Result<Self> {
        Ok(Self {
            url: cfg.ntfy_url.clone(),
            token: cfg.ntfy_token.clone(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
        })
    }

    pub fn enabled(&self) -> bool {
        self.url.is_some()
    }

    /// Sends a notification. A no-op when ntfy is not configured.
    pub async fn send(&self, title: &str, body: &str, tags: &str) -> Result<()> {
        let Some(url) = &self.url else { return Ok(()) };
        // Query parameters instead of headers: headers must be ASCII, and
        // device names often are not.
        let mut req = self
            .http
            .post(url)
            .query(&[("title", title), ("tags", tags)])
            .body(body.to_string());
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            bail!("ntfy answered HTTP {}", resp.status());
        }
        Ok(())
    }
}
