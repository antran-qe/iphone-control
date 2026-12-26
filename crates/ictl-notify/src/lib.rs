//! Notification channels (Telegram, Bark, Slack) and the dedup of alerts, shared by the iOS and Android daemons.
//! What an alert says belongs to each daemon; this crate only delivers a title and a body.

pub mod run_state;

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Where alerts go. A channel with its settings missing is off
#[derive(Clone)]
pub struct NotifyConfig {
    pub tg_bot_token: Option<String>,
    pub tg_chat_id: Option<String>,
    pub bark_server: String,
    pub bark_key: Option<String>,
    pub slack_webhook: Option<String>,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            tg_bot_token: None,
            tg_chat_id: None,
            bark_server: "https://api.day.app".into(),
            bark_key: None,
            slack_webhook: None,
        }
    }
}

/// Written out (a `{:?}` of a config in a log or a panic) without the keys: only whether each is set
impl std::fmt::Debug for NotifyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = |v: &Option<String>| if v.is_some() { "<set>" } else { "<unset>" };
        f.debug_struct("NotifyConfig")
            .field("tg_bot_token", &set(&self.tg_bot_token))
            .field("tg_chat_id", &set(&self.tg_chat_id))
            .field("bark_server", &self.bark_server)
            .field("bark_key", &set(&self.bark_key))
            .field("slack_webhook", &set(&self.slack_webhook))
            .finish()
    }
}

impl NotifyConfig {
    /// Reads the settings through `get`, which gives a value trimmed and `None` when empty (`ictl_protocol::env::get`)
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        use ictl_protocol::env;
        Self {
            tg_bot_token: get(env::TG_BOT_TOKEN),
            tg_chat_id: get(env::TG_CHAT_ID),
            bark_server: get(env::BARK_SERVER).unwrap_or_else(|| Self::default().bark_server),
            bark_key: get(env::BARK_KEY),
            slack_webhook: get(env::SLACK_WEBHOOK_URL),
        }
    }

    /// How many channels are set up: Telegram (token and chat), Bark (key), Slack (webhook)
    pub fn channels(&self) -> usize {
        usize::from(self.tg_bot_token.is_some() && self.tg_chat_id.is_some())
            + usize::from(self.bark_key.is_some())
            + usize::from(self.slack_webhook.is_some())
    }

    pub fn any(&self) -> bool {
        self.channels() > 0
    }
}

/// Alert dedup: a key is let through once within its cooldown; `clear` lets it through again
#[derive(Debug, Default)]
pub struct Dedup {
    sent: HashMap<&'static str, Instant>,
}

impl Dedup {
    /// Whether to send the alert `key`: `cooldown` `None` is once until [`clear`](Self::clear)ed, `Some(0)` always,
    /// `Some(d)` at least `d` after the last one sent. A `true` counts as sent
    pub fn should_send(&mut self, key: &'static str, cooldown: Option<Duration>, now: Instant) -> bool {
        let ok = match (self.sent.get(key), cooldown) {
            (None, _) => true,
            (Some(_), Some(cd)) if cd.is_zero() => true,
            (Some(t), Some(cd)) => now.duration_since(*t) >= cd,
            (Some(_), None) => false,
        };
        if ok {
            self.sent.insert(key, now);
        }
        ok
    }

    pub fn clear(&mut self, key: &'static str) {
        self.sent.remove(key);
    }

    /// Whether it was sent before (to decide whether to tell a recovery)
    pub fn was_sent(&self, key: &'static str) -> bool {
        self.sent.contains_key(key)
    }
}

/// A Slack message: the title in bold, then the body. Slack reads `&`, `<` and `>` as markup, so they are escaped
pub fn slack_text(title: &str, body: &str) -> String {
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("*{}*\n{}", escape(title), escape(body))
}

