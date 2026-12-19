//! Окно входа (режим `--login`) и его запуск из основного процесса.
//!
//! Окно на WebView2 живёт в отдельном процессе: после входа процесс завершается,
//! и вся память WebView2 освобождается, а его цикл событий не мешает Slint.

use std::process::Stdio;
use std::time::{Duration, Instant};

use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use tokio::io::AsyncReadExt;
use wry::{WebContext, WebViewBuilder};

use super::TokenStore;

pub const LOGIN_ARG: &str = "--login";
const SIGNIN_URL: &str = "https://soundcloud.com/signin";
const COOKIE_URL: &str = "https://soundcloud.com";
const COOKIE_NAME: &str = "oauth_token";
const POLL: Duration = Duration::from_millis(500);

fn webview_dir() -> std::path::PathBuf {
    crate::paths::data_dir().join("webview")
}

/// Достаёт токен из вывода процесса входа (строка `TOKEN <значение>`).
pub fn parse_token(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .filter_map(|l| l.trim_end().strip_prefix("TOKEN "))
        .map(str::trim)
        .find(|t| !t.is_empty())
        .map(String::from)
}

/// Режим `--login`: окно со страницей входа, ждёт cookie `oauth_token`.
/// Код выхода 0 — токен напечатан, 1 — окно закрыто без входа.
pub fn run_login_window() -> ! {
    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Вход в SoundCloud")
        .with_inner_size(tao::dpi::LogicalSize::new(480.0, 640.0))
        .build(&event_loop)
        .expect("окно входа");
    let mut context = WebContext::new(Some(webview_dir()));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(SIGNIN_URL)
        .build(&window)
        .expect("WebView2");

    let mut next_poll = Instant::now() + POLL;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::WaitUntil(next_poll);
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => std::process::exit(1),
            Event::NewEvents(tao::event::StartCause::ResumeTimeReached { .. }) => {
                next_poll = Instant::now() + POLL;
                *flow = ControlFlow::WaitUntil(next_poll);
                let token = webview
                    .cookies_for_url(COOKIE_URL)
                    .ok()
                    .and_then(|cs| cs.into_iter().find(|c| c.name() == COOKIE_NAME))
                    .map(|c| c.value().to_string())
                    .filter(|v| !v.is_empty());
                if let Some(t) = token {
                    use std::io::Write;
                    let mut out = std::io::stdout();
                    let _ = writeln!(out, "TOKEN {t}");
                    let _ = out.flush();
                    std::process::exit(0);
                }
            }
            _ => {}
        }
    })
}

/// Запускает `soundrust.exe --login` и ждёт токен. `Ok(None)` — пользователь закрыл окно.
pub async fn spawn_login() -> std::io::Result<Option<String>> {
    let exe = std::env::current_exe()?;
    let mut child = tokio::process::Command::new(exe)
        .arg(LOGIN_ARG)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_string(&mut out).await?;
    }
    let status = child.wait().await?;
    Ok(if status.success() { parse_token(&out) } else { None })
}

/// Выход: удаляет токен и профиль WebView2 (cookie сайта).
pub fn logout(store: &dyn TokenStore) -> Result<(), String> {
    store.clear()?;
    let dir = webview_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_login_stdout() {
        assert_eq!(parse_token("TOKEN 2-abc\n").as_deref(), Some("2-abc"));
        assert_eq!(parse_token("какой-то лог\nTOKEN 2-xyz\r\n").as_deref(), Some("2-xyz"));
        assert_eq!(parse_token(""), None);
        assert_eq!(parse_token("TOKEN \n"), None);
    }
}
