use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use proptest::prelude::*;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};

// Real response shapes from 2026-11-11; author IDs, URLs and prose use synthetic values.
const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/steam/published_file_details.json");
const IDS: [PublishedFileId; 3] = [
    PublishedFileId(2189004162),
    PublishedFileId(1803285852),
    PublishedFileId(u64::MAX),
];

fn fixture() -> Value {
    serde_json::from_slice(FIXTURE).unwrap()
}

fn parse(value: &Value, ids: &[PublishedFileId]) -> Result<Vec<PublishedFile>, Error> {
    decode(&serde_json::to_vec(value).unwrap(), ids)
}

fn metadata(file: &PublishedFile) -> &PublishedFileDetails {
    let Outcome::Success { value } = &file.result else {
        panic!("unexpected item failure for {}", file.id);
    };
    assert_eq!(file.result_code, Some(ResultCode::OK));
    value
}

fn assert_invalid_first_item(files: &[PublishedFile], code: Option<ResultCode>) {
    let Outcome::Failure { error } = &files[0].result else {
        panic!("malformed metadata accepted");
    };
    assert_eq!(files[0].id, IDS[0]);
    assert_eq!(files[0].result_code, code);
    assert_eq!(error.code, ErrorCode::Protocol);
    assert_eq!(error.details()["result_code"], json!(code));
    assert_eq!(metadata(&files[1]).title, "Test MOD 2");
    assert_eq!(files[2].result_code, Some(ResultCode::FILE_NOT_FOUND));
}

