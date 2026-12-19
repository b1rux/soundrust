use soundrust::api::{ApiError, Client};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CID: &str = "abcdefghijklmnopqrstuvwxyz123456";

/// Сервер, изображающий и soundcloud.com (страница + скрипт), и api-v2.
async fn server() -> MockServer {
    let s = MockServer::start().await;
    let html = format!(r#"<html><script crossorigin src="{}/assets/app-1.js"></script></html>"#, s.uri());
    Mock::given(method("GET")).and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html))
        .mount(&s).await;
    Mock::given(method("GET")).and(path("/assets/app-1.js"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(r#"x={{client_id:"{CID}"}}"#)))
        .mount(&s).await;
    s
}

fn client(s: &MockServer, token: Option<&str>) -> Client {
    let base = url::Url::parse(&s.uri()).unwrap();
    Client::new(base.join("/api/").unwrap(), base, token.map(String::from))
}

#[derive(Debug, serde::Deserialize)]
struct Me {
    id: u64,
}

#[tokio::test]
async fn client_refetches_client_id_on_401_without_token() {
    let s = server().await;
    Mock::given(method("GET")).and(path("/api/me"))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1).with_priority(1)
        .mount(&s).await;
    Mock::given(method("GET")).and(path("/api/me")).and(query_param("client_id", CID))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":5}"#))
        .with_priority(2)
        .mount(&s).await;

    let me: Me = client(&s, None).get_json("me", &[]).await.unwrap();
    assert_eq!(me.id, 5);
    let api_calls = s.received_requests().await.unwrap().iter().filter(|r| r.url.path() == "/api/me").count();
    assert_eq!(api_calls, 2);
}

#[tokio::test]
async fn client_maps_401_with_token_to_unauthorized() {
    let s = server().await;
    Mock::given(method("GET")).and(path("/api/me"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&s).await;
    let err = client(&s, Some("t")).get_json::<Me>("me", &[]).await.unwrap_err();
    assert!(matches!(err, ApiError::Unauthorized), "{err:?}");
}

#[tokio::test]
async fn client_sends_oauth_header() {
    let s = server().await;
    Mock::given(method("GET")).and(path("/api/me")).and(header("Authorization", "OAuth t"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":1}"#))
        .mount(&s).await;
    let me: Me = client(&s, Some("t")).get_json("me", &[]).await.unwrap();
    assert_eq!(me.id, 1);
}

#[tokio::test]
async fn page_follows_absolute_next_href() {
    let s = server().await;
    Mock::given(method("GET")).and(path("/api/stream")).and(query_param("offset", "x")).and(query_param("client_id", CID))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"collection":[{"id":1}],"next_href":null}"#))
        .mount(&s).await;
    let href = format!("{}/api/stream?offset=x&limit=50", s.uri());
    let page: soundrust::api::models::Page<Me> = client(&s, None).page(&href).await.unwrap();
    assert_eq!(page.collection[0].id, 1);
}
