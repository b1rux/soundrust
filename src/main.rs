#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> Result<(), slint::PlatformError> {
    if std::env::args().any(|a| a == soundrust::auth::login::LOGIN_ARG) {
        soundrust::auth::login::run_login_window();
    }
    soundrust::paths::migrate_legacy();
    let _log_guard = soundrust::logging::init();
    tracing::info!("запуск");
    if std::env::args().any(|a| a == "--demo") {
        return soundrust::ui::demo::run();
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("soundrust-net")
        .build()
        .expect("tokio");
    soundrust::ui::app::run(rt.handle().clone())
}