#[test]
fn real_response_shapes_keep_typed_metadata_and_individual_failures() {
    let files = decode(FIXTURE, &IDS).unwrap();
    assert_eq!(files.iter().map(|file| file.id).collect::<Vec<_>>(), IDS);
    let details = metadata(&files[0]);
    assert_eq!(details.consumer_app_id, AppId(322330));
    assert_eq!(details.creator_app_id, AppId(245850));
    assert_eq!(details.creator, SteamId(76561198000000001));
    assert_eq!(details.content_handle, UgcHandle(3558921307329919114));
    assert_eq!(details.preview_handle, UgcHandle(1479948484468384018));
    assert_eq!(details.file_size, 33439940);
    assert_eq!(details.updated_at.timestamp(), 1793675412);
    assert_eq!(details.visibility, Visibility::PUBLIC);
    assert!(!details.banned);
    assert_eq!(details.file_url, None);
    assert_eq!(details.preview_url.as_ref().unwrap().scheme(), "https");
    assert!(details.description.contains("中文 🎮"));
    assert!(
        details
            .tags
            .iter()
            .any(|tag| tag.tag == "all_clients_require_mod")
    );
    assert_eq!(files[2].result_code, Some(ResultCode::FILE_NOT_FOUND));
    assert!(matches!(files[2].result, Outcome::Failure { .. }));
    assert_eq!(
        serde_json::from_slice::<Vec<PublishedFile>>(&serde_json::to_vec(&files).unwrap()).unwrap(),
        files
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn identifiers_preserve_every_u64_bit(value: u64) {
        let id = PublishedFileId(value);
        let encoded = serde_json::to_string(&id).unwrap();
        prop_assert_eq!(&encoded, &format!("\"{value}\""));
        prop_assert_eq!(serde_json::from_str::<PublishedFileId>(&encoded).unwrap(), id);
        prop_assert_eq!(serde_json::from_str::<PublishedFileId>(&value.to_string()).unwrap(), id);
        prop_assert_eq!(id.to_string().parse::<PublishedFileId>().unwrap(), id);
    }
}

#[test]
fn integer_fields_reject_lossy_or_malformed_values() {
    for raw in [
        "-1",
        "1.0",
        "1e3",
        "18446744073709551616",
        "null",
        "true",
        "[]",
        "{}",
        "\"\"",
        "\"-1\"",
        "\"+1\"",
        "\" 1\"",
        "\"1 \"",
        "\"1.0\"",
        "\"1e3\"",
        "\"18446744073709551616\"",
        "\"１２\"",
    ] {
        assert!(
            serde_json::from_str::<PublishedFileId>(raw).is_err(),
            "{raw}"
        );
        assert!(serde_json::from_str::<UgcHandle>(raw).is_err(), "{raw}");
        assert!(serde_json::from_str::<SteamId>(raw).is_err(), "{raw}");
    }
    for field in ["creator", "file_size", "hcontent_file", "hcontent_preview"] {
        let mut value = fixture();
        value["response"]["publishedfiledetails"][0][field] = json!(u64::MAX);
        metadata(&parse(&value, &IDS).unwrap()[0]);
        value["response"]["publishedfiledetails"][0][field] = json!(1.5);
        assert_invalid_first_item(&parse(&value, &IDS).unwrap(), Some(ResultCode::OK));
    }
}

#[test]
fn future_codes_fields_and_native_sentinels_are_preserved() {
    let mut value = fixture();
    value["future_envelope"] = json!({"anything": [1, null, "new"]});
    value["response"]["future_batch"] = json!({"anything": true});
    let rows = value["response"]["publishedfiledetails"]
        .as_array_mut()
        .unwrap();
    rows[0]["future_item"] = json!({"result": "unrelated"});
    rows[0]["visibility"] = json!(500);
    rows[0]["hcontent_file"] = json!("0");
    rows[0]["hcontent_preview"] = json!(u64::MAX.to_string());
    rows[0]["tags"][0]["future_tag"] = json!("extension");
    rows[2]["result"] = json!(9999);
    let files = parse(&value, &IDS).unwrap();
    let details = metadata(&files[0]);
    assert_eq!(details.visibility, Visibility(500));
    assert_eq!(details.content_handle, UgcHandle(0));
    assert_eq!(details.preview_handle, UgcHandle(u64::MAX));
    assert_eq!(files[2].result_code, Some(ResultCode(9999)));
    assert_eq!(
        serde_json::from_value::<Vec<PublishedFile>>(serde_json::to_value(&files).unwrap())
            .unwrap(),
        files
    );
}

#[test]
fn batch_errors_do_not_need_success_fields() {
    for code in [0, 2, 9, 15, 9999, -1] {
        let response = json!({"response":{"result":code, "error":"private upstream text"}});
        let error = parse(&response, &IDS).unwrap_err();
        assert!(matches!(error, Error::Api(ResultCode(value)) if value == code));
        assert!(!format!("{error:?} {error}").contains("private upstream"));
    }
}

#[test]
fn successes_require_complete_metadata() {
    let original = fixture();
    let fields = original["response"]["publishedfiledetails"][0]
        .as_object()
        .unwrap()
        .keys();
    for field in fields {
        for remove in [true, false] {
            let mut value = original.clone();
            let row = &mut value["response"]["publishedfiledetails"][0];
            if remove {
                row.as_object_mut().unwrap().remove(field);
            } else {
                row[field] = Value::Null;
            }
            let result = parse(&value, &IDS);
            match field.as_str() {
                "publishedfileid" => assert!(matches!(result, Err(Error::InvalidData))),
                "result" => assert_invalid_first_item(&result.unwrap(), None),
                _ => assert_invalid_first_item(&result.unwrap(), Some(ResultCode::OK)),
            }
        }
    }
    for value in [
        json!({}),
        json!({"response":{}}),
        json!({"response":{"result":1}}),
        json!({"response":{"result":"1","resultcount":0,"publishedfiledetails":[]}}),
        json!({"response":{"result":1,"resultcount":1,"publishedfiledetails":[{"publishedfileid":false,"result":1}]}}),
    ] {
        assert!(matches!(
            parse(&value, &IDS),
            Err(Error::Decode { .. } | Error::InvalidData)
        ));
    }
}

#[test]
fn malformed_types_and_duplicate_fields_never_become_successes() {
    for (field, bad) in [
        ("creator_app_id", json!(-1)),
        ("consumer_app_id", json!(u64::MAX)),
        ("visibility", json!(-1)),
        ("banned", json!(2)),
        ("banned", json!("0")),
        ("time_updated", json!(i64::MAX)),
        ("time_created", json!("123")),
        ("file_url", json!("not an absolute URL")),
        ("subscriptions", json!(-1)),
        ("tags", json!(["tag"])),
        ("title", json!(123)),
    ] {
        let mut value = fixture();
        value["response"]["publishedfiledetails"][0][field] = bad;
        assert_invalid_first_item(&parse(&value, &IDS).unwrap(), Some(ResultCode::OK));
    }
    let raw = String::from_utf8(FIXTURE.to_vec()).unwrap();
    let duplicate = raw.replacen("\"result\": 1", "\"result\": 2, \"result\": 1", 1);
    assert_invalid_first_item(&decode(duplicate.as_bytes(), &IDS).unwrap(), None);
    for (needle, replacement) in [
        ("\"resultcount\":", "\"result\": 2, \"resultcount\":"),
        (
            "\"resultcount\": 3",
            "\"resultcount\": 0, \"resultcount\": 3",
        ),
        (
            "\"publishedfileid\":",
            "\"publishedfileid\": \"1\", \"publishedfileid\":",
        ),
    ] {
        assert!(
            matches!(
                decode(raw.replacen(needle, replacement, 1).as_bytes(), &IDS),
                Err(Error::Decode { .. } | Error::InvalidData)
            ),
            "{needle}"
        );
    }
    let duplicate = raw.replacen(
        "\"hcontent_file\":",
        "\"hcontent_file\": \"1\", \"hcontent_file\":",
        1,
    );
    assert_invalid_first_item(
        &decode(duplicate.as_bytes(), &IDS).unwrap(),
        Some(ResultCode::OK),
    );
    for raw in [
        b"not JSON: private upstream text".as_slice(),
        b"[]",
        b"null",
        b"{}
{}",
    ] {
        let error = decode(raw, &IDS).unwrap_err();
        assert!(!format!("{error:?} {error}").contains("private upstream"));
    }
}

#[test]
fn typed_booleans_and_visibility_roundtrip() {
    for (wire, expected) in [
        (json!(0), false),
        (json!(1), true),
        (json!(false), false),
        (json!(true), true),
    ] {
        let mut value = fixture();
        value["response"]["publishedfiledetails"][0]["banned"] = wire;
        assert_eq!(metadata(&parse(&value, &IDS).unwrap()[0]).banned, expected);
    }
    for (raw, expected) in [
        (0, Visibility::PUBLIC),
        (1, Visibility::FRIENDS_ONLY),
        (2, Visibility::PRIVATE),
        (3, Visibility::UNLISTED),
        (u32::MAX, Visibility(u32::MAX)),
    ] {
        assert_eq!(
            serde_json::from_value::<Visibility>(json!(raw)).unwrap(),
            expected
        );
        assert_eq!(serde_json::to_value(expected).unwrap(), json!(raw));
    }
}

#[test]
fn responses_are_correlated_to_request_order_including_repeated_ids() {
    let order = [IDS[2], IDS[0], IDS[1]];
    let files = decode(FIXTURE, &order).unwrap();
    assert_eq!(files.iter().map(|file| file.id).collect::<Vec<_>>(), order);
    assert_eq!(files[0].result_code, Some(ResultCode::FILE_NOT_FOUND));
    let mut value = fixture();
    let row = value["response"]["publishedfiledetails"][0].clone();
    value["response"]["publishedfiledetails"] = json!([row, row]);
    value["response"]["resultcount"] = json!(2);
    let files = parse(&value, &[IDS[0], IDS[0]]).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0], files[1]);
    assert!(matches!(
        parse(&value, &[IDS[0], IDS[1]]),
        Err(Error::MissingItem(id)) if id == IDS[1]
    ));
}