/// `s` with the home directory `home` written as `~`, so an alert never carries the user name in a path. Only where
/// `home` is a whole path: the character before it is not one of a path name's (ASCII alphanumeric, `.`, `_`, `-`),
/// and the one after is `/`, the end, or not one of them either. So `/Users/an` leaves `/Users/anna/x` and
/// `/mnt/Users/an/x` alone (and `/Users/an.` at a sentence end stays: not airtight). A `home` that is `None`, empty
/// or `/` changes nothing
pub fn hide_home(s: &str, home: Option<&str>) -> String {
    let home = home.map_or("", |h| h.trim_end_matches('/'));
    if home.is_empty() {
        return s.to_owned();
    }
    let in_a_name = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let mut out = String::with_capacity(s.len());
    let mut done = 0;
    for (at, _) in s.match_indices(home) {
        let end = at + home.len();
        let starts_a_path = s[..at].chars().next_back().is_none_or(|c| !in_a_name(c));
        let ends_a_path = s[end..].chars().next().is_none_or(|c| c == '/' || !in_a_name(c));
        if starts_a_path && ends_a_path {
            out.push_str(&s[done..at]);
            out.push('~');
            done = end;
        }
    }
    out.push_str(&s[done..]);
    out
}

/// A count of minutes in the language of the time: "1 minute", "10 minutes", "1 分钟", "10 分钟"
pub fn minutes(n: u64) -> String {
    match n {
        1 => ictl_l10n::tr!("1 分钟", "1 minute").into(),
        _ => ictl_l10n::trf!("{n} 分钟", "{n} minutes"),
    }
}

