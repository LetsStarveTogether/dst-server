//! Countdown template rendering and monotonic notice scheduling.

use std::{future::Future, time::Duration};

use anyhow::{Context, Result, bail};
use tokio::time::Instant;

use crate::{
    driver::protocol::stop_notice_fits,
    model::{self, Countdown, Error},
    process::MAX_REQUEST_BYTES,
};

pub(super) fn format_when(seconds: f64) -> String {
    if seconds == 0.0 {
        "即将".to_owned()
    } else if seconds >= 60.0 {
        format!("将在约 {} 分钟后", (seconds / 60.0).ceil())
    } else {
        format!("将在{seconds}秒后")
    }
}

pub fn render_countdown(notice: &Countdown, remaining: f64) -> Result<String> {
    if !remaining.is_finite() || remaining < 0.0 {
        notice.validate()?;
        bail!("countdown time must be finite and nonnegative");
    }
    Ok(render(notice, remaining)?)
}

impl Countdown {
    pub fn validate(&self) -> model::Result<()> {
        // The built-in placeholders are longest at the start of the countdown.
        render(self, self.delay).map(drop)
    }
}

fn render(notice: &Countdown, remaining: f64) -> model::Result<String> {
    let seconds = remaining.ceil();
    let when = format_when(seconds);
    let minutes = (seconds / 60.0).ceil().to_string();
    let remaining = seconds.to_string();
    let too_long = || Error::invalid("notice.template", "encoded countdown exceeds 4096 bytes");
    let mut output = String::new();
    notice.visit_template(|literal, name| {
        let value = match name {
            None => "",
            Some("remaining") => &remaining,
            Some("minutes") => &minutes,
            Some("when") => &when,
            Some(name) => notice.parameters[name].as_str(),
        };
        if literal.len() + value.len() > MAX_REQUEST_BYTES - output.len() {
            return Err(too_long());
        }
        output.push_str(literal);
        output.push_str(value);
        Ok(())
    })?;
    if output.is_empty() {
        return Err(Error::invalid(
            "notice.template",
            "countdown message is empty",
        ));
    }
    if !stop_notice_fits(&output) {
        return Err(too_long());
    }
    Ok(output)
}

/// Slow sends never extend the deadline or replay missed notices. Returning false
/// from send stops the countdown; dropping this future performs no extra send.
pub async fn countdown<F, Fut>(notice: &Countdown, mut send: F) -> Result<bool>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<bool>>,
{
    notice.validate()?;
    let delay = Duration::try_from_secs_f64(notice.delay)?;
    let interval = Duration::try_from_secs_f64(notice.interval)?;
    let deadline = Instant::now()
        .checked_add(delay)
        .context("countdown deadline is out of range")?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !send(render_countdown(notice, remaining.as_secs_f64())?).await? {
            return Ok(false);
        }
        if remaining.is_zero() {
            return Ok(true);
        }
        tokio::time::sleep_until(next_notice(deadline, remaining, interval)).await;
    }
}

pub(crate) fn next_notice(deadline: Instant, remaining: Duration, interval: Duration) -> Instant {
    let offset = remaining.as_nanos().saturating_sub(1) / interval.as_nanos() * interval.as_nanos();
    deadline
        - Duration::new(
            (offset / 1_000_000_000) as u64,
            (offset % 1_000_000_000) as u32,
        )
}

#[test]
fn countdown_limit_includes_escaped_text_and_the_announce_frame() {
    use crate::{driver::protocol::rpc_request, model::MAX_SAFE_INTEGER};
    use serde_json::json;

    let piece = "洞穴\"\\\n\u{1}".repeat(64);
    let expected = format!("{{{piece}}}{piece}0");
    let (_, frame) = rpc_request(
        &ulid::Ulid::nil().to_string(),
        MAX_SAFE_INTEGER,
        "announce",
        &json!({"message":expected,"count":1}),
    )
    .unwrap();
    let padding = "a".repeat(MAX_REQUEST_BYTES - frame.len());
    let mut notice: Countdown = serde_json::from_value(json!({
        "template": "{{{x}}}{x}{remaining}".to_owned() + &padding,
        "delay": 0,
        "parameters": {"x":piece},
    }))
    .unwrap();
    notice.validate().unwrap();
    assert_eq!(render_countdown(&notice, 0.0).unwrap(), expected + &padding);
    assert!(render_countdown(&notice, 10.0).is_err());
    notice.delay = 10.0;
    assert!(notice.validate().is_err());
    notice.template = "{x}".repeat(model::MAX_SOURCE_BYTES / 3);
    assert!(notice.validate().is_err());
    assert!(render_countdown(&notice, 0.0).is_err());
}

#[test]
fn countdown_requires_a_message_after_substitution() {
    let mut notice: Countdown = serde_json::from_value(serde_json::json!({
        "template":"{suffix}","parameters":{"suffix":""}
    }))
    .unwrap();
    assert!(notice.validate().is_err());
    notice.template = "重启{suffix}".into();
    assert_eq!(render_countdown(&notice, 1.0).unwrap(), "重启");
}