#[test]
fn missing_extra_unexpected_and_duplicate_results_fail_the_batch() {
    let [a, b, c] = IDS;
    for (count, ids) in [
        (2, vec![a, b, c]),
        (3, vec![a, b]),
        (3, vec![a, b, c, a]),
        (3, vec![a, b, PublishedFileId(123)]),
        (3, vec![a, a, c]),
    ] {
        let rows: Vec<_> = ids
            .iter()
            .map(|id| json!({"publishedfileid": id, "result": 9}))
            .collect();
        let value = json!({"response": {
            "result": 1, "resultcount": count, "publishedfiledetails": rows,
        }});
        assert!(
            matches!(
                parse(&value, &IDS),
                Err(Error::ItemCountMismatch { .. } | Error::MissingItem(_))
            ),
            "{count} {ids:?}"
        );
    }
}

pub(crate) use crate::test_support::http_response as response;

pub(crate) struct Server {
    endpoint: String,
    requests: mpsc::UnboundedReceiver<String>,
    count: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    pub(crate) async fn start(replies: Vec<Vec<u8>>) -> Self {
        assert!(!replies.is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/ISteamRemoteStorage/GetPublishedFileDetails/v1/",
            listener.local_addr().unwrap()
        );
        let count = Arc::new(AtomicUsize::new(0));
        let requests_count = count.clone();
        let replies = Arc::new(replies);
        let (send, requests) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut workers = JoinSet::new();
            loop {
                tokio::select! {
                    connection = listener.accept() => {
                        let (mut socket, _) = connection.unwrap();
                        let count = requests_count.clone();
                        let replies = replies.clone();
                        let send = send.clone();
                        workers.spawn(async move {
                            let Some(request) = crate::test_support::read_http_request(&mut socket).await else {
                                return;
                            };
                            let index = count.fetch_add(1, Ordering::SeqCst);
                            let mut raw = request.headers;
                            raw.push_str(&String::from_utf8(request.body).unwrap());
                            send.send(raw).unwrap();
                            let reply = &replies[index.min(replies.len() - 1)];
                            let _ = socket.write_all(reply).await;
                            if reply.is_empty() {
                                std::future::pending::<()>().await;
                            }
                        });
                    }
                    result = workers.join_next(), if !workers.is_empty() => {
                        result.unwrap().unwrap();
                    }
                }
            }
        });
        Self {
            endpoint,
            requests,
            count,
            task,
        }
    }

    pub(crate) fn client(&self) -> SteamClient {
        SteamClient::new_with(SteamConfig {
            endpoint: self.endpoint.clone(),
            proxy: Some(Proxy::Direct),
            ..SteamConfig::default()
        })
        .unwrap()
    }

    async fn query(&self) -> crate::Result<Vec<PublishedFile>> {
        self.client().get_published_file_details(&IDS).await
    }

    pub(crate) fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn request_uses_anonymous_indexed_form_and_exact_ids() {
    let mut server = Server::start(vec![response(200, "", FIXTURE)]).await;
    let files = server.query().await.unwrap();
    assert_eq!(files.len(), 3);
    let request = server.requests.recv().await.unwrap();
    let (headers, body) = request.split_once("\r\n\r\n").unwrap();
    assert!(
        headers.starts_with("POST /ISteamRemoteStorage/GetPublishedFileDetails/v1/ HTTP/1.1\r\n")
    );
    let headers = headers.to_ascii_lowercase();
    assert!(headers.contains("content-type: application/x-www-form-urlencoded"));
    assert!(!headers.contains("authorization:"));
    assert!(!headers.contains("x-webapi-key:"));
    let url = Url::parse(&format!("http://localhost/?{body}")).unwrap();
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(params.len(), 4);
    assert_eq!(params["itemcount"], "3");
    for (index, id) in IDS.iter().enumerate() {
        assert_eq!(
            params[&format!("publishedfileids[{index}]")],
            id.to_string()
        );
    }
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn direct_overrides_the_environment_proxy() {
    const ENDPOINT: &str = "DST_TEST_STEAM_DIRECT_ENDPOINT";
    if let Ok(endpoint) = std::env::var(ENDPOINT) {
        let client = SteamClient::new_with(SteamConfig {
            endpoint,
            proxy: Some(Proxy::Direct),
            ..Default::default()
        })
        .unwrap();
        client.get_published_file_details(&IDS).await.unwrap();
        return;
    }
    let server = Server::start(vec![response(200, "", FIXTURE)]).await;
    let proxy = Server::start(vec![response(403, "", b"")]).await;
    let result = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "steam::tests::direct_overrides_the_environment_proxy",
        ])
        .env(ENDPOINT, &server.endpoint)
        .env("http_proxy", &proxy.endpoint)
        .env("HTTP_PROXY", &proxy.endpoint)
        .env("no_proxy", "")
        .env("NO_PROXY", "")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_eq!((server.count(), proxy.count()), (1, 0));
}