/// Sends through every channel set up and returns how many succeeded. A failure is only logged (without the URL: the
/// token or the webhook is in it), never stops the daemon. `group` is Bark's `group` (what it collects alerts under).
/// The home directory (`HOME`) is written as `~` in the title and the body first ([`hide_home`]): an error text that
/// carries a path must not tell a (maybe shared) channel the user name
pub async fn send(cfg: &NotifyConfig, group: &str, title: &str, body: &str) -> usize {
    use reqwest::header::CONTENT_TYPE;
    let home = std::env::var("HOME").ok();
    let home = home.as_deref();
    let (title, body) = (hide_home(title, home), hide_home(body, home));
    let (title, body) = (title.as_str(), body.as_str());
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(20)).build() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(
                "{}",
                ictl_l10n::log_trf!("通知客户端创建失败：{e}", "Creating the notification client failed: {e}")
            );
            return 0;
        }
    };
    let mut ok = 0;
    if let (Some(token), Some(chat)) = (&cfg.tg_bot_token, &cfg.tg_chat_id) {
        let r = client
            .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
            .form(&[("chat_id", chat.as_str()), ("text", &format!("{title}\n{body}"))])
            .send()
            .await
            .and_then(|r| r.error_for_status());
        match r {
            Ok(_) => ok += 1,
            Err(e) => tracing::warn!(
                "{}",
                ictl_l10n::log_trf!("Telegram 发送失败：{}", "Sending via Telegram failed: {}", e.without_url())
            ),
        }
    }
    if let Some(key) = &cfg.bark_key {
        let r = client
            .post(format!("{}/{key}", cfg.bark_server.trim_end_matches('/')))
            .form(&[("title", title), ("body", body), ("group", group)])
            .send()
            .await
            .and_then(|r| r.error_for_status());
        match r {
            Ok(_) => ok += 1,
            Err(e) => tracing::warn!(
                "{}",
                ictl_l10n::log_trf!("Bark 发送失败：{}", "Sending via Bark failed: {}", e.without_url())
            ),
        }
    }
    if let Some(url) = &cfg.slack_webhook {
        let r = client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "text": slack_text(title, body) }).to_string())
            .send()
            .await
            .and_then(|r| r.error_for_status());
        match r {
            Ok(_) => ok += 1,
            Err(e) => tracing::warn!(
                "{}",
                ictl_l10n::log_trf!("Slack 发送失败：{}", "Sending via Slack failed: {}", e.without_url())
            ),
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const WEBHOOK: &str = "https://hooks.slack.com/services/T000/B000/XXXX";

    #[test]
    fn slack_text_escapes_and_bolds_title() {
        assert_eq!(slack_text("A&B <x>", "1 > 0"), "*A&amp;B &lt;x&gt;*\n1 &gt; 0");
    }

    #[test]
    fn hide_home_replaces_the_home_directory() {
        let said = "Agent APK not found at /Users/u/.local/share/iphone-control/a.apk; set X";
        let want = "Agent APK not found at ~/.local/share/iphone-control/a.apk; set X";
        assert_eq!(hide_home(said, Some("/Users/u")), want);
        assert_eq!(hide_home(said, Some("/Users/u/")), want);
        assert_eq!(hide_home("/Users/u/a and /Users/u/b", Some("/Users/u")), "~/a and ~/b");
    }

    #[test]
    fn hide_home_leaves_a_longer_name_alone() {
        let home = Some("/Users/an");
        assert_eq!(hide_home("/Users/anna/x", home), "/Users/anna/x");
        assert_eq!(hide_home("/Users/an/x", home), "~/x");
        assert_eq!(hide_home("in /Users/an", home), "in ~");
        assert_eq!(hide_home("(/Users/an)", home), "(~)");
    }

    #[test]
    fn hide_home_leaves_a_home_inside_another_path_alone() {
        assert_eq!(hide_home("/var/root/x", Some("/root")), "/var/root/x");
        assert_eq!(hide_home("/mnt/Users/u/x", Some("/Users/u")), "/mnt/Users/u/x");
        assert_eq!(hide_home("/var/root/a and /root/b", Some("/root")), "/var/root/a and ~/b");
        assert_eq!(hide_home("/Users/an/a /Users/anna /Users/an", Some("/Users/an")), "~/a /Users/anna ~");
        assert_eq!(hide_home("at /Users/u/x, (/Users/u)", Some("/Users/u")), "at ~/x, (~)");
    }

    #[test]
    fn hide_home_without_a_usable_home_changes_nothing() {
        for home in [None, Some(""), Some("/")] {
            assert_eq!(hide_home("at /Users/u/x and /", home), "at /Users/u/x and /");
        }
    }

    #[test]
    fn minutes_is_singular_for_one() {
        use ictl_l10n::{Lang, with_lang};
        let en = |n| with_lang(Lang::En, || minutes(n));
        assert_eq!(en(1), "1 minute");
        assert_eq!(en(0), "0 minutes");
        assert_eq!(en(10), "10 minutes");
        let zh = |n| with_lang(Lang::Zh, || minutes(n));
        assert_eq!(zh(1), "1 分钟");
        assert_eq!(zh(10), "10 分钟");
    }

    #[test]
    fn from_env_trims_and_reads_slack() {
        let env = |k: &str| (k == ictl_protocol::env::SLACK_WEBHOOK_URL).then(|| WEBHOOK.to_owned());
        let c = NotifyConfig::from_env(env);
        assert_eq!(c.slack_webhook.as_deref(), Some(WEBHOOK));
        assert_eq!(c.bark_server, "https://api.day.app");
        assert_eq!(c.channels(), 1);
        assert!(c.any());
    }

    #[test]
    fn a_channel_needs_all_its_settings() {
        let only_token = NotifyConfig { tg_bot_token: Some("t".into()), ..Default::default() };
        assert_eq!((only_token.channels(), only_token.any()), (0, false));
        let all = NotifyConfig {
            tg_bot_token: Some("t".into()),
            tg_chat_id: Some("c".into()),
            bark_key: Some("k".into()),
            slack_webhook: Some(WEBHOOK.into()),
            ..Default::default()
        };
        assert_eq!(all.channels(), 3);
    }

    #[test]
    fn debug_never_shows_the_webhook() {
        let c = NotifyConfig { slack_webhook: Some(WEBHOOK.into()), ..Default::default() };
        let d = format!("{c:?}");
        assert!(!d.contains("hooks.slack.com") && d.contains("slack_webhook: \"<set>\""), "{d}");
    }

    #[test]
    fn dedup_keeps_todays_rules() {
        let mut d = Dedup::default();
        let t = Instant::now();
        let hour = Duration::from_secs(3600);
        // None: once until cleared
        assert!(!d.was_sent("a"));
        assert!(d.should_send("a", None, t));
        assert!(d.was_sent("a"));
        assert!(!d.should_send("a", None, t + 100 * hour));
        d.clear("a");
        assert!(!d.was_sent("a"));
        assert!(d.should_send("a", None, t));
        // Some(ZERO): always
        assert!(d.should_send("b", Some(Duration::ZERO), t));
        assert!(d.should_send("b", Some(Duration::ZERO), t));
        // Some(d): at least d apart, counted from the last one sent
        assert!(d.should_send("c", Some(20 * hour), t));
        assert!(!d.should_send("c", Some(20 * hour), t + 19 * hour));
        assert!(d.should_send("c", Some(20 * hour), t + 21 * hour));
        assert!(!d.should_send("c", Some(20 * hour), t + 40 * hour));
    }

    /// Answers one request with `status` and returns what it got (head and body)
    async fn serve_once(status: &str) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = status.to_owned();
        let task = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
                assert!(n > 0, "closed before the request ended");
            }
            s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").as_bytes())
                .await
                .unwrap();
            String::from_utf8(got).unwrap()
        });
        (port, task)
    }

    fn slack_at(port: u16) -> NotifyConfig {
        // reqwest has no provider of its own (`rustls-no-provider`): the program installs one at startup, the test here
        // rustls 0.23.48+ deprecated ring::default_provider (no PQ support); intentionally kept per Cargo.toml.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        NotifyConfig {
            slack_webhook: Some(format!("http://127.0.0.1:{port}/services/T000/B000/XXXX")),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn slack_is_posted_as_json() {
        let (port, got) = serve_once("200 OK").await;
        assert_eq!(send(&slack_at(port), "ictl", "t", "b").await, 1);
        let req = got.await.unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("POST /services/T000/B000/XXXX "), "{req}");
        assert!(lower.contains("content-type: application/json"), "{req}");
        assert_eq!(req.split("\r\n\r\n").nth(1), Some(r#"{"text":"*t*\nb"}"#), "{req}");
    }

    #[tokio::test]
    async fn bark_uses_the_given_group() {
        // rustls 0.23.48+ deprecated ring::default_provider (no PQ support); intentionally kept per Cargo.toml.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (port, got) = serve_once("200 OK").await;
        let cfg = NotifyConfig {
            bark_server: format!("http://127.0.0.1:{port}"),
            bark_key: Some("barkkey".into()),
            ..Default::default()
        };
        assert_eq!(send(&cfg, "iPhone", "t", "b").await, 1);
        let req = got.await.unwrap();
        assert!(req.starts_with("POST /barkkey "), "{req}");
        assert!(req.split("\r\n\r\n").nth(1).is_some_and(|b| b.split('&').any(|p| p == "group=iPhone")), "{req}");
    }

    /// A writer that collects what is logged, for the test's own thread
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn slack_failure_is_logged_without_url() {
        let log = Captured::default();
        let sub = tracing_subscriber::fmt()
            .with_writer({
                let log = log.clone();
                move || log.clone()
            })
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(sub);
        let (port, got) = serve_once("404 Not Found").await;
        assert_eq!(send(&slack_at(port), "ictl", "t", "b").await, 0);
        got.await.unwrap();
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("Slack") && text.contains("404"), "{text}");
        assert!(!text.contains("T000/B000") && !text.contains("127.0.0.1"), "{text}");
    }
}
