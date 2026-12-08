//! Opt-in structured logging with API key redaction.
//!
//! Logging is disabled unless `--debug` is passed or `RUST_LOG` is set. Every
//! byte written by the subscriber is scrubbed of the configured API key so a
//! leaked value cannot reach the terminal.

use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::OnceLock;

use tracing_subscriber::EnvFilter;

const REDACTED: &str = "[REDACTED]";

/// The API key to scrub from log output, if one is configured.
static SECRET: OnceLock<String> = OnceLock::new();

/// Install the global tracing subscriber.
///
/// `RUST_LOG` takes precedence; otherwise `debug` enables debug output and the
/// default is warnings only. Calling this twice is harmless.
pub fn init(debug: bool, api_key: Option<&str>) {
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        let _ = SECRET.set(key.to_string());
    }

    let filter = match EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(_) if debug => EnvFilter::new("debug"),
        Err(_) => EnvFilter::new("warn"),
    };

    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(RedactingWriter::stdout)
        .finish();

    // A subscriber may already be installed by the embedding process.
    let _ = tracing::subscriber::set_global_default(subscriber);
}

struct RedactingWriter<W> {
    inner: W,
}

impl RedactingWriter<io::Stdout> {
    fn stdout() -> Self {
        Self {
            inner: io::stdout(),
        }
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match redact(buf, SECRET.get().map(String::as_str)) {
            Cow::Borrowed(_) => self.inner.write(buf),
            Cow::Owned(scrubbed) => {
                self.inner.write_all(&scrubbed)?;
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Replace every occurrence of `secret` in `data` with a placeholder.
fn redact<'a>(data: &'a [u8], secret: Option<&str>) -> Cow<'a, [u8]> {
    let Some(secret) = secret.filter(|secret| !secret.is_empty()) else {
        return Cow::Borrowed(data);
    };
    let needle = secret.as_bytes();
    if find(data, needle).is_none() {
        return Cow::Borrowed(data);
    }

    let mut scrubbed = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some(position) = find(rest, needle) {
        scrubbed.extend_from_slice(&rest[..position]);
        scrubbed.extend_from_slice(REDACTED.as_bytes());
        rest = &rest[position + needle.len()..];
    }
    scrubbed.extend_from_slice(rest);
    Cow::Owned(scrubbed)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_every_occurrence() {
        let scrubbed = redact(b"key=sk-1 and sk-1 again", Some("sk-1"));
        assert_eq!(scrubbed.as_ref(), b"key=[REDACTED] and [REDACTED] again");
    }

    #[test]
    fn keeps_payload_without_secret_borrowed() {
        let scrubbed = redact(b"nothing sensitive", Some("sk-1"));
        assert!(matches!(scrubbed, Cow::Borrowed(_)));
    }

    #[test]
    fn no_secret_returns_input_unchanged() {
        assert_eq!(redact(b"raw", None).as_ref(), b"raw");
        assert_eq!(redact(b"raw", Some("")).as_ref(), b"raw");
    }

    #[test]
    fn writer_forwards_bytes_when_no_secret_is_configured() {
        let mut output = Vec::new();
        {
            let mut writer = RedactingWriter { inner: &mut output };
            writer.write_all(b"plain log line\n").expect("write");
            writer.flush().expect("flush");
        }
        assert_eq!(output, b"plain log line\n");
    }
}