#[tokio::test]
async fn explicit_proxy_receives_https_tunnels_and_preserves_safe_errors() {
    const SECRET: &str = "private-proxy-password";
    let mut proxy = Server::start(vec![response(407, "", SECRET.as_bytes())]).await;
    let mut url = Url::parse(&proxy.endpoint).unwrap();
    url.set_username("user").unwrap();
    url.set_password(Some(SECRET)).unwrap();
    let client = SteamClient::new_with(SteamConfig {
        endpoint: "https://steam.invalid/ISteamRemoteStorage/GetPublishedFileDetails/v1/".into(),
        proxy: Some(Proxy::Url(url.into())),
        ..Default::default()
    })
    .unwrap();
    let error = client.get_published_file_details(&IDS).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert_eq!(proxy.count(), MAX_ATTEMPTS);
    for _ in 0..MAX_ATTEMPTS {
        let request = proxy.requests.recv().await.unwrap();
        assert!(request.starts_with("CONNECT steam.invalid:443 HTTP/1.1\r\n"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("proxy-authorization: basic ")
        );
    }
    let mut source: Option<&dyn std::error::Error> = Some(&error);
    while let Some(error) = source {
        let text = format!("{error} {error:?}");
        assert!(!text.contains(SECRET));
        assert!(!text.contains("steam.invalid"));
        source = error.source();
    }
}

#[test]
fn invalid_proxy_configuration_does_not_expose_credentials() {
    let error = SteamClient::new_with(SteamConfig {
        proxy: Some(Proxy::Url(
            "http://user:private-proxy-password@[invalid]".into(),
        )),
        ..SteamConfig::default()
    })
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid);
    assert!(!format!("{error} {error:?}").contains("private-proxy-password"));
    let client = SteamClient::new_with(SteamConfig {
        proxy: Some(Proxy::Url(
            "http://user:private-proxy-password@localhost".into(),
        )),
        endpoint: "http://localhost/?token=private".into(),
        ..SteamConfig::default()
    })
    .unwrap();
    assert!(!format!("{client:?}").contains("private"));
}

