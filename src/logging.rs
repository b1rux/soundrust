//! Логирование в файл с маскировкой секретов.

use std::io::{self, Write};
use std::sync::LazyLock;

use regex::Regex;
use tracing_appender::rolling::{Builder, Rotation};
use tracing_subscriber::fmt::MakeWriter;

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(OAuth |TOKEN |oauth_token=|client_id=)[^\s&;"']+"#).unwrap()
});

/// Заменяет значения токена и client_id на `***`.
pub fn redact(s: &str) -> String {
    SECRET.replace_all(s, "${1}***").into_owned()
}

/// Писатель, маскирующий секреты перед записью в файл.
struct Redacting<W>(W);

impl<W: Write> Write for Redacting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        self.0.write_all(redact(&text).as_bytes())?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

struct RedactingMaker<M>(M);

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for RedactingMaker<M> {
    type Writer = Redacting<M::Writer>;
    fn make_writer(&'a self) -> Self::Writer {
        Redacting(self.0.make_writer())
    }
}

/// Лог в `logs_dir()\soundrust.log`, суточная ротация, хранится 3 файла.
/// Возвращаемый guard нужно держать до конца работы программы.
pub fn init() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let appender = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix("soundrust")
        .filename_suffix("log")
        .max_log_files(3)
        .build(crate::paths::logs_dir())
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = tracing_subscriber::EnvFilter::try_from_env("SOUNDRUST_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(RedactingMaker(writer))
        .try_init()
        .ok()?;
    Some(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hides_tokens() {
        assert_eq!(redact("Authorization: OAuth 2-abc123"), "Authorization: OAuth ***");
        assert_eq!(redact("?client_id=XYZ&x=1"), "?client_id=***&x=1");
        assert_eq!(redact("cookie oauth_token=2-secret; other=1"), "cookie oauth_token=***; other=1");
        assert_eq!(redact("TOKEN 2-abc"), "TOKEN ***");
        assert_eq!(redact("nothing here"), "nothing here");
    }
}
