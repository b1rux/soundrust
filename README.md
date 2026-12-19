# SoundRust

![SoundRust](docs/brand/banner.png)

Лёгкий десктопный клиент SoundCloud для Windows. Нативный интерфейс без браузера внутри: около 12 МБ памяти вместо 600 у вкладки SoundCloud.

![SoundRust: лайки и плеер](docs/screenshots/library.png)

> Неофициальный проект. Не связан с SoundCloud и не одобрен им.

## Что умеет

- Лента подписок, лайки, плейлисты, поиск треков и исполнителей, профили
- Перемешивание по всему списку, а не только по загруженной странице; повтор трека или списка
- Экран «Сейчас играет» с фоном в цвет обложки и волной трека
- Закрытие в трей: окно закрылось, музыка играет
- Медиаклавиши и плитка Windows с названием и обложкой
- Состояние между запусками: последний трек, позиция, громкость

## Установка

1. Скачайте `soundrust-<версия>-windows-x64.zip` со страницы [Releases](../../releases).
2. Распакуйте и запустите `soundrust.exe`.
3. Нажмите «Войти» и войдите в SoundCloud в открывшемся окне.

Нужны Windows 10 или 11 и WebView2 (в Windows 11 уже есть) — он используется только для окна входа.

## Безопасность

- Вход идёт в обычном окне soundcloud.com, пароль программа не видит.
- Токен хранится в Диспетчере учётных данных Windows и не пишется на диск открытым текстом.
- Логи (`%LOCALAPPDATA%\SoundRust\logs`) не содержат токенов и client_id.
- «Выйти» удаляет токен и данные окна входа.

## Сборка из исходников

Нужны Rust 1.88+ и Visual Studio Build Tools с компонентом C++.

```
cargo build --release
```

Готовый файл: `target\release\soundrust.exe`. Тесты: `cargo test`. Демо-режим без входа: `soundrust.exe --demo`.

## Как устроено

Rust, интерфейс на [Slint](https://slint.dev) с программным рендерером, звук через symphonia и cpal, окно входа через wry. SoundCloud отдаёт звук в HLS AAC; плеер качает его по сегментам и заранее подгружает следующий трек.

## Лицензия

[MIT](LICENSE)

---

## English

**SoundRust** is a lightweight, unofficial SoundCloud desktop client for Windows, written in Rust. It uses a native UI instead of an embedded browser, so it takes about 12 MB of RAM instead of the 600+ MB of a SoundCloud browser tab.

Features: feed, likes, playlists, search, artist profiles, shuffle across the whole list, a now-playing screen, close to tray, media keys and the Windows media overlay.

Download the zip from [Releases](../../releases), run `soundrust.exe`, and sign in through the SoundCloud window. Your token is stored in Windows Credential Manager. Build from source with `cargo build --release`.

Not affiliated with or endorsed by SoundCloud. MIT license.