#[tokio::test]
async fn invalid_batches_are_rejected_before_network_io() {
    let server = Server::start(vec![response(200, "", FIXTURE)]).await;
    let client = server.client();
    for ids in [
        &[][..],
        &[PublishedFileId(0)],
        &[IDS[0]; MAX_PUBLISHED_FILES + 1],
    ] {
        let error = client.get_published_file_details(ids).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
        assert_eq!(error.details()["field"], "ids");
    }
    for (field, options) in [
        (
            "timeout",
            QueryOptions {
                timeout: Some(Duration::ZERO),
                ..Default::default()
            },
        ),
        (
            "timeout",
            QueryOptions {
                timeout: Some(Duration::MAX),
                ..Default::default()
            },
        ),
        (
            "request_timeout",
            QueryOptions {
                request_timeout: Some(Duration::ZERO),
                ..Default::default()
            },
        ),
    ] {
        let error = client
            .get_published_file_details_with(&IDS, options)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
        assert_eq!(error.details()["field"], field);
    }
    assert_eq!(server.count(), 0);
}

#[tokio::test]
async fn all_item_failures_are_retained_in_request_order() {
    let raw = br#"{"response":{"result":1,"resultcount":3,"publishedfiledetails":[
        {"publishedfileid":"2","result":15},
        {"publishedfileid":"1","result":9},
        {"publishedfileid":"2","result":9999}
    ]}}"#;
    let server = Server::start(vec![response(200, "", raw)]).await;
    let ids = [1, 2, 2].map(PublishedFileId);
    let rows = server
        .client()
        .get_published_file_details(&ids)
        .await
        .unwrap();
    assert_eq!(rows.len(), ids.len());
    for ((row, id), code) in rows.into_iter().zip(ids).zip([9, 15, 9999]) {
        assert_eq!(row.id, id);
        assert_eq!(row.result_code, Some(ResultCode(code)));
        let Outcome::Failure { error } = row.result else {
            panic!("failed Steam file {id} reported as a success");
        };
        assert_eq!(error.details()["result_code"], code);
    }
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn the_maximum_batch_preserves_repeated_entries() {
    let mut value = fixture();
    let row = value["response"]["publishedfiledetails"][0].clone();
    value["response"]["publishedfiledetails"] = json!(vec![row; MAX_PUBLISHED_FILES]);
    value["response"]["resultcount"] = json!(MAX_PUBLISHED_FILES);
    let server = Server::start(vec![response(
        200,
        "",
        &serde_json::to_vec(&value).unwrap(),
    )])
    .await;
    let files = server
        .client()
        .get_published_file_details(&[IDS[0]; MAX_PUBLISHED_FILES])
        .await
        .unwrap();
    assert_eq!(files.len(), MAX_PUBLISHED_FILES);
    assert!(
        files
            .iter()
            .all(|file| file.id == IDS[0] && matches!(file.result, Outcome::Success { .. }))
    );
}

