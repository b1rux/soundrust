//! Связка интерфейса Slint с API, плеером, очередью и состоянием.
//!
//! Всё изменяемое состояние живёт в `App` в UI-потоке. Сетевые запросы идут в
//! tokio, результаты возвращаются в UI-поток через `post`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::runtime::Handle;

use super::images::{ImageLoader, LoadHandle, Pixels};
use super::logic::{self, Card, Debouncer, Row};
use super::{Actions, CardItem, MainWindow, TrackItem};
use crate::api::models::{ArtSize, FeedItem, Page, Playlist, Track, TrackOrStub, User, UserShort};
use crate::api::{ApiError, Client};
use crate::auth::{KeyringStore, TokenStore, login};
use crate::cache::{DEFAULT_LIMIT, DiskCache};
use crate::likes::LikeStore;
use crate::player::{PlaybackState, Player, PlayerCommand, PlayerEvent};
use crate::queue::{Queue, QueueSource, Repeat};
use crate::media_keys::MediaKey;
use crate::state::AppState;
use crate::tray::TrayCommand;
use crate::ui::format::format_duration;

const ROW_PX: f32 = 52.0;
/// Предзагрузка следующего трека за 10 секунд до конца.
const PRELOAD_BEFORE_MS: u64 = 10_000;
const SAVE_EVERY: Duration = Duration::from_secs(10);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Выполнить действие с `App` в UI-потоке (из любого потока).
fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|a| {
        if let Some(app) = a.borrow_mut().as_mut() {
            f(app);
        }
    });
}

/// Что показывает список.
#[derive(Debug, Clone, PartialEq)]
enum Content {
    Feed,
    Likes(u64),
    Playlists,
    Playlist(u64),
    SearchTracks(String),
    SearchUsers(String),
    UserTracks(u64),
    UserPlaylists(u64),
}

