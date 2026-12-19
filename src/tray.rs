//! Значок в трее: меню «Пауза»/«Играть», «Следующий», «Выход».

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::player::PlaybackState;

/// Команда из трея.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Toggle,
    Next,
    Quit,
}

/// Подпись пункта «пауза/играть» для текущего состояния.
pub fn menu_label(state: PlaybackState) -> &'static str {
    match state {
        PlaybackState::Playing | PlaybackState::Loading => "Пауза",
        _ => "Играть",
    }
}

pub struct Tray {
    _icon: TrayIcon,
    toggle: MenuItem,
}

impl Tray {
    pub fn set_state(&self, state: PlaybackState) {
        self.toggle.set_text(menu_label(state));
    }
}

fn load_icon() -> Option<Icon> {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png")).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// Создать значок; вызывать из UI-потока (у него цикл сообщений Windows).
pub fn create(on: impl Fn(TrayCommand) + Send + Sync + 'static) -> Option<Tray> {
    let toggle = MenuItem::with_id("toggle", menu_label(PlaybackState::Paused), true, None);
    let next = MenuItem::with_id("next", "Следующий", true, None);
    let quit = MenuItem::with_id("quit", "Выход", true, None);
    let menu = Menu::new();
    menu.append_items(&[&toggle, &next, &PredefinedMenuItem::separator(), &quit]).ok()?;

    let on = std::sync::Arc::new(on);
    let on_menu = on.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| match e.id.as_ref() {
        "toggle" => on_menu(TrayCommand::Toggle),
        "next" => on_menu(TrayCommand::Next),
        "quit" => on_menu(TrayCommand::Quit),
        _ => {}
    })));
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            on(TrayCommand::Show);
        }
    }));

    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("SoundRust")
        .with_icon(load_icon()?)
        .build()
        .map_err(|e| tracing::warn!("трей недоступен: {e}"))
        .ok()?;
    Some(Tray { _icon: icon, toggle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_menu_label_follows_state() {
        assert_eq!(menu_label(PlaybackState::Playing), "Пауза");
        assert_eq!(menu_label(PlaybackState::Paused), "Играть");
    }
}