#[tokio::test]
async fn read_only_post_retries_temporary_http_failures_with_the_same_form() {
    let mut server = Server::start(vec![
        response(503, "Retry-After: 0\r\n", b"upstream private text"),
        response(429, "Retry-After: 0\r\n", b"rate limited"),
        response(200, "", FIXTURE),
    ])
    .await;
    assert!(server.query().await.is_ok());
    assert_eq!(server.count(), 3);
    let first = server.requests.recv().await.unwrap();
    for _ in 0..2 {
        let next = server.requests.recv().await.unwrap();
        assert_eq!(
            next.split_once("\r\n\r\n").unwrap().1,
            first.split_once("\r\n\r\n").unwrap().1
        );
    }
}

#[tokio::test]
async fn repeated_temporary_failures_exhaust_the_attempt_budget() {
    let server = Server::start(vec![response(
        503,
        "Retry-After: 0\r\n",
        b"private upstream text",
    )])
    .await;
    let error = server.query().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert_eq!(error.details()["status"], 503);
    assert_eq!(server.count(), MAX_ATTEMPTS);
    assert!(!format!("{error} {error:?}").contains("private upstream"));
}

#[tokio::test]
async fn permanent_failures_and_redirects_are_not_retried_or_followed() {
    for status in [302, 400, 401, 403, 404] {
        let server = Server::start(vec![response(
            status,
            "Location: http://127.0.0.1:1/leak\r\n",
            b"private upstream text",
        )])
        .await;
        let error = server.query().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Transport);
        assert_eq!(error.details()["status"], status);
        assert_eq!(server.count(), 1);
        assert!(!format!("{error:?} {error}").contains("private upstream"));
        assert!(!format!("{error:?} {error}").contains("/leak"));
    }
}