impl Content {
    fn cache_key(&self) -> Option<&'static str> {
        match self {
            Content::Feed => Some("screen:feed"),
            Content::Likes(_) => Some("screen:likes"),
            Content::Playlists => Some("screen:playlists"),
            _ => None,
        }
    }

    fn queue_source(&self) -> QueueSource {
        match self {
            Content::Feed => QueueSource::Feed,
            Content::Likes(_) => QueueSource::Likes,
            Content::Playlist(id) => QueueSource::Playlist(*id),
            Content::SearchTracks(q) => QueueSource::Search(q.clone()),
            Content::UserTracks(id) => QueueSource::UserTracks(*id),
            _ => QueueSource::Feed,
        }
    }

    fn is_cards(&self) -> bool {
        matches!(self, Content::Playlists | Content::SearchUsers(_) | Content::UserPlaylists(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    Feed,
    Likes,
    Playlists,
    Playlist(u64, String),
    Search,
    Profile(u64),
}

/// Данные страницы списка; форма для кэша.
#[derive(Clone, Serialize, Deserialize)]
enum ListData {
    Tracks(Vec<Track>),
    Feed(Vec<CachedFeed>),
    Playlists(Vec<Playlist>),
    Users(Vec<User>),
}

#[derive(Clone, Serialize, Deserialize)]
enum CachedFeed {
    Track(Track, Option<UserShort>),
    Playlist(Playlist, Option<UserShort>),
}

impl CachedFeed {
    fn from_items(items: Vec<FeedItem>) -> Vec<Self> {
        items
            .into_iter()
            .filter_map(|i| match i {
                FeedItem::Track { track, reposted_by } => Some(CachedFeed::Track(track, reposted_by)),
                FeedItem::Playlist { playlist, reposted_by } => Some(CachedFeed::Playlist(playlist, reposted_by)),
                FeedItem::Other => None,
            })
            .collect()
    }

    fn to_item(&self) -> FeedItem {
        match self.clone() {
            CachedFeed::Track(track, reposted_by) => FeedItem::Track { track, reposted_by },
            CachedFeed::Playlist(playlist, reposted_by) => FeedItem::Playlist { playlist, reposted_by },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedPage {
    data: ListData,
    next: Option<String>,
}

/// Всё, что нужно фоновым задачам (Send + Clone).
#[derive(Clone)]
struct Ctx {
    rt: Handle,
    client: Client,
    cache: Arc<DiskCache>,
    loader: ImageLoader,
    likes: Arc<Mutex<LikeStore>>,
    player: Player,
    store: Arc<KeyringStore>,
}

async fn fetch(client: &Client, content: &Content, next: Option<&str>) -> Result<CachedPage, ApiError> {
    let tracks = |p: Page<Track>| CachedPage { data: ListData::Tracks(p.collection), next: p.next_href };
    Ok(match content {
        Content::Feed => {
            let p = client.feed(next).await?;
            CachedPage { data: ListData::Feed(CachedFeed::from_items(p.collection)), next: p.next_href }
        }
        Content::Likes(me) => tracks(client.likes(*me, next).await?),
        Content::Playlists => {
            let p = client.my_playlists(next).await?;
            CachedPage { data: ListData::Playlists(p.collection), next: p.next_href }
        }
        Content::Playlist(id) => {
            let p = client.playlist(*id).await?;
            let list = p
                .tracks
                .into_iter()
                .filter_map(|t| match t {
                    TrackOrStub::Full(t) => Some(t),
                    TrackOrStub::Stub { .. } => None,
                })
                .collect();
            CachedPage { data: ListData::Tracks(list), next: None }
        }
        Content::SearchTracks(q) => tracks(client.search_tracks(q, next).await?),
        Content::SearchUsers(q) => {
            let p = client.search_users(q, next).await?;
            CachedPage { data: ListData::Users(p.collection), next: p.next_href }
        }
        Content::UserTracks(id) => tracks(client.user_tracks(*id, next).await?),
        Content::UserPlaylists(id) => {
            let p = client.user_playlists(*id, next).await?;
            CachedPage { data: ListData::Playlists(p.collection), next: p.next_href }
        }
    })
}

/// Треки следующей страницы для очереди.
async fn fetch_queue_page(client: &Client, source: &QueueSource, me: u64, href: &str) -> Result<Page<Track>, ApiError> {
    match source {
        QueueSource::Feed => {
            let p = client.feed(Some(href)).await?;
            let collection = p
                .collection
                .into_iter()
                .filter_map(|i| match i {
                    FeedItem::Track { track, .. } => Some(track),
                    _ => None,
                })
                .collect();
            Ok(Page { collection, next_href: p.next_href })
        }
        QueueSource::Likes => client.likes(me, Some(href)).await,
        QueueSource::Search(q) => client.search_tracks(q, Some(href)).await,
        QueueSource::UserTracks(id) => client.user_tracks(*id, Some(href)).await,
        QueueSource::Playlist(_) => Ok(Page { collection: vec![], next_href: None }),
    }
}

/// Больше этого для перемешивания не грузим: ~2000 треков.
const MAX_SHUFFLE_PAGES: usize = 40;

/// Догрузить все страницы источника (для перемешивания всего списка).
async fn fetch_all(client: &Client, source: &QueueSource, me: u64, mut list: Vec<Track>, href: String) -> (Vec<Track>, Option<String>) {
    let mut next = Some(href);
    for _ in 0..MAX_SHUFFLE_PAGES {
        let Some(h) = next.take() else { break };
        match fetch_queue_page(client, source, me, &h).await {
            Ok(p) => {
                list.extend(p.collection);
                next = p.next_href;
            }
            Err(e) => {
                tracing::warn!("список догружен не полностью: {e}");
                next = Some(h);
                break;
            }
        }
    }
    (list, next)
}

fn to_item(r: &Row) -> TrackItem {
    TrackItem {
        id: logic::ui_id(r.id),
        title: r.title.as_str().into(),
        artist: r.artist.as_str().into(),
        artist_id: logic::ui_id(r.artist_id),
        duration: r.duration.as_str().into(),
        art: Default::default(),
        liked: r.liked,
        playable: r.playable,
        playing: r.playing,
        repost_by: r.repost_by.as_str().into(),
        playlist_id: logic::ui_id(r.playlist_id),
    }
}

fn to_card(c: &Card) -> CardItem {
    CardItem { id: logic::ui_id(c.id), title: c.title.as_str().into(), subtitle: c.subtitle.as_str().into(), art: Default::default() }
}

fn pixels_to_image(px: Pixels) -> slint::Image {
    slint::Image::from_rgba8(px)
}

struct App {
    w: slint::Weak<MainWindow>,
    tray: Option<crate::tray::Tray>,
    media: Option<crate::media_keys::MediaKeys>,
    ctx: Ctx,
    me: Option<User>,
    screen: Screen,
    nav: Vec<Screen>,
    content: Option<Content>,
    list_gen: u64,
    rows: Rc<VecModel<TrackItem>>,
    row_tracks: Vec<Option<Track>>,
    cards: Rc<VecModel<CardItem>>,
    art_urls: Vec<Option<String>>,
    img_handles: HashMap<usize, LoadHandle>,
    img_loaded: HashSet<usize>,
    next_href: Option<String>,
    loading: bool,
    queue: Option<Queue>,
    queue_loading: bool,
    current: Option<Track>,
    position_ms: u64,
    preloaded_for: Option<u64>,
    state: AppState,
    last_save: Instant,
    search_q: String,
    search_tab: String,
    profile_tab: String,
    profile: Option<User>,
    following: bool,
    debouncer: Debouncer,
    toast_timer: slint::Timer,
}

impl App {
    fn win(&self) -> Option<MainWindow> {
        self.w.upgrade()
    }

    fn scale(&self) -> f32 {
        self.win().map(|w| w.window().scale_factor()).unwrap_or(1.0)
    }

    fn toast(&mut self, text: &str) {
        if let Some(w) = self.win() {
            w.set_toast(text.into());
        }
        let weak = self.w.clone();
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(2500), move || {
            if let Some(w) = weak.upgrade() {
                w.set_toast(SharedString::new());
            }
        });
    }

    /// Общая реакция на ошибку API.
    fn api_error(&mut self, e: &ApiError) {
        tracing::warn!("ошибка API: {e}");
        match e {
            ApiError::Unauthorized => {
                if let Some(w) = self.win() {
                    w.set_banner("Сессия истекла — войдите снова".into());
                }
            }
            ApiError::Network(_) => self.toast("Нет соединения"),
            ApiError::Http(403) => self.toast("SoundCloud не разрешил это действие"),
            _ => self.toast("Не удалось загрузить"),
        }
    }

    // ---------- вход ----------

    fn start_login(&mut self) {
        if let Some(w) = self.win() {
            w.set_login_busy(true);
            w.set_login_status(SharedString::new());
        }
        let ctx = self.ctx.clone();
        self.ctx.rt.spawn(async move {
            let result = login::spawn_login().await;
            post(move |app| {
                if let Some(w) = app.win() {
                    w.set_login_busy(false);
                }
                match result {
                    Ok(Some(token)) => {
                        if let Err(e) = ctx.store.save(&token) {
                            tracing::warn!("токен не сохранён: {e}");
                        }
                        ctx.client.set_token(Some(token));
                        if let Some(w) = app.win() {
                            w.set_banner(SharedString::new());
                        }
                        app.start_session();
                    }
                    Ok(None) => {
                        if let Some(w) = app.win() {
                            w.set_login_status("Вход отменён".into());
                        }
                    }
                    Err(e) => {
                        tracing::warn!("окно входа: {e}");
                        if let Some(w) = app.win() {
                            w.set_login_status("Не удалось открыть окно входа".into());
                        }
                    }
                }
            });
        });
    }

    fn start_session(&mut self) {
        let client = self.ctx.client.clone();
        self.ctx.rt.spawn(async move {
            let me = client.me().await;
            post(move |app| match me {
                Ok(me) => app.on_me(me),
                Err(ApiError::Unauthorized) => {
                    let _ = app.ctx.store.clear();
                    app.ctx.client.set_token(None);
                    if let Some(w) = app.win() {
                        w.set_screen("login".into());
                        w.set_login_status("Сессия истекла — войдите снова".into());
                    }
                }
                Err(e) => {
                    // Нет сети: показываем экраны из кэша, данные подтянутся позже.
                    app.api_error(&e);
                    app.open_screen(Screen::Feed, false);
                }
            });
        });
    }

    fn on_me(&mut self, me: User) {
        if let Some(w) = self.win() {
            w.set_user_name(me.username.as_str().into());
        }
        if let Some(url) = me.avatar_url.clone() {
            let size = (32.0 * self.scale()) as u32;
            self.ctx.loader.request(&url, size, |px| {
                post(move |app| {
                    if let Some(w) = app.win() {
                        w.set_user_avatar(pixels_to_image(px));
                    }
                })
            });
        }
        let me_id = me.id;
        self.me = Some(me);
        self.open_screen(Screen::Feed, false);
        self.load_all_likes(me_id);
        self.restore_last_track();
    }

    fn logout(&mut self) {
        self.ctx.player.send(PlayerCommand::Stop);
        if let Err(e) = login::logout(self.ctx.store.as_ref()) {
            tracing::warn!("выход: {e}");
        }
        self.ctx.client.set_token(None);
        self.me = None;
        self.queue = None;
        self.current = None;
        if let Some(w) = self.win() {
            w.set_has_track(false);
            w.set_now_open(false);
            w.set_banner(SharedString::new());
            w.set_screen("login".into());
            w.set_login_status(SharedString::new());
        }
    }

    // ---------- лайки ----------

    fn load_all_likes(&mut self, me: u64) {
        let (client, likes) = (self.ctx.client.clone(), self.ctx.likes.clone());
        self.ctx.rt.spawn(async move {
            let mut ids = Vec::new();
            let mut next: Option<String> = None;
            loop {
                match client.likes(me, next.as_deref()).await {
                    Ok(p) => {
                        ids.extend(p.collection.iter().map(|t| t.id));
                        match p.next_href {
                            Some(n) => next = Some(n),
                            None => break,
                        }
                    }
                    Err(e) => {
                        tracing::warn!("лайки не загрузились: {e}");
                        return;
                    }
                }
            }
            likes.lock().unwrap().set_all(ids);
            post(|app| app.refresh_liked());
        });
    }

    fn refresh_liked(&mut self) {
        let likes = self.ctx.likes.lock().unwrap();
        for i in 0..self.rows.row_count() {
            if let Some(mut r) = self.rows.row_data(i) {
                let l = likes.is_liked(logic::from_ui(r.id));
                if r.liked != l && r.playlist_id == 0 {
                    r.liked = l;
                    self.rows.set_row_data(i, r);
                }
            }
        }
        if let (Some(w), Some(t)) = (self.win(), &self.current) {
            w.set_np_liked(likes.is_liked(t.id));
        }
    }

    fn toggle_like(&mut self, id: u64) {
        let track = self.find_track(id);
        let (client, likes) = (self.ctx.client.clone(), self.ctx.likes.clone());
        let fut = logic::apply_like(likes, id, move |liked| async move {
            if liked { client.like(id).await } else { client.unlike(id).await }
        });
        // Сразу отражаем оптимистичное состояние.
        let liked_now = !self.ctx.likes.lock().unwrap().is_liked(id);
        self.after_like(id, liked_now, track.clone());
        self.ctx.rt.spawn(async move {
            let result = fut.await;
            post(move |app| {
                if let Err(e) = result {
                    tracing::warn!("лайк не сохранён: {e}");
                    app.after_like(id, !liked_now, track);
                    app.toast("Не удалось");
                }
            });
        });
    }

    fn after_like(&mut self, id: u64, liked: bool, track: Option<Track>) {
        if self.content.as_ref().is_some_and(|c| matches!(c, Content::Likes(_))) {
            if !liked {
                if let Some(i) = (0..self.rows.row_count()).find(|&i| self.rows.row_data(i).is_some_and(|r| logic::from_ui(r.id) == id)) {
                    self.remove_row(i);
                }
            } else if let Some(t) = track
                && !self.row_tracks.iter().flatten().any(|x| x.id == id)
            {
                self.insert_row(0, &t);
            }
        }
        self.refresh_liked();
        if let (Some(w), Some(t)) = (self.win(), &self.current)
            && t.id == id
        {
            w.set_np_liked(liked);
        }
    }

    fn remove_row(&mut self, i: usize) {
        self.rows.remove(i);
        self.row_tracks.remove(i);
        self.art_urls.remove(i);
        self.img_handles.clear();
        self.img_loaded.clear();
        self.request_images(0.0);
    }

    fn insert_row(&mut self, i: usize, t: &Track) {
        let row = logic::track_row(t, &self.ctx.likes.lock().unwrap(), None, self.current.as_ref().map(|c| c.id));
        self.rows.insert(i, to_item(&row));
        self.row_tracks.insert(i, Some(t.clone()));
        self.art_urls.insert(i, row.art_url);
        self.img_handles.clear();
        self.img_loaded.clear();
        self.request_images(0.0);
    }

    fn find_track(&self, id: u64) -> Option<Track> {
        self.current
            .iter()
            .chain(self.row_tracks.iter().flatten())
            .find(|t| t.id == id)
            .cloned()
            .or_else(|| self.queue.as_ref().and_then(|q| q.upcoming(usize::MAX).into_iter().find(|t| t.id == id).cloned()))
    }

    // ---------- экраны и списки ----------

    fn open_screen(&mut self, screen: Screen, push: bool) {
        if push && self.screen != screen {
            self.nav.push(self.screen.clone());
        }
        if !push {
            self.nav.clear();
        }
        self.screen = screen.clone();
        let Some(w) = self.win() else { return };
        w.set_can_go_back(!self.nav.is_empty());
        w.set_menu_open(false);
        let me = self.me.as_ref().map(|m| m.id).unwrap_or(0);
        let (name, header, content) = match &screen {
            Screen::Feed => ("feed", "Лента".to_string(), Some(Content::Feed)),
            Screen::Likes => ("likes", "Лайки".to_string(), Some(Content::Likes(me))),
            Screen::Playlists => ("playlists", "Плейлисты".to_string(), Some(Content::Playlists)),
            Screen::Playlist(id, title) => ("playlist", title.clone(), Some(Content::Playlist(*id))),
            Screen::Search => ("search", "Поиск".to_string(), self.search_content()),
            Screen::Profile(id) => ("profile", String::new(), Some(self.profile_content(*id))),
        };
        w.set_screen(name.into());
        w.set_header(header.as_str().into());
        if let Screen::Profile(id) = screen {
            self.load_profile(id);
        }
        self.set_content(content);
    }

    fn search_content(&self) -> Option<Content> {
        let q = self.search_q.trim();
        if q.is_empty() {
            return None;
        }
        Some(if self.search_tab == "users" { Content::SearchUsers(q.into()) } else { Content::SearchTracks(q.into()) })
    }

    fn profile_content(&self, id: u64) -> Content {
        if self.profile_tab == "playlists" { Content::UserPlaylists(id) } else { Content::UserTracks(id) }
    }

    /// Сбрасывает список и загружает первую страницу (сначала из кэша).
    fn set_content(&mut self, content: Option<Content>) {
        self.list_gen += 1;
        self.rows.set_vec(Vec::new());
        self.cards.set_vec(Vec::new());
        self.row_tracks.clear();
        self.art_urls.clear();
        self.img_handles.clear();
        self.img_loaded.clear();
        self.next_href = None;
        self.content = content.clone();
        let Some(w) = self.win() else { return };
        w.set_cards_round(matches!(content, Some(Content::SearchUsers(_))));
        w.set_can_play_all(matches!(
            content,
            Some(Content::Feed | Content::Likes(_) | Content::Playlist(_) | Content::SearchTracks(_) | Content::UserTracks(_))
        ));
        let empty = match &content {
            None if self.screen == Screen::Search => "Начните вводить название трека или исполнителя",
            _ => "",
        };
        w.set_empty_text(empty.into());
        let Some(content) = content else {
            w.set_loading(false);
            return;
        };
        if let Some(key) = content.cache_key()
            && let Some(cached) = self.ctx.cache.get_json::<CachedPage>(key)
        {
            self.apply_page(self.list_gen, cached, false);
        }
        self.loading = true;
        w.set_loading(true);
        let (gen_now, client, cache) = (self.list_gen, self.ctx.client.clone(), self.ctx.cache.clone());
        self.ctx.rt.spawn(async move {
            let result = fetch(&client, &content, None).await;
            if let (Ok(page), Some(key)) = (&result, content.cache_key()) {
                let _ = cache.put_json(key, page);
            }
            post(move |app| match result {
                Ok(page) => app.apply_page(gen_now, page, false),
                Err(e) => {
                    if app.list_gen == gen_now {
                        app.loading = false;
                        if let Some(w) = app.win() {
                            w.set_loading(false);
                        }
                    }
                    app.api_error(&e);
                }
            });
        });
    }

    fn load_more(&mut self) {
        let (Some(content), Some(next)) = (self.content.clone(), self.next_href.clone()) else { return };
        if self.loading {
            return;
        }
        self.loading = true;
        if let Some(w) = self.win() {
            w.set_loading(true);
        }
        let (gen_now, client) = (self.list_gen, self.ctx.client.clone());
        self.ctx.rt.spawn(async move {
            let result = fetch(&client, &content, Some(&next)).await;
            post(move |app| match result {
                Ok(page) => app.apply_page(gen_now, page, true),
                Err(e) => {
                    app.loading = false;
                    if let Some(w) = app.win() {
                        w.set_loading(false);
                    }
                    app.api_error(&e);
                }
            });
        });
    }

    fn apply_page(&mut self, gen_now: u64, page: CachedPage, append: bool) {
        if gen_now != self.list_gen {
            return;
        }
        if !append {
            self.rows.set_vec(Vec::new());
            self.cards.set_vec(Vec::new());
            self.row_tracks.clear();
            self.art_urls.clear();
            self.img_handles.clear();
            self.img_loaded.clear();
        }
        self.loading = false;
        self.next_href = page.next;
        let playing = self.current.as_ref().map(|t| t.id);
        let likes = self.ctx.likes.lock().unwrap();
        match page.data {
            ListData::Tracks(list) => {
                for t in list {
                    let r = logic::track_row(&t, &likes, None, playing);
                    self.rows.push(to_item(&r));
                    self.art_urls.push(r.art_url);
                    self.row_tracks.push(Some(t));
                }
            }
            ListData::Feed(items) => {
                let items: Vec<FeedItem> = items.iter().map(CachedFeed::to_item).collect();
                let (rows, tracks) = logic::feed_rows(&items, &likes);
                for (mut r, t) in rows.into_iter().zip(tracks) {
                    r.playing = playing.is_some() && t.as_ref().map(|t| t.id) == playing;
                    self.rows.push(to_item(&r));
                    self.art_urls.push(r.art_url);
                    self.row_tracks.push(t);
                }
            }
            ListData::Playlists(list) => {
                for p in list {
                    let c = logic::playlist_card(&p);
                    self.cards.push(to_card(&c));
                    self.art_urls.push(c.art_url);
                }
            }
            ListData::Users(list) => {
                for u in list {
                    let c = logic::user_card(&u);
                    self.cards.push(to_card(&c));
                    self.art_urls.push(c.art_url);
                }
            }
        }
        drop(likes);
        if let Some(w) = self.win() {
            w.set_loading(false);
            let empty = self.rows.row_count() == 0 && self.cards.row_count() == 0;
            w.set_empty_text(if empty { "Здесь пока пусто".into() } else { SharedString::new() });
        }
        self.request_images(0.0);
    }

    /// Обложки для строк рядом с видимой зоной; дальние картинки выгружаются.
    fn request_images(&mut self, scroll_px: f32) {
        let first = (scroll_px / ROW_PX) as usize;
        let want = first.saturating_sub(8)..(first + 30).min(self.art_urls.len());
        let keep = first.saturating_sub(60)..first + 90;
        let cards = self.content.as_ref().is_some_and(Content::is_cards);
        // Отмена запросов для ушедших далеко строк и выгрузка их картинок.
        let far: Vec<usize> = self.img_handles.keys().copied().filter(|i| !keep.contains(i)).collect();
        for i in far {
            if let Some(h) = self.img_handles.remove(&i) {
                h.cancel();
            }
        }
        let unload: Vec<usize> = self.img_loaded.iter().copied().filter(|i| !keep.contains(i)).collect();
        for i in unload {
            self.img_loaded.remove(&i);
            if cards {
                if let Some(mut c) = self.cards.row_data(i) {
                    c.art = Default::default();
                    self.cards.set_row_data(i, c);
                }
            } else if let Some(mut r) = self.rows.row_data(i) {
                r.art = Default::default();
                self.rows.set_row_data(i, r);
            }
        }
        let size = ((if cards { 48.0 } else { 40.0 }) * self.scale()) as u32;
        for i in want {
            if self.img_handles.contains_key(&i) || self.img_loaded.contains(&i) {
                continue;
            }
            let Some(Some(url)) = self.art_urls.get(i).cloned() else { continue };
            let gen_now = self.list_gen;
            let h = self.ctx.loader.request(&url, size, move |px| {
                post(move |app| {
                    if app.list_gen != gen_now {
                        return;
                    }
                    app.img_handles.remove(&i);
                    app.img_loaded.insert(i);
                    let img = pixels_to_image(px);
                    if cards {
                        if let Some(mut c) = app.cards.row_data(i) {
                            c.art = img;
                            app.cards.set_row_data(i, c);
                        }
                    } else if let Some(mut r) = app.rows.row_data(i) {
                        r.art = img;
                        app.rows.set_row_data(i, r);
                    }
                })
            });
            self.img_handles.insert(i, h);
        }
    }

    fn on_scrolled(&mut self, pos: f32, max: f32) {
        self.request_images(pos);
        if logic::near_end(pos, max) && self.next_href.is_some() {
            self.load_more();
        }
    }

    // ---------- профиль ----------

    fn load_profile(&mut self, id: u64) {
        self.profile = None;
        if let Some(w) = self.win() {
            w.set_profile_name(SharedString::new());
            w.set_profile_sub(SharedString::new());
            w.set_profile_art(Default::default());
            w.set_is_me(self.me.as_ref().is_some_and(|m| m.id == id));
        }
        let client = self.ctx.client.clone();
        let is_me = self.me.as_ref().is_some_and(|m| m.id == id);
        self.ctx.rt.spawn(async move {
            let user = client.user(id).await;
            let following = if is_me { Ok(false) } else { client.is_following(id).await };
            post(move |app| {
                if app.screen != Screen::Profile(id) {
                    return;
                }
                match user {
                    Ok(u) => {
                        if let Some(w) = app.win() {
                            w.set_profile_name(u.username.as_str().into());
                            w.set_profile_sub(format!("{} подписчиков · {} треков", u.followers_count, u.track_count).into());
                        }
                        if let Some(url) = u.avatar_url.clone() {
                            let size = (36.0 * app.scale()) as u32;
                            app.ctx.loader.request(&url, size, move |px| {
                                post(move |app| {
                                    if app.screen == Screen::Profile(id)
                                        && let Some(w) = app.win()
                                    {
                                        w.set_profile_art(pixels_to_image(px));
                                    }
                                })
                            });
                        }
                        app.profile = Some(u);
                    }
                    Err(e) => app.api_error(&e),
                }
                app.following = following.unwrap_or(false);
                if let Some(w) = app.win() {
                    w.set_following(app.following);
                }
            });
        });
    }

    fn toggle_follow(&mut self) {
        let Screen::Profile(id) = self.screen else { return };
        let now = !self.following;
        self.following = now;
        if let Some(w) = self.win() {
            w.set_following(now);
        }
        let client = self.ctx.client.clone();
        self.ctx.rt.spawn(async move {
            let r = if now { client.follow(id).await } else { client.unfollow(id).await };
            post(move |app| {
                if let Err(e) = r {
                    app.following = !now;
                    if let Some(w) = app.win() {
                        w.set_following(!now);
                    }
                    app.api_error(&e);
                }
            });
        });
    }

    // ---------- воспроизведение ----------

    fn play_row(&mut self, row: usize) {
        let Some(content) = self.content.clone() else { return };
        let (list, start) = logic::queue_from_rows(&self.row_tracks, row);
        let mut q = Queue::from_list(content.queue_source(), list, self.next_href.clone(), start);
        q.set_repeat(self.state.repeat);
        q.set_shuffle(self.state.shuffle);
        self.state.queue_source = Some(q.source().clone());
        self.queue = Some(q);
        self.play_current(0, true);
    }

    /// «Играть»: весь список; с перемешиванием — догрузить всё и начать со случайного.
    fn play_all(&mut self) {
        let Some(content) = self.content.clone() else { return };
        let list: Vec<Track> = self.row_tracks.iter().flatten().cloned().collect();
        let source = content.queue_source();
        if self.state.shuffle
            && let Some(href) = self.next_href.clone()
        {
            self.toast("Загружаю весь список…");
            let me = self.me.as_ref().map(|m| m.id).unwrap_or(0);
            let client = self.ctx.client.clone();
            self.ctx.rt.spawn(async move {
                let (all, next) = fetch_all(&client, &source, me, list, href).await;
                post(move |app| app.start_queue(source, all, next));
            });
            return;
        }
        self.start_queue(source, list, self.next_href.clone());
    }

    /// Плейлист целиком, не открывая его.
    fn play_playlist(&mut self, id: u64) {
        let client = self.ctx.client.clone();
        self.ctx.rt.spawn(async move {
            let r = client.playlist(id).await;
            post(move |app| match r {
                Ok(p) => {
                    let list = p
                        .tracks
                        .into_iter()
                        .filter_map(|t| match t {
                            TrackOrStub::Full(t) => Some(t),
                            TrackOrStub::Stub { .. } => None,
                        })
                        .collect();
                    app.start_queue(QueueSource::Playlist(id), list, None);
                }
                Err(e) => app.api_error(&e),
            });
        });
    }

    fn start_queue(&mut self, source: QueueSource, list: Vec<Track>, next: Option<String>) {
        if list.is_empty() {
            self.toast("Здесь нечего играть");
            return;
        }
        let mut q = Queue::from_list(source, list, next, 0);
        q.set_repeat(self.state.repeat);
        q.set_shuffle(self.state.shuffle);
        if self.state.shuffle {
            q.shuffle_all();
        }
        self.state.queue_source = Some(q.source().clone());
        self.queue = Some(q);
        self.play_current(0, true);
    }

    /// Загружает текущий трек очереди в плеер.
    fn play_current(&mut self, start_ms: u64, autoplay: bool) {
        let Some(track) = self.queue.as_ref().and_then(|q| q.current()).cloned() else { return };
        self.set_current(&track);
        self.position_ms = start_ms;
        self.preloaded_for = None;
        let Some(tr) = track.select_transcoding().cloned() else { return };
        let client = self.ctx.client.clone();
        self.ctx.rt.spawn(async move {
            let url = client.stream_url(&track, &tr).await;
            post(move |app| {
                if app.current.as_ref().map(|t| t.id) != Some(track.id) {
                    return;
                }
                match url.ok().and_then(|u| logic::load_command(&track, u, start_ms, autoplay)) {
                    Some(cmd) => app.ctx.player.send(cmd),
                    None => app.toast("Не удалось воспроизвести трек"),
                }
            });
        });
        self.fetch_queue_more();
        self.save_state();
    }

    fn set_current(&mut self, t: &Track) {
        self.current = Some(t.clone());
        self.state.last_track_id = Some(t.id);
        let liked = self.ctx.likes.lock().unwrap().is_liked(t.id);
        let Some(w) = self.win() else { return };
        w.set_has_track(true);
        w.set_np_id(logic::ui_id(t.id));
        w.set_np_title(t.title.as_str().into());
        w.set_np_artist(t.user.username.as_str().into());
        w.set_np_liked(liked);
        w.set_duration_text(format_duration(t.duration_ms).into());
        w.set_position_text("0:00".into());
        w.set_progress(0.0);
        w.set_np_art(Default::default());
        w.set_np_art_large(Default::default());
        w.set_peaks(ModelRc::new(VecModel::from(vec![0.15f32; 120])));
        for i in 0..self.rows.row_count() {
            if let Some(mut r) = self.rows.row_data(i) {
                let p = logic::from_ui(r.id) == t.id && r.playlist_id == 0;
                if r.playing != p {
                    r.playing = p;
                    self.rows.set_row_data(i, r);
                }
            }
        }
        self.update_media_meta();
        let id = t.id;
        let scale = self.scale();
        if let Some(url) = t.artwork(ArtSize::Small) {
            self.ctx.loader.request(&url, (48.0 * scale) as u32, move |px| {
                post(move |app| {
                    if app.current.as_ref().map(|c| c.id) == Some(id)
                        && let Some(w) = app.win()
                    {
                        w.set_np_art(pixels_to_image(px));
                    }
                })
            });
        }
        if let Some(url) = t.artwork(ArtSize::Large) {
            self.ctx.loader.request(&url, (300.0 * scale).min(600.0) as u32, move |px| {
                let color = logic::cover_color(&px);
                post(move |app| {
                    if app.current.as_ref().map(|c| c.id) == Some(id)
                        && let Some(w) = app.win()
                    {
                        w.set_np_art_large(pixels_to_image(px));
                        w.set_np_color(slint::Color::from_rgb_u8(color[0], color[1], color[2]));
                    }
                })
            });
        }
        if let Some(url) = t.waveform_url.clone() {
            let (client, cache) = (self.ctx.client.clone(), self.ctx.cache.clone());
            self.ctx.rt.spawn(async move {
                let key = format!("wave:{id}");
                let peaks = match cache.get_json::<Vec<f32>>(&key) {
                    Some(p) => Some(p),
                    None => {
                        let p = client.waveform(&url).await.ok();
                        if let Some(p) = &p {
                            let _ = cache.put_json(&key, p);
                        }
                        p
                    }
                };
                if let Some(peaks) = peaks {
                    post(move |app| {
                        if app.current.as_ref().map(|c| c.id) == Some(id)
                            && let Some(w) = app.win()
                        {
                            w.set_peaks(ModelRc::new(VecModel::from(peaks)));
                        }
                    });
                }
            });
        }
    }

    /// Догружает следующую страницу источника очереди, если пора.
    fn fetch_queue_more(&mut self) {
        if self.queue_loading {
            return;
        }
        let Some(q) = &self.queue else { return };
        let Some(href) = q.needs_more().map(String::from) else { return };
        let source = q.source().clone();
        let me = self.me.as_ref().map(|m| m.id).unwrap_or(0);
        self.queue_loading = true;
        let client = self.ctx.client.clone();
        self.ctx.rt.spawn(async move {
            let page = fetch_queue_page(&client, &source, me, &href).await;
            post(move |app| {
                app.queue_loading = false;
                match page {
                    Ok(p) => {
                        if let Some(q) = app.queue.as_mut()
                            && *q.source() == source
                        {
                            q.append_page(p);
                        }
                        app.fetch_queue_more();
                    }
                    Err(e) => tracing::warn!("очередь не догружена: {e}"),
                }
            });
        });
    }

    fn next(&mut self) {
        let moved = self.queue.as_mut().and_then(|q| q.next().map(|t| t.id)).is_some();
        if moved {
            self.play_current(0, true);
        }
    }

    fn prev(&mut self) {
        let pos = self.position_ms;
        let restart = pos > 3_000;
        if let Some(q) = self.queue.as_mut() {
            q.prev(pos);
        }
        if restart {
            self.ctx.player.send(PlayerCommand::Seek(0));
        } else {
            self.play_current(0, true);
        }
    }

    fn on_player(&mut self, e: PlayerEvent) {
        let Some(w) = self.win() else { return };
        match e {
            PlayerEvent::Position { track_id, ms } => {
                if self.current.as_ref().map(|t| t.id) != Some(track_id) {
                    return;
                }
                self.position_ms = ms;
                self.state.last_position_ms = ms;
                let dur = self.current.as_ref().map(|t| t.duration_ms).unwrap_or(0).max(1);
                w.set_position_text(format_duration(ms).into());
                w.set_progress((ms as f32 / dur as f32).clamp(0.0, 1.0));
                if dur.saturating_sub(ms) < PRELOAD_BEFORE_MS {
                    self.preload_next();
                }
                if self.last_save.elapsed() > SAVE_EVERY {
                    self.save_state();
                }
            }
            PlayerEvent::State(s) => {
                if let Some(t) = &self.tray {
                    t.set_state(s);
                }
                if let Some(m) = self.media.as_mut() {
                    m.set_playback(s);
                }
                w.set_is_playing(s == PlaybackState::Playing);
                w.set_is_loading(s == PlaybackState::Loading);
                if s == PlaybackState::Paused {
                    self.save_state();
                }
            }
            PlayerEvent::Ended { .. } => self.next(),
            PlayerEvent::Error { message, .. } => {
                tracing::warn!("воспроизведение: {message}");
                w.set_is_playing(false);
                self.toast("Не удалось воспроизвести трек");
            }
            PlayerEvent::DeviceChanged => tracing::info!("устройство вывода сменилось"),
        }
    }

    fn preload_next(&mut self) {
        let Some(next) = self.queue.as_ref().and_then(|q| q.upcoming(1).first().map(|t| (*t).clone())) else { return };
        if self.queue.as_ref().is_some_and(|q| q.repeat() == Repeat::One) || self.preloaded_for == Some(next.id) {
            return;
        }
        self.preloaded_for = Some(next.id);
        let Some(tr) = next.select_transcoding().cloned() else { return };
        let (client, player) = (self.ctx.client.clone(), self.ctx.player.clone());
        self.ctx.rt.spawn(async move {
            if let Ok(url) = client.stream_url(&next, &tr).await {
                player.send(PlayerCommand::Preload {
                    track_id: next.id,
                    url,
                    protocol: crate::player::Protocol::from_api(&tr.format.protocol),
                    mime: tr.format.mime_type.clone(),
                });
            }
        });
    }

    fn play_pause(&mut self) {
        let Some(w) = self.win() else { return };
        if self.current.is_none() {
            return;
        }
        self.ctx.player.send(if w.get_is_playing() { PlayerCommand::Pause } else { PlayerCommand::Play });
    }

    fn on_media_key(&mut self, k: MediaKey) {
        let playing = self.win().map(|w| w.get_is_playing()).unwrap_or(false);
        match k {
            MediaKey::Toggle => self.play_pause(),
            MediaKey::Play if !playing => self.play_pause(),
            MediaKey::Pause if playing => self.play_pause(),
            MediaKey::Next => self.next(),
            MediaKey::Previous => self.prev(),
            _ => {}
        }
    }

    fn on_tray(&mut self, c: TrayCommand) {
        match c {
            TrayCommand::Show => {
                if let Some(w) = self.win() {
                    let _ = w.show();
                    w.window().set_minimized(false);
                }
            }
            TrayCommand::Toggle => self.play_pause(),
            TrayCommand::Next => self.next(),
            TrayCommand::Quit => {
                self.save_state();
                self.ctx.player.send(PlayerCommand::Stop);
                let _ = slint::quit_event_loop();
            }
        }
    }

    /// Трей и медиаклавиши: после старта цикла событий.
    fn attach_system(&mut self) {
        self.tray = crate::tray::create(|c| post(move |app| app.on_tray(c)));
        self.attach_media(0);
    }

    /// HWND появляется не сразу после старта цикла: пробуем до 5 секунд.
    fn attach_media(&mut self, attempt: u32) {
        let Some(w) = self.win() else { return };
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = w.window().window_handle();
        let hwnd = match handle.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get() as *mut std::ffi::c_void,
            other if attempt >= 25 => {
                tracing::warn!("нет HWND ({other:?}), медиаклавиши отключены");
                return;
            }
            _ => {
                slint::Timer::single_shot(Duration::from_millis(200), move || with_app(|app| app.attach_media(attempt + 1)));
                return;
            }
        };
        self.media = crate::media_keys::attach(hwnd, |k| post(move |app| app.on_media_key(k)));
        if self.media.is_some() {
            tracing::info!("медиаклавиши подключены");
        }
        self.update_media_meta();
    }

    fn update_media_meta(&mut self) {
        let (Some(m), Some(t)) = (self.media.as_mut(), self.current.as_ref()) else { return };
        let cover = t.artwork(ArtSize::Large);
        m.set_metadata(&t.title, &t.user.username, cover.as_deref(), Duration::from_millis(t.duration_ms));
    }

    fn seek(&mut self, f: f32) {
        let Some(t) = &self.current else { return };
        let ms = (t.duration_ms as f32 * f) as u64;
        self.position_ms = ms;
        self.ctx.player.send(PlayerCommand::Seek(ms));
    }

    fn restore_last_track(&mut self) {
        let Some(id) = self.state.last_track_id else { return };
        if self.current.is_some() {
            return;
        }
        let (client, pos) = (self.ctx.client.clone(), self.state.last_position_ms);
        let source = self.state.queue_source.clone().unwrap_or(QueueSource::Likes);
        self.ctx.rt.spawn(async move {
            let Ok(mut list) = client.tracks(&[id]).await else { return };
            let Some(track) = list.pop() else { return };
            post(move |app| {
                if app.current.is_some() {
                    return;
                }
                let mut q = Queue::from_list(source, vec![track], None, 0);
                q.set_repeat(app.state.repeat);
                app.queue = Some(q);
                app.play_current(pos, false);
            });
        });
    }

    fn save_state(&mut self) {
        self.last_save = Instant::now();
        if let Err(e) = self.state.save(&crate::paths::state_file()) {
            tracing::warn!("состояние не сохранено: {e}");
        }
    }

    fn open_on_soundcloud(&mut self, id: u64) {
        if let Some(t) = self.find_track(id) {
            let _ = open::that_detached(&t.permalink_url);
        }
    }

    fn play_next_cmd(&mut self, id: u64) {
        let Some(t) = self.find_track(id) else { return };
        match self.queue.as_mut() {
            Some(q) => {
                q.play_next(t);
                self.toast("Сыграет следующим");
            }
            None => {
                self.queue = Some(Queue::from_list(QueueSource::Feed, vec![t], None, 0));
                self.play_current(0, true);
            }
        }
    }
}

/// Запуск интерфейса; блокирует до выхода.
pub fn run(rt: Handle) -> Result<(), slint::PlatformError> {
    let w = MainWindow::new()?;
    let cache = Arc::new(DiskCache::open(crate::paths::cache_dir(), DEFAULT_LIMIT).map_err(|e| slint::PlatformError::Other(e.to_string()))?);
    let store = Arc::new(KeyringStore::new());
    crate::auth::store::migrate_token(&KeyringStore::legacy(), &*store);
    let token = store.load();
    let has_token = token.is_some();
    let client = Client::production(token);
    let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().expect("HTTP");
    let loader = ImageLoader::new(rt.clone(), http.clone(), cache.clone());
    let (player, events) = Player::spawn(rt.clone(), http);
    let state = AppState::load(&crate::paths::state_file());
    player.send(PlayerCommand::SetVolume(state.volume));
    w.set_volume(state.volume);
    w.set_shuffle(state.shuffle);
    w.set_repeat(match state.repeat {
        Repeat::Off => 0,
        Repeat::All => 1,
        Repeat::One => 2,
    });

    let ctx = Ctx { rt: rt.clone(), client, cache, loader, likes: Arc::new(Mutex::new(LikeStore::default())), player, store };
    let rows = Rc::new(VecModel::<TrackItem>::default());
    let cards = Rc::new(VecModel::<CardItem>::default());
    w.set_tracks(ModelRc::from(rows.clone()));
    w.set_cards(ModelRc::from(cards.clone()));

    let app = App {
        w: w.as_weak(),
        tray: None,
        media: None,
        ctx,
        me: None,
        screen: Screen::Feed,
        nav: Vec::new(),
        content: None,
        list_gen: 0,
        rows,
        row_tracks: Vec::new(),
        cards,
        art_urls: Vec::new(),
        img_handles: HashMap::new(),
        img_loaded: HashSet::new(),
        next_href: None,
        loading: false,
        queue: None,
        queue_loading: false,
        current: None,
        position_ms: 0,
        preloaded_for: None,
        state,
        last_save: Instant::now(),
        search_q: String::new(),
        search_tab: "tracks".into(),
        profile_tab: "tracks".into(),
        profile: None,
        following: false,
        debouncer: Debouncer::new(Duration::from_millis(300)),
        toast_timer: slint::Timer::default(),
    };
    APP.with(|a| *a.borrow_mut() = Some(app));

    // События плеера → UI-поток.
    std::thread::Builder::new()
        .name("soundrust-events".into())
        .spawn(move || {
            while let Ok(e) = events.recv() {
                post(move |app| app.on_player(e));
            }
        })
        .expect("поток событий");

    bind_actions(&w, rt.clone());

    if has_token {
        with_app(|app| app.start_session());
        w.set_screen("feed".into());
    } else {
        w.set_screen("login".into());
    }

    // Крестик прячет окно в трей; процесс живёт до «Выход».
    // Без трея вернуть окно было бы нечем: тогда крестик завершает программу.
    w.window().on_close_requested(|| {
        let has_tray = APP.with(|a| a.borrow().as_ref().is_some_and(|app| app.tray.is_some()));
        if !has_tray {
            let _ = slint::quit_event_loop();
        }
        slint::CloseRequestResponse::HideWindow
    });
    w.show()?;
    slint::Timer::single_shot(Duration::ZERO, || with_app(|app| app.attach_system()));
    let result = slint::run_event_loop_until_quit();
    with_app(|app| app.save_state());
    APP.with(|a| a.borrow_mut().take());
    result
}

fn bind_actions(w: &MainWindow, rt: Handle) {
    let a = w.global::<Actions>();
    a.on_login(|| with_app(App::start_login));
    a.on_logout(|| with_app(App::logout));
    a.on_navigate(|name| {
        with_app(|app| {
            let s = match name.as_str() {
                "likes" => Screen::Likes,
                "playlists" => Screen::Playlists,
                "search" => Screen::Search,
                _ => Screen::Feed,
            };
            app.open_screen(s, false);
        })
    });
    a.on_back(|| {
        with_app(|app| {
            if let Some(prev) = app.nav.pop() {
                let keep = std::mem::take(&mut app.nav);
                app.open_screen(prev, false);
                app.nav = keep;
                if let Some(w) = app.win() {
                    w.set_can_go_back(!app.nav.is_empty());
                }
            }
        })
    });
    a.on_open_playlist(|id| {
        with_app(|app| {
            let title = (0..app.cards.row_count())
                .filter_map(|i| app.cards.row_data(i))
                .find(|c| c.id == id)
                .map(|c| c.title.to_string())
                .or_else(|| (0..app.rows.row_count()).filter_map(|i| app.rows.row_data(i)).find(|r| r.playlist_id == id).map(|r| r.title.to_string()))
                .unwrap_or_else(|| "Плейлист".into());
            app.open_screen(Screen::Playlist(logic::from_ui(id), title), true);
        })
    });
    a.on_open_artist(|id| {
        with_app(|app| {
            let id = if id == -1 { app.me.as_ref().map(|m| m.id) } else { Some(logic::from_ui(id)) };
            if let Some(id) = id {
                app.profile_tab = "tracks".into();
                if let Some(w) = app.win() {
                    w.set_profile_tab("tracks".into());
                    w.set_now_open(false);
                }
                app.open_screen(Screen::Profile(id), true);
            }
        })
    });
    a.on_profile_tab(|tab| {
        with_app(|app| {
            app.profile_tab = tab.to_string();
            if let Screen::Profile(id) = app.screen {
                let c = app.profile_content(id);
                app.set_content(Some(c));
            }
        })
    });
    let rt2 = rt.clone();
    a.on_search(move |text| {
        let _guard = rt2.enter();
        with_app(|app| {
            app.search_q = text.to_string();
            app.debouncer.trigger(|| {
                post(|app| {
                    let c = app.search_content();
                    app.set_content(c);
                })
            });
        })
    });
    a.on_search_tab(|tab| {
        with_app(|app| {
            app.search_tab = tab.to_string();
            let c = app.search_content();
            app.set_content(c);
        })
    });
    a.on_list_scrolled(|pos, max| with_app(|app| app.on_scrolled(pos, max)));
    a.on_load_more(|| with_app(App::load_more));
    a.on_play_track(|i| with_app(|app| app.play_row(i as usize)));
    a.on_toggle_like(|id| with_app(|app| app.toggle_like(logic::from_ui(id))));
    a.on_toggle_follow(|| with_app(App::toggle_follow));
    a.on_play_pause(|| with_app(App::play_pause));
    a.on_next(|| with_app(App::next));
    a.on_prev(|| with_app(App::prev));
    a.on_seek(|f| with_app(|app| app.seek(f)));
    a.on_set_volume(|v| {
        with_app(|app| {
            app.state.volume = v;
            app.ctx.player.send(PlayerCommand::SetVolume(v));
        })
    });
    a.on_toggle_shuffle(|| {
        with_app(|app| {
            app.state.shuffle = !app.state.shuffle;
            let on = app.state.shuffle;
            if let Some(q) = app.queue.as_mut() {
                q.set_shuffle(on);
            }
            if let Some(w) = app.win() {
                w.set_shuffle(on);
            }
            app.fetch_queue_more();
            app.save_state();
        })
    });
    a.on_cycle_repeat(|| {
        with_app(|app| {
            app.state.repeat = match app.state.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            };
            let r = app.state.repeat;
            if let Some(q) = app.queue.as_mut() {
                q.set_repeat(r);
            }
            if let Some(w) = app.win() {
                w.set_repeat(match r {
                    Repeat::Off => 0,
                    Repeat::All => 1,
                    Repeat::One => 2,
                });
            }
            app.save_state();
        })
    });
    a.on_open_on_soundcloud(|id| with_app(|app| app.open_on_soundcloud(logic::from_ui(id))));
    a.on_play_next(|id| with_app(|app| app.play_next_cmd(logic::from_ui(id))));
    a.on_play_all(|| with_app(|app| app.play_all()));
    a.on_play_playlist(|id| with_app(|app| app.play_playlist(logic::from_ui(id))));
    a.on_row_menu(|id, x, y| {
        with_app(|app| {
            if let Some(w) = app.win() {
                w.set_menu_track(id);
                w.set_menu_x(x);
                w.set_menu_y(y);
                w.set_menu_open(true);
            }
        })
    });
    a.on_open_now_playing(|| {
        with_app(|app| {
            if let Some(w) = app.win() {
                w.set_now_open(true);
            }
        })
    });
    a.on_close_now_playing(|| {
        with_app(|app| {
            if let Some(w) = app.win() {
                w.set_now_open(false);
            }
        })
    });
}
