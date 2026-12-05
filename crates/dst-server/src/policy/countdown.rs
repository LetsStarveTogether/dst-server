//! Countdown template rendering and monotonic notice scheduling.

use std::{future::Future, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tokio::time::Instant;

use crate::model::Countdown;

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
    notice.validate()?;
    ensure!(
        remaining.is_finite() && remaining >= 0.0,
        "countdown time must be finite and nonnegative"
    );
    let seconds = remaining.ceil();
    let when = format_when(seconds);
    let mut output = String::new();
    let mut characters = notice.template.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '{' if characters.peek() == Some(&'{') => {
                characters.next();
                output.push('{');
            }
            '}' if characters.peek() == Some(&'}') => {
                characters.next();
                output.push('}');
            }
            '{' => {
                let name: String = characters
                    .by_ref()
                    .take_while(|character| *character != '}')
                    .collect();
                let value = match name.as_str() {
                    "remaining" => seconds.to_string(),
                    "minutes" => (seconds / 60.0).ceil().to_string(),
                    "when" => when.clone(),
                    _ => match &notice.parameters[&name] {
                        Value::String(value) => value.clone(),
                        value => value.to_string(),
                    },
                };
                output.push_str(&value);
            }
            character => output.push(character),
        }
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