#[tokio::test]
async fn malformed_responses_and_steam_failures_are_not_retried() {
    for body in [
        b"private upstream text".as_slice(),
        br#"{"response":{"result":15}}"#,
        br#"{"response":{}}"#,
    ] {
        let server = Server::start(vec![response(200, "", body)]).await;
        assert!(server.query().await.is_err());
        assert_eq!(server.count(), 1);
    }
    let server = Server::start(vec![response(200, "", FIXTURE)]).await;
    assert!(matches!(
        server.query().await.unwrap()[2].result,
        Outcome::Failure { .. }
    ));
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn retry_after_beyond_the_deadline_returns_without_early_replay() {
    let future = Utc::now() + chrono::Duration::hours(1);
    for after in [
        "60".to_owned(),
        u64::MAX.to_string(),
        future.format("%a, %d %b %Y %H:%M:%S GMT").to_string(),
        future.format("%A, %d-%b-%y %H:%M:%S GMT").to_string(),
        future.format("%a %b %e %H:%M:%S %Y").to_string(),
    ] {
        let server = Server::start(vec![response(
            429,
            &format!("Retry-After: {after}\r\n"),
            b"",
        )])
        .await;
        let error = server.query().await.unwrap_err();
        assert!(
            error.details()["retry_after"].as_f64().unwrap() >= OPERATION_TIMEOUT.as_secs_f64()
        );
        assert_eq!(server.count(), 1);
    }
}

#[tokio::test]
async fn expired_retry_after_dates_retry_without_delay() {
    for after in [
        "Sun, 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
    ] {
        let server = Server::start(vec![response(
            503,
            &format!("Retry-After: {after}\r\n"),
            b"",
        )])
        .await;
        let error = server.query().await.unwrap_err();
        assert_eq!(error.details()["retry_after"], 0.0, "{after}: {error:?}");
        assert_eq!(server.count(), MAX_ATTEMPTS);
    }
}

#[tokio::test]
async fn retry_after_respects_client_and_per_call_timeouts() {
    let server = Server::start(vec![
        response(429, "Retry-After: 1\r\n", b""),
        response(429, "Retry-After: 1\r\n", b""),
        response(200, "", FIXTURE),
    ])
    .await;
    let client = SteamClient::new_with(SteamConfig {
        endpoint: server.endpoint.clone(),
        proxy: Some(Proxy::Direct),
        timeout: Duration::from_secs(1),
        ..SteamConfig::default()
    })
    .unwrap();
    let error = client.get_published_file_details(&IDS).await.unwrap_err();
    assert_eq!(error.details()["status"], 429);
    assert_eq!(server.count(), 1);
    let started = Instant::now();
    let options = QueryOptions {
        timeout: Some(Duration::from_secs(5)),
        ..QueryOptions::default()
    };
    client
        .get_published_file_details_with(&IDS, options)
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(server.count(), 3);
}

#[tokio::test]
async fn truncated_bodies_retry_without_accepting_partial_metadata() {
    let mut truncated = response(200, "", FIXTURE);
    truncated.truncate(truncated.len() - 32);
    let server = Server::start(vec![truncated.clone(), response(200, "", FIXTURE)]).await;
    server.query().await.unwrap();
    assert_eq!(server.count(), 2);

    let server = Server::start(vec![truncated]).await;
    let error = server.query().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert_eq!(error.details()["category"], "response_body");
    assert_eq!(server.count(), MAX_ATTEMPTS);
}

#[tokio::test]
async fn declared_and_streamed_oversize_bodies_are_rejected_without_retry() {
    use std::io::Write;

    let declared = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_RESPONSE_BYTES + 1
    )
    .into_bytes();
    let mut chunked =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
    for length in [MAX_RESPONSE_BYTES, 1] {
        chunked.extend_from_slice(format!("{length:x}\r\n").as_bytes());
        chunked.resize(chunked.len() + length, b' ');
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder
        .write_all(&vec![b' '; MAX_RESPONSE_BYTES + 1])
        .unwrap();
    let compressed = response(
        200,
        "Content-Encoding: gzip\r\n",
        &encoder.finish().unwrap(),
    );
    for reply in [declared, chunked, compressed] {
        let server = Server::start(vec![reply]).await;
        let error = server.query().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Overflow);
        assert_eq!(server.count(), 1);
    }
}

#[tokio::test]
async fn the_exact_response_size_limit_is_accepted() {
    let mut body = FIXTURE.to_vec();
    body.resize(MAX_RESPONSE_BYTES, b' ');
    let server = Server::start(vec![response(200, "", &body)]).await;
    assert!(server.query().await.is_ok());
}

