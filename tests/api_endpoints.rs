use soundrust::api::Client;
use soundrust::api::models::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CID: &str = "abcdefghijklmnopqrstuvwxyz123456";

fn fx(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

async fn setup() -> (MockServer, Client) {
    let s = MockServer::start().await;
    let html = format!(r#"<script src="{}/assets/a.js"></script>"#, s.uri());
    Mock::given(method("GET")).and(path("/")).respond_with(ResponseTemplate::new(200).set_body_string(html)).mount(&s).await;
    Mock::given(method("GET")).and(path("/assets/a.js"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(r#"client_id:"{CID}""#))).mount(&s).await;
    Mock::given(method("GET")).and(path("/api/me"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fx("user.json"))).mount(&s).await;
    let base = url::Url::parse(&s.uri()).unwrap();
    let c = Client::new(base.join("/api/").unwrap(), base, Some("tok".into()));
    (s, c)
}

async fn get(s: &MockServer, p: &str, body: String) {
    Mock::given(method("GET")).and(path(p)).respond_with(ResponseTemplate::new(200).set_body_string(body)).mount(s).await;
}

fn track_json(id: u64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(&fx("track.json")).unwrap();
    v["id"] = id.into();
    v.to_string()
}

#[tokio::test]
async fn me_parses_user() {
    let (_s, c) = setup().await;
    let me = c.me().await.unwrap();
    assert_eq!(me.id, 7);
    assert_eq!(me.followers_count, 1200);
}

#[tokio::test]
async fn feed_uses_stream_with_limit() {
    let (s, c) = setup().await;
    Mock::given(method("GET")).and(path("/api/stream")).and(query_param("limit", "50"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fx("feed.json"))).mount(&s).await;
    let p = c.feed(None).await.unwrap();
    assert_eq!(p.collection.len(), 4);
}

#[tokio::test]
async fn likes_unwraps_track() {
    let (s, c) = setup().await;
    get(&s, "/api/users/7/track_likes", fx("likes_page.json")).await;
    let p = c.likes(7, None).await.unwrap();
    assert_eq!(p.collection.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 2]);
}

#[tokio::test]
async fn my_playlists_from_library() {
    let (s, c) = setup().await;
    let pl = fx("playlist.json");
    let body = format!(r#"{{"collection":[{{"type":"playlist","playlist":{pl}}},{{"type":"playlist-like","playlist":{pl}}},{{"type":"system-playlist-like","system_playlist":{{}}}}],"next_href":null}}"#);
    get(&s, "/api/me/library/all", body).await;
    let p = c.my_playlists(None).await.unwrap();
    assert_eq!(p.collection.len(), 1, "один плейлист дважды (свой и лайкнутый) — одна карточка");
}

#[tokio::test]
async fn playlist_fills_stubs() {
    let (s, c) = setup().await;
    get(&s, "/api/playlists/50", fx("playlist.json")).await;
    Mock::given(method("GET")).and(path("/api/tracks")).and(query_param("ids", "2,3"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!("[{},{}]", track_json(3), track_json(2))))
        .mount(&s).await;
    let p = c.playlist(50).await.unwrap();
    let ids: Vec<u64> = p.tracks.iter().map(|t| t.id()).collect();
    assert_eq!(ids, vec![1, 2, 3], "порядок плейлиста сохраняется");
    assert!(p.tracks.iter().all(|t| matches!(t, TrackOrStub::Full(_))));
}

#[tokio::test]
async fn tracks_batches_by_50() {
    let (s, c) = setup().await;
    Mock::given(method("GET")).and(path("/api/tracks"))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]")).mount(&s).await;
    let ids: Vec<u64> = (1..=120).collect();
    c.tracks(&ids).await.unwrap();
    let n = s.received_requests().await.unwrap().iter().filter(|r| r.url.path() == "/api/tracks").count();
    assert_eq!(n, 3);
}

#[tokio::test]
async fn search_tracks_and_users() {
    let (s, c) = setup().await;
    Mock::given(method("GET")).and(path("/api/search/tracks")).and(query_param("q", "deep blue"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(r#"{{"collection":[{}]}}"#, track_json(1)))).mount(&s).await;
    Mock::given(method("GET")).and(path("/api/search/users")).and(query_param("q", "ambient"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fx("search_users.json"))).mount(&s).await;
    assert_eq!(c.search_tracks("deep blue", None).await.unwrap().collection.len(), 1);
    assert_eq!(c.search_users("ambient", None).await.unwrap().collection[0].id, 7);
}

#[tokio::test]
async fn user_profile_endpoints() {
    let (s, c) = setup().await;
    get(&s, "/api/users/7", fx("user.json")).await;
    get(&s, "/api/users/7/tracks", format!(r#"{{"collection":[{}]}}"#, track_json(1))).await;
    get(&s, "/api/users/7/playlists_without_albums", format!(r#"{{"collection":[{}]}}"#, fx("playlist.json"))).await;
    assert_eq!(c.user(7).await.unwrap().username, "Ambient Set");
    assert_eq!(c.user_tracks(7, None).await.unwrap().collection.len(), 1);
    assert_eq!(c.user_playlists(7, None).await.unwrap().collection.len(), 1);
}

#[tokio::test]
async fn like_unlike_use_me_id() {
    let (s, c) = setup().await;
    Mock::given(method("PUT")).and(path("/api/users/7/track_likes/123"))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    Mock::given(method("DELETE")).and(path("/api/users/7/track_likes/123"))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    c.like(123).await.unwrap();
    c.unlike(123).await.unwrap();
}

#[tokio::test]
async fn follow_unfollow_and_is_following() {
    let (s, c) = setup().await;
    Mock::given(method("POST")).and(path("/api/me/followings/9")).respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    Mock::given(method("DELETE")).and(path("/api/me/followings/9")).respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    get(&s, "/api/me/followings/ids", r#"{"collection":[3,9],"next_href":null}"#.into()).await;
    c.follow(9).await.unwrap();
    c.unfollow(9).await.unwrap();
    assert!(c.is_following(9).await.unwrap());
    assert!(!c.is_following(4).await.unwrap());
}

#[tokio::test]
async fn stream_url_resolves_with_track_authorization() {
    let (s, c) = setup().await;
    let mut t: Track = serde_json::from_str(&fx("track.json")).unwrap();
    t.track_authorization = Some("auth123".into());
    for tr in &mut t.media.transcodings {
        tr.url = tr.url.replace("https://api-v2.soundcloud.com", &format!("{}/api", s.uri()));
    }
    Mock::given(method("GET")).and(path("/api/media/soundcloud:tracks:123/d/stream/progressive"))
        .and(query_param("track_authorization", "auth123")).and(query_param("client_id", CID))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"url":"https://cf-media.sndcdn.com/x.mp3?sig=1"}"#))
        .mount(&s).await;
    let tr = t.select_transcoding().unwrap().clone();
    assert_eq!(c.stream_url(&t, &tr).await.unwrap(), "https://cf-media.sndcdn.com/x.mp3?sig=1");
}

#[tokio::test]
async fn waveform_normalizes_to_120() {
    let (s, c) = setup().await;
    let samples: Vec<u32> = (0..1800).map(|i| (i % 141) as u32).collect();
    let body = serde_json::json!({"width": 1800, "height": 140, "samples": samples}).to_string();
    get(&s, "/wave/abc_m.json", body).await;
    let w = c.waveform(&format!("{}/wave/abc_m.json", s.uri())).await.unwrap();
    assert_eq!(w.len(), 120);
    assert!(w.iter().all(|v| (0.0..=1.0).contains(v)));
    assert!(w.iter().any(|v| *v > 0.99), "максимум окна сохраняется");
}

#[tokio::test]
async fn playlist_editing() {
    use wiremock::matchers::body_json;
    let (s, c) = setup().await;
    let pl = r#"{"id":5,"title":"Моё","user":{"id":7,"username":"me","permalink_url":""},"tracks":[{"id":1},{"id":2}]}"#;
    get(&s, "/api/playlists/5", pl.into()).await;
    Mock::given(method("POST")).and(path("/api/playlists"))
        .and(body_json(serde_json::json!({"playlist":{"title":"Новый","sharing":"private","tracks":[3]}})))
        .respond_with(ResponseTemplate::new(201).set_body_string(r#"{"id":9,"title":"Новый","user":{"id":7,"username":"me","permalink_url":""}}"#))
        .expect(1).mount(&s).await;
    Mock::given(method("PUT")).and(path("/api/playlists/5"))
        .and(body_json(serde_json::json!({"playlist":{"title":"Другое"}})))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    Mock::given(method("PUT")).and(path("/api/playlists/5"))
        .and(body_json(serde_json::json!({"playlist":{"tracks":[1,2,3]}})))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    Mock::given(method("PUT")).and(path("/api/playlists/5"))
        .and(body_json(serde_json::json!({"playlist":{"tracks":[2]}})))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;
    Mock::given(method("DELETE")).and(path("/api/playlists/5"))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&s).await;

    assert_eq!(c.create_playlist("Новый", &[3]).await.unwrap().id, 9);
    c.rename_playlist(5, "Другое").await.unwrap();
    assert!(c.add_to_playlist(5, 3).await.unwrap(), "добавлен");
    assert!(!c.add_to_playlist(5, 2).await.unwrap(), "уже есть — без запроса");
    c.remove_from_playlist(5, 1).await.unwrap();
    c.delete_playlist(5).await.unwrap();
}
