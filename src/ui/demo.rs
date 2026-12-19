//! Режим `--demo`: интерфейс на фейковых данных — проверка раскладки и прокрутки.

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::format::format_duration;
use super::{Actions, MainWindow, TrackItem};

pub fn run() -> Result<(), slint::PlatformError> {
    let w = MainWindow::new()?;
    let titles = ["Night Drive", "Deep Blue", "Forest Loop", "Pink Static", "Slow Morning", "Neon Rain"];
    let artists = ["Night Shift", "Ambient Set", "lofi room", "synthwave", "Calm Beats", "City Lights"];
    let tracks: Vec<TrackItem> = (0..500)
        .map(|i| TrackItem {
            id: i,
            title: SharedString::from(format!("{} #{i}", titles[i as usize % titles.len()])),
            artist: artists[i as usize % artists.len()].into(),
            artist_id: 1,
            duration: format_duration(120_000 + (i as u64 * 7_919) % 300_000).into(),
            art: Default::default(),
            liked: i % 3 == 0,
            playable: i % 17 != 5,
            playing: i == 1,
            repost_by: if i % 11 == 4 { "Friend".into() } else { SharedString::new() },
            playlist_id: 0,
        })
        .collect();
    w.set_tracks(ModelRc::new(VecModel::from(tracks)));
    w.set_screen("likes".into());
    w.set_header("Лайки".into());
    w.set_user_name("demo".into());
    w.set_has_track(true);
    w.set_np_id(1);
    w.set_np_title("Deep Blue #1".into());
    w.set_np_artist("Ambient Set".into());
    w.set_is_playing(true);
    w.set_position_text("1:12".into());
    w.set_duration_text("5:02".into());
    w.set_progress(0.24);
    let peaks: Vec<f32> = (0..120).map(|i| 0.25 + 0.7 * ((i as f32 * 0.37).sin() * (i as f32 * 0.11).cos()).abs()).collect();
    w.set_peaks(ModelRc::new(VecModel::from(peaks)));
    w.set_np_color(slint::Color::from_rgb_u8(0x5b, 0x5b, 0xf0));
    let weak = w.as_weak();
    w.global::<Actions>().on_open_now_playing(move || {
        if let Some(w) = weak.upgrade() {
            w.set_now_open(true);
        }
    });
    let weak = w.as_weak();
    w.global::<Actions>().on_close_now_playing(move || {
        if let Some(w) = weak.upgrade() {
            w.set_now_open(false);
        }
    });
    w.run()
}