#[tokio::test]
async fn cancelling_a_read_stops_its_retry_work() {
    let mut server = Server::start(vec![vec![], response(200, "", FIXTURE)]).await;
    let client = server.client();
    let running = client.clone();
    let task = tokio::spawn(async move { running.get_published_file_details(&IDS).await });
    server.requests.recv().await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(client.get_published_file_details(&IDS).await.is_ok());
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn a_stalled_attempt_can_retry_within_the_total_budget() {
    let server = Server::start(vec![vec![], response(200, "", FIXTURE)]).await;
    let options = QueryOptions {
        timeout: Some(Duration::from_secs(5)),
        request_timeout: Some(Duration::from_secs(1)),
    };
    let files = server
        .client()
        .get_published_file_details_with(&IDS, options)
        .await
        .unwrap();
    assert_eq!(metadata(&files[0]).title, "Test MOD 1");
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn the_overall_deadline_bounds_a_stalled_request() {
    let mut server = Server::start(vec![vec![]]).await;
    let client = server.client();
    let task = tokio::spawn(async move { client.get_published_file_details(&IDS).await });
    server.requests.recv().await.unwrap();
    tokio::time::pause();
    tokio::time::advance(OPERATION_TIMEOUT + Duration::from_secs(1)).await;
    assert_eq!(task.await.unwrap().unwrap_err().code, ErrorCode::Timeout);
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn http2_errors_discard_peer_text_from_every_error_output() {
    const MARKER: &str = "private-upstream-debug-text";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for _ in 0..=MAX_ATTEMPTS {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut preface = [0; 24];
            socket.read_exact(&mut preface).await.unwrap();
            assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            socket
                .write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            loop {
                let mut header = [0; 9];
                socket.read_exact(&mut header).await.unwrap();
                let length = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
                let mut payload = vec![0; length];
                socket.read_exact(&mut payload).await.unwrap();
                if header[3] == 4 && header[4] & 1 == 0 {
                    socket
                        .write_all(&[0, 0, 0, 4, 1, 0, 0, 0, 0])
                        .await
                        .unwrap();
                }
                if header[3] == 1 {
                    // Send GOAWAY with debug data once the request HEADERS arrive.
                    let mut goaway = vec![0, 0, (8 + MARKER.len()) as u8, 7, 0, 0, 0, 0, 0];
                    goaway.extend_from_slice(&0_u32.to_be_bytes());
                    goaway.extend_from_slice(&2_u32.to_be_bytes());
                    goaway.extend_from_slice(MARKER.as_bytes());
                    socket.write_all(&goaway).await.unwrap();
                    let mut remainder = [0; 4096];
                    while socket.read(&mut remainder).await.unwrap_or(0) != 0 {}
                    break;
                }
            }
        }
    });
    let client = SteamClient {
        http: reqwest::Client::builder()
            .no_proxy()
            .http2_prior_knowledge()
            .timeout(REQUEST_TIMEOUT)
            .retry(reqwest::retry::never())
            .build()
            .unwrap(),
        endpoint,
        timeout: OPERATION_TIMEOUT,
        request_timeout: REQUEST_TIMEOUT,
    };
    let raw = client.http.post(&client.endpoint).send().await.unwrap_err();
    assert!(format!("{raw:?}").contains(MARKER));
    let error = client.get_published_file_details(&IDS).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert_eq!(error.details()["category"], "request");
    tokio::time::timeout(REQUEST_TIMEOUT, server)
        .await
        .unwrap()
        .unwrap();
    let mut source: Option<&dyn std::error::Error> = Some(&error);
    while let Some(error) = source {
        assert!(!format!("{error} {error:?}").contains(MARKER));
        source = error.source();
    }
}

#[tokio::test(start_paused = true)]
async fn invalid_request_configuration_fails_without_retry() {
    let server = Server::start(vec![response(200, "", FIXTURE)]).await;
    let mut client = server.client();
    client.endpoint = "http://[invalid-request-config]".into();
    let started = Instant::now();
    let error = client.get_published_file_details(&IDS).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid);
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(server.count(), 0);
}

#[tokio::test]
async fn connection_failures_keep_their_category_without_request_details() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = SteamClient::new().unwrap();
    client.endpoint = format!(
        "http://{}/private-request-details",
        listener.local_addr().unwrap()
    );
    drop(listener);
    let error = client.get_published_file_details(&IDS).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert_eq!(error.details()["category"], "connection");
    assert!(!format!("{error} {error:?}").contains("private-request-details"));
}
