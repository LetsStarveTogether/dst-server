use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use chrono::NaiveDate;
use dst_server::{
    ErrorCode, KleiClient, Outcome, Proxy,
    klei::{
        BatchOptions, KleiConfig, KleiEndpoints, Platform, Region, RequestOptions, Room, RoomQuery,
        SearchOptions, VersionOptions, VersionType, parse_players, parse_versions,
    },
    set_default_proxy,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Semaphore, oneshot, watch},
    task::{JoinHandle, JoinSet},
};

#[path = "external/search.rs"]
mod search;

const VERSION_HTML: &str = r#"
<h1>Don't Starve Together</h1>
<li class="cCmsRecord_row" data-rowID="2754">
  <a href="https://example.test/736959" class="cRelease"
     data-releaseID="2754" data-currentRelease>
    <span class="cUpdate_hotfix"></span>
    <h3 class="ipsType_sectionHead">
      736959 <span class="ipsBadge">Release</span>
    </h3>
    <div class="ipsDataItem_meta">Released 06/11/26</div>
  </a>
</li>
<ul class="ipsPagination"><li>Page 1 of 35</li></ul>
"#;

fn lobby_row(id: &str) -> Value {
    json!({"__rowId": id, "__addr": "127.0.0.1", "name": "DST cluster", "port": 10999,
        "host": "KU_HOST", "connected": 3, "maxconnections": 6, "v": 736959,
        "allownewplayers": true, "clanonly": false, "clienthosted": false, "dedicated": true,
        "fo": false, "lanonly": false, "mods": true, "password": false, "pvp": false,
        "serverpaused": false, "platform": 1, "session": "session-id", "guid": "guid",
        "intent": "social", "steamroom": "steam-room", "season": "dry",
        "secondaries": {"2": {"id": "2", "__addr": "127.0.0.2", "port": 11000}, "3": {"id": "3"}},
        "future_field": {"integer": 9_007_199_254_740_993_i64, "value": null}})
}

fn room_row(id: &str) -> Value {
    let mut row = lobby_row(id);
    row.as_object_mut().unwrap().extend(json!({"tick": 12345, "clientmodsoff": false, "nat": 1,
        "mods_info": [["workshop-1", {"name":"Example mod"}], null],
        "players": "return-- players\n{{name='Mod Hero',netid='76561198000000002',prefab='workshop-123-character',colour='F02D0EFF',eventlevel=1}}"
    }).as_object().unwrap().clone());
    row
}

struct Request {
    method: String,
    path: String,
    headers: String,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    chunked: bool,
    body_delay: Duration,
}

impl Response {
    fn json(value: Value) -> Self {
        Self {
            status: 200,
            headers: vec![],
            body: serde_json::to_vec(&value).unwrap(),
            chunked: false,
            body_delay: Duration::ZERO,
        }
    }
}

struct Server {
    base: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start<F, Fut>(handler: F) -> anyhow::Result<Self>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            let mut workers = JoinSet::new();
            loop {
                tokio::select! {
                    connection = listener.accept() => {
                        let (mut socket, _) = connection.unwrap();
                        let handler = handler.clone();
                        workers.spawn(async move {
                            let mut data = Vec::new();
                            let split = loop {
                                let mut chunk = [0; 1024];
                                let count = socket.read(&mut chunk).await?;
                                if count == 0 { return Ok::<_, std::io::Error>(()); }
                                data.extend_from_slice(&chunk[..count]);
                                if let Some(index) = data.windows(4).position(|bytes| bytes == b"\r\n\r\n") { break index + 4; }
                                assert!(data.len() < 64 * 1024);
                            };
                            let headers = String::from_utf8(data[..split].to_vec()).unwrap();
                            let first = headers.lines().next().unwrap().split_whitespace().collect::<Vec<_>>();
                            let method = first[0].to_owned();
                            let path = first[1].to_owned();
                            let length: usize = headers.lines().filter_map(|line| line.split_once(':'))
                                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                                .map_or(0, |(_, length)| length.trim().parse().unwrap());
                            while data.len() - split < length {
                                let mut chunk = [0; 1024];
                                let count = socket.read(&mut chunk).await?;
                                if count == 0 { return Ok(()); }
                                data.extend_from_slice(&chunk[..count]);
                            }
                            let response = handler(Request { method, path, headers, body: data[split..split + length].to_vec() }).await;
                            let mut headers = format!("HTTP/1.1 {} Response\r\nConnection: close\r\n", response.status);
                            for (key, value) in response.headers { headers.push_str(&format!("{key}: {value}\r\n")); }
                            headers.push_str(&if response.chunked { "Transfer-Encoding: chunked\r\n\r\n".into() } else { format!("Content-Length: {}\r\n\r\n", response.body.len()) });
                            socket.write_all(headers.as_bytes()).await?;
                            tokio::time::sleep(response.body_delay).await;
                            if response.chunked {
                                for chunk in response.body.chunks(7) {
                                    socket.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await?;
                                    socket.write_all(chunk).await?;
                                    socket.write_all(b"\r\n").await?;
                                }
                                socket.write_all(b"0\r\n\r\n").await?;
                            } else { socket.write_all(&response.body).await?; }
                            socket.shutdown().await?;
                            Ok(())
                        });
                    }
                    result = workers.join_next(), if !workers.is_empty() => {
                        if let Some(Err(error)) = result { panic!("mock HTTP handler failed: {error}"); }
                    }
                }
            }
        });
        Ok(Self { base, task })
    }

    fn config(&self) -> KleiConfig {
        KleiConfig {
            access_token: Some("test-credential".into()),
            proxy: Some(Proxy::Direct),
            endpoints: KleiEndpoints {
                builds: format!("{}/builds", self.base),
                versions: format!("{}/versions", self.base),
                regions: format!("{}/regions", self.base),
                lobby: format!("{}/{{region}}-{{platform}}", self.base),
                room: format!("{}/{{region}}/room", self.base),
            },
            ..Default::default()
        }
    }
}

#[test]
fn lobby_discovery_uses_exact_wire_names() -> anyhow::Result<()> {
    assert_eq!(
        json!(Region::ALL),
        json!(["us-east-1", "eu-central-1", "ap-southeast-1", "ap-east-1"])
    );
    assert!("US-EAST-1".parse::<Region>().is_err());
    assert_eq!(
        json!(Platform::ALL),
        json!(["Steam", "PSN", "Rail", "XBone", "Switch"])
    );
    for id in ["", " ", "bad\0id", &"x".repeat(4097)] {
        assert_eq!(
            RoomQuery::new(id, Region::UsEast).unwrap_err().code,
            ErrorCode::Invalid
        );
        assert!(
            serde_json::from_value::<RoomQuery>(json!({"row_id": id, "region": "us-east-1"}))
                .is_err()
        );
    }
    assert_eq!("xbone".parse::<Platform>()?.lobby_name(), "XBone");
    assert!(serde_json::from_value::<Platform>(json!("xbone")).is_err());
    Ok(())
}

#[test]
fn versions_and_lua_players_preserve_source_fields() -> anyhow::Result<()> {
    let html = VERSION_HTML
        .replace("736959", "736960")
        .replace("06/11/26", "06/10/26...")
        + &VERSION_HTML.replace("736959", "736958")
        + VERSION_HTML;
    let versions = parse_versions(&html)?;
    assert_eq!(
        versions
            .iter()
            .map(|version| version.number)
            .collect::<Vec<_>>(),
        [736959, 736958, 736960]
    );
    assert_eq!(versions[0].kind, VersionType::Release);
    assert_eq!(
        versions[0].date,
        NaiveDate::from_ymd_opt(2026, 6, 11).unwrap()
    );
    assert_eq!(
        (versions[0].row_id, versions[0].release_id),
        (Some(2754), Some(2754))
    );
    assert!(versions[0].is_hotfix && versions[0].is_current_release);
    for html in [
        "<html><title>Maintenance</title></html>".into(),
        "<li class='cCmsRecord_row'>broken</li>".into(),
        VERSION_HTML.replace("736959 ", "73,6959 "),
        VERSION_HTML.replace("736959 ", "736959.1 "),
        VERSION_HTML.replace("736959 ", "736959 736960 "),
        VERSION_HTML.replace("06/11/26", "06/11/20260"),
        VERSION_HTML.replace("06/11/26", "06/11/26.."),
        VERSION_HTML.replace("06/11/26", "06/11/26...extra"),
        VERSION_HTML.replace("06/11/26", "106/11/26"),
        VERSION_HTML.replace("06/11/26", "02/29/26"),
        VERSION_HTML.replace("Release</span>", "unknown</span>"),
    ] {
        assert_eq!(parse_versions(&html).unwrap_err().code, ErrorCode::Protocol);
    }
    for players in [
        Value::Null,
        json!(""),
        json!(" \n"),
        json!("{}"),
        json!("return{}"),
        json!("return--comment\n{}"),
        json!([]),
    ] {
        assert!(parse_players(players)?.is_empty());
    }
    for source in [
        "returning {}",
        "return require('untrusted')",
        "return {{name=os.execute('untrusted')}}",
        "return {},{}",
        "return {}; print('untrusted')",
        "return {name='Wilson'}",
        "return {[1]={},[3]={}}",
        "return {[1]={},named={}}",
        "return {[1]={},[1]={}}",
    ] {
        assert_eq!(
            parse_players(json!(source)).unwrap_err().code,
            ErrorCode::Protocol,
            "{source}"
        );
    }
    let mut row = room_row("row-1");
    row["region"] = json!("us-east-1");
    row["season"] = json!("mod_season_未收录");
    row["mode"] = json!("mod_mode_v2");
    row["intent"] = json!("custom_intent");
    row["platform"] = json!(33);
    let room: Room = serde_json::from_value(row)?;
    assert_eq!(room.players[0].prefab, "workshop-123-character");
    assert_eq!(room.players[0].netid, "76561198000000002");
    assert_eq!(
        room.lobby.extra["future_field"]["integer"],
        json!(9_007_199_254_740_993_i64)
    );
    assert!(!room.lobby.extra.contains_key("players"));
    let serialized = serde_json::to_value(room)?;
    assert_eq!(serialized["tick"], 12345);
    assert_eq!(serialized["season"], "mod_season_未收录");
    assert_eq!(serialized["mode"], "mod_mode_v2");
    assert_eq!(serialized["intent"], "custom_intent");
    assert_eq!(serialized["platform"], 33);
    Ok(())
}

#[tokio::test]
async fn endpoints_preserve_strict_data_and_successful_empty_results() -> anyhow::Result<()> {
    let server = Server::start(|request| async move {
        match request.path.as_str() {
            "/builds" => Response::json(json!({
                "release": ["736959", 736958],
                "updatebeta": [736960, "unknown", "736961", 736959],
                "empty": [],
                "unavailable": ["unknown", null, "+800000", -1],
                "metadata": {"source":"fixture"}
            })),
            "/versions" => Response {
                body: VERSION_HTML
                    .replace("736959 ", "736,959 ")
                    .replace("06/11/26", "06/11/2026")
                    .into_bytes(),
                ..Response::json(Value::Null)
            },
            "/regions" => Response::json(
                json!({"LobbyRegions": [{"Region":"us-east-1"}, {"Region":"eu-central-1"}]}),
            ),
            "/us-east-1-Steam" => Response::json(json!({"GET": [lobby_row("row-1")]})),
            "/us-east-1/room" => {
                assert_eq!(request.method, "POST");
                assert!(
                    request
                        .headers
                        .to_ascii_lowercase()
                        .contains("content-type: application/json")
                );
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(payload["__gameId"], "DontStarveTogether");
                assert_eq!(payload["__token"], "test-credential");
                let rows = if payload["query"]["__rowId"] == "missing" {
                    vec![]
                } else {
                    vec![room_row("row-1")]
                };
                Response::json(json!({"GET": rows}))
            }
            _ => Response::json(json!({"GET": []})),
        }
    })
    .await?;
    let client = KleiClient::new_with(server.config())?;
    assert_eq!(client.get_latest_build().await?, 736959);
    assert_eq!(
        client
            .get_latest_build_with(VersionOptions {
                branch: Some("updatebeta".into()),
                ..Default::default()
            })
            .await?,
        736961
    );
    for invalid in ["unavailable", "empty", "missing", "metadata"] {
        assert_eq!(
            client
                .get_latest_build_with(VersionOptions {
                    branch: Some(invalid.into()),
                    ..Default::default()
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::Protocol
        );
    }
    let summary = client.get_version_summary().await?;
    let Outcome::Success { value } = summary.announcements else {
        panic!("expected version announcements");
    };
    assert_eq!(value.max_release, Some(736959));
    assert_eq!(
        value.marked_current[0].date,
        NaiveDate::from_ymd_opt(2026, 6, 11).unwrap()
    );
    assert_eq!(client.get_regions().await?, ["us-east-1", "eu-central-1"]);
    let lobby = client
        .get_lobby(Region::UsEast, Platform::Steam)
        .await?
        .rows
        .remove(0);
    assert_eq!(lobby.region, Region::UsEast);
    assert_eq!(lobby.connect_code(), "c_connect('127.0.0.1', 10999)");
    let secondaries = lobby.secondaries.unwrap();
    assert_eq!(secondaries["2"].addr.unwrap().octets(), [127, 0, 0, 2]);
    assert!(secondaries["3"].addr.is_none());
    let room = client.get_room("row-1", Region::UsEast).await?.unwrap();
    assert_eq!(room.players[0].prefab, "workshop-123-character");
    assert_eq!(room.mods_info.unwrap()[1], Value::Null);
    assert!(client.get_room("missing", Region::UsEast).await?.is_none());
    assert!(
        client
            .get_lobby(Region::ApEast, Platform::Steam)
            .await?
            .rows
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn defaults_can_be_overridden_and_invalid_calls_never_reach_the_service() -> anyhow::Result<()>
{
    let requests = Arc::new(AtomicUsize::new(0));
    let server = Server::start({
        let requests = requests.clone();
        move |request| {
            requests.fetch_add(1, Ordering::SeqCst);
            async move {
                match request.path.as_str() {
                    "/builds" => Response::json(json!({"release":[1], "test":[2]})),
                    "/ap-east-1-Steam" => Response {
                        body_delay: Duration::from_millis(200),
                        ..Response::json(json!({"GET": []}))
                    },
                    _ => Response {
                        status: 503,
                        ..Response::json(Value::Null)
                    },
                }
            }
        }
    })
    .await?;
    let client = KleiClient::new_with(KleiConfig {
        branch: "test".into(),
        platforms: vec![Platform::Steam],
        regions: vec![Region::ApEast],
        ..server.config()
    })?;
    assert_eq!(client.get_latest_build().await?, 2);
    assert_eq!(
        client
            .get_latest_build_with(VersionOptions {
                branch: Some("release".into()),
                ..Default::default()
            })
            .await?,
        1
    );
    assert_eq!(client.get_version_summary().await?.branch, "test");
    assert_eq!(
        client
            .get_lobby_with(
                Region::ApEast,
                Platform::Steam,
                RequestOptions {
                    timeout: Some(Duration::from_millis(50))
                }
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Timeout
    );
    let results = client.get_lobbies().await?;
    assert_eq!(results.len(), 1);
    assert!(matches!(results[0].result, Outcome::Success { .. }));
    let dispatched = requests.load(Ordering::SeqCst);
    assert_eq!(
        client
            .get_version_summary_with(VersionOptions {
                branch: Some(" ".into()),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::Invalid
    );
    assert_eq!(
        client
            .get_rooms_with(
                [],
                BatchOptions {
                    concurrency: Some(0),
                    ..Default::default()
                }
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::Invalid
    );
    assert_eq!(
        client
            .get_lobbies_with(SearchOptions {
                timeout: Some(Duration::ZERO),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::Invalid
    );
    let empty = client
        .search_rooms_with(SearchOptions {
            platforms: Some(vec![]),
            ..Default::default()
        })
        .await?;
    assert_eq!(empty.summary, Default::default());
    assert_eq!(requests.load(Ordering::SeqCst), dispatched);
    Ok(())
}

#[tokio::test]
async fn successful_http_responses_must_identify_results_for_the_query() -> anyhow::Result<()> {
    let server = Server::start(|request| async move {
        if request.method == "GET" {
            return Response::json(json!({"error": "unavailable"}));
        }
        let payload: Value = serde_json::from_slice(&request.body).unwrap();
        let id = payload["query"]["__rowId"].as_str().unwrap();
        let response = match id {
            "missing-field" => json!({}),
            "positional" => json!([[]]),
            "duplicate-field" => {
                return Response {
                    body: br#"{"GET":[],"GET":[]}"#.to_vec(),
                    ..Response::json(Value::Null)
                };
            }
            "different-row" => json!({"GET": [room_row("another-room")]}),
            "multiple" => json!({"GET": [room_row(id), room_row(id)]}),
            "different-region" => {
                let mut row = room_row(id);
                row["region"] = json!("eu-central-1");
                json!({"GET": [row]})
            }
            _ => unreachable!(),
        };
        Response::json(response)
    })
    .await?;
    let client = KleiClient::new_with(server.config())?;
    assert_eq!(
        client.get_regions().await.unwrap_err().code,
        ErrorCode::Protocol
    );
    assert_eq!(
        client
            .get_lobby(Region::UsEast, Platform::Steam)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Protocol
    );
    for id in [
        "missing-field",
        "positional",
        "duplicate-field",
        "different-row",
        "multiple",
        "different-region",
    ] {
        assert_eq!(
            client.get_room(id, Region::UsEast).await.unwrap_err().code,
            ErrorCode::Protocol,
            "{id}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn failed_and_redirected_queries_never_become_empty_successes() -> anyhow::Result<()> {
    let count = Arc::new(AtomicUsize::new(0));
    let server = Server::start({
        let count = count.clone();
        move |request| {
            count.fetch_add(1, Ordering::SeqCst);
            async move {
                let mut response = Response::json(json!({"GET": []}));
                if request.path.contains("room") {
                    response.status = 307;
                    response
                        .headers
                        .push(("Location".into(), "/stolen-token".into()));
                } else {
                    response.status = 503;
                }
                response
            }
        }
    })
    .await?;
    let client = KleiClient::new_with(server.config())?;
    let error = client.get_room("row", Region::UsEast).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Transport);
    assert_eq!(error.details()["status"], 307);
    assert!(!error.message.contains("test-credential"));
    let error = client
        .get_lobby(Region::UsEast, Platform::Steam)
        .await
        .unwrap_err();
    assert_eq!(error.details()["status"], 503);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(
        "us-east-1.klei.com.attacker.invalid/path"
            .parse::<Region>()
            .is_err()
    );
    assert!("moon-base-1".parse::<Region>().is_err());
    let client = KleiClient::new()?;
    assert_eq!(
        client.get_rooms(Vec::new()).await.unwrap_err().code,
        ErrorCode::Invalid
    );
    assert_eq!(count.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn body_limits_cover_chunking_gzip_and_time_after_headers() -> anyhow::Result<()> {
    const COMPRESSED: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 171, 86, 114, 119, 13, 81, 178, 138, 142, 213, 81, 42,
        72, 76, 73, 201, 204, 75, 87, 178, 82, 170, 24, 5, 163, 96, 20, 140, 88, 160, 84, 11, 0, 5,
        190, 154, 236, 23, 4, 0, 0,
    ];
    for mode in ["length", "chunked", "gzip", "timeout"] {
        let server = Server::start(move |_| async move {
            let mut response = Response::json(json!({"GET": [], "padding": "x".repeat(1024)}));
            if mode == "gzip" {
                response.body = COMPRESSED.to_vec();
                response
                    .headers
                    .push(("Content-Encoding".into(), "gzip".into()));
            }
            response.chunked = mode != "length";
            if mode == "timeout" {
                response.body = b"{\"GET\":[]}".to_vec();
                response.body_delay = Duration::from_millis(200);
            }
            response
        })
        .await?;
        let mut config = server.config();
        config.max_response_bytes = 64;
        config.timeout = if mode == "timeout" {
            Duration::from_millis(50)
        } else {
            Duration::from_secs(2)
        };
        let client = KleiClient::new_with(config)?;
        let error = client
            .get_lobby(Region::UsEast, Platform::Steam)
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            if mode == "timeout" {
                ErrorCode::Timeout
            } else {
                ErrorCode::Overflow
            },
            "{mode}: {error}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn room_batches_bound_pending_work_and_keep_order_with_partial_failures() -> anyhow::Result<()>
{
    let release = Arc::new(Semaphore::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let consumed = Arc::new(AtomicUsize::new(0));
    let (ready_tx, ready_rx) = oneshot::channel();
    let ready = Arc::new(std::sync::Mutex::new(Some(ready_tx)));
    let (last_tx, last_rx) = watch::channel(false);
    let server = Server::start({
        let release = release.clone();
        let active = active.clone();
        let maximum = maximum.clone();
        move |request| {
            let release = release.clone();
            let active = active.clone();
            let maximum = maximum.clone();
            let ready = ready.clone();
            let last_tx = last_tx.clone();
            let mut last_rx = last_rx.clone();
            async move {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(now, Ordering::SeqCst);
                if now == 3
                    && let Some(ready) = ready.lock().unwrap().take()
                {
                    let _ = ready.send(());
                }
                let _permit = release.acquire().await.unwrap();
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                let id = payload["query"]["__rowId"].as_str().unwrap();
                if id == "0" {
                    last_rx.wait_for(|last| *last).await.unwrap();
                }
                if id == "19" {
                    last_tx.send_replace(true);
                }
                let mut response = Response::json(json!({"GET": [room_row(id)]}));
                if id == "5" {
                    response.status = 503;
                }
                if id == "17" {
                    let mut row = room_row(id);
                    row["tick"] = json!("invalid");
                    response = Response::json(json!({"GET": [row]}));
                }
                if id == "18" {
                    response = Response::json(json!({"GET": []}));
                }
                active.fetch_sub(1, Ordering::SeqCst);
                response
            }
        }
    })
    .await?;
    let mut config = server.config();
    config.room_concurrency = 3;
    let client = Arc::new(KleiClient::new_with(config)?);
    let task = tokio::spawn({
        let client = client.clone();
        let consumed = consumed.clone();
        async move {
            client
                .get_rooms((0..20).map(move |index| {
                    consumed.fetch_add(1, Ordering::SeqCst);
                    RoomQuery::new(index.to_string(), Region::UsEast).unwrap()
                }))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), ready_rx).await??;
    assert_eq!(consumed.load(Ordering::SeqCst), 3);
    release.add_permits(3);
    let results = tokio::time::timeout(Duration::from_secs(5), task).await???;
    assert_eq!(maximum.load(Ordering::SeqCst), 3);
    assert_eq!(
        results
            .iter()
            .map(|result| result.query.row_id().to_owned())
            .collect::<Vec<_>>(),
        (0..20).map(|index| index.to_string()).collect::<Vec<_>>()
    );
    for (index, result) in results.into_iter().enumerate() {
        match (index, result.result) {
            (5, Outcome::Failure { error }) => assert_eq!(error.code, ErrorCode::Transport),
            (17, Outcome::Failure { error }) => assert_eq!(error.code, ErrorCode::Protocol),
            (18, Outcome::Success { value: None }) => {}
            (index, Outcome::Success { value: Some(room) }) => {
                assert_eq!(room.lobby.row_id, index.to_string())
            }
            (index, value) => panic!("unexpected result {index}: {value:?}"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn discovery_skips_invalid_rows_and_preserves_failed_lobbies() -> anyhow::Result<()> {
    let server = Server::start(|request| async move {
        if request.path == "/us-east-1-Steam" {
            let mut invalid_version = lobby_row("bad-version");
            invalid_version["v"] = json!(-1);
            let mut invalid_address = lobby_row("bad-address");
            invalid_address["__addr"] = json!("invalid");
            let mut invalid_secondary = lobby_row("bad-secondary");
            invalid_secondary["secondaries"]["2"]["port"] = json!(65_536);
            Response::json(json!({
                "GET": [invalid_version, invalid_address, lobby_row("row-1"), invalid_secondary]
            }))
        } else if request.path.ends_with("/room") {
            Response::json(json!({"GET":[room_row("row-1")]}))
        } else {
            Response {
                status: 503,
                ..Response::json(Value::Null)
            }
        }
    })
    .await?;
    let client = KleiClient::new_with(server.config())?;
    let result = client.discover_rooms().await?;
    assert_eq!(result.lobbies.len(), 20);
    assert!(
        matches!(&result.lobbies[0].result, Outcome::Success { value } if value.invalid == 3 && value.rows.len() == 1)
    );
    assert_eq!(
        result
            .lobbies
            .iter()
            .filter(|item| matches!(item.result, Outcome::Failure { .. }))
            .count(),
        19
    );
    assert_eq!(result.rooms.len(), 1);
    assert!(
        matches!(&result.rooms[0].result, Outcome::Success { value: Some(room) } if room.lobby.row_id == "row-1")
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_a_batch_stops_consuming_its_input() -> anyhow::Result<()> {
    let release = Arc::new(Semaphore::new(0));
    let consumed = Arc::new(AtomicUsize::new(0));
    let (received, mut arrivals) = watch::channel(0);
    let server = Server::start({
        let release = release.clone();
        move |_| {
            let release = release.clone();
            let received = received.clone();
            async move {
                received.send_modify(|count| *count += 1);
                let _permit = release.acquire().await.unwrap();
                Response::json(json!({"GET": []}))
            }
        }
    })
    .await?;
    let mut config = server.config();
    config.room_concurrency = 3;
    let client = KleiClient::new_with(config)?;
    let task = tokio::spawn({
        let consumed = consumed.clone();
        async move {
            client
                .get_rooms((0..200).map(move |index| {
                    consumed.fetch_add(1, Ordering::SeqCst);
                    RoomQuery::new(index.to_string(), Region::UsEast).unwrap()
                }))
                .await
        }
    });
    tokio::time::timeout(
        Duration::from_secs(2),
        arrivals.wait_for(|count| *count == 3),
    )
    .await??;
    assert_eq!(consumed.load(Ordering::SeqCst), 3);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release.add_permits(3);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(consumed.load(Ordering::SeqCst), 3);
    assert_eq!(*arrivals.borrow(), 3);
    Ok(())
}

#[tokio::test]
async fn proxy_precedence_in_an_isolated_process() -> anyhow::Result<()> {
    const MARKER: &str = "DST_KLEI_PROXY_TEST_ENDPOINT";
    if let Ok(endpoint) = std::env::var(MARKER) {
        let mut config = KleiConfig::default();
        config.endpoints.builds = endpoint;
        let from_env = KleiClient::new_with(config.clone())?;
        set_default_proxy(Proxy::Direct)?;
        let direct = KleiClient::new_with(config.clone())?;
        let proxy = std::env::var("HTTP_PROXY")?;
        config.proxy = Some(Proxy::Url(proxy.clone()));
        let explicit = KleiClient::new_with(config.clone())?;
        assert_eq!(from_env.get_latest_build().await?, 2);
        assert_eq!(direct.get_latest_build().await?, 1);
        assert_eq!(explicit.get_latest_build().await?, 2);
        set_default_proxy(Proxy::Url(proxy))?;
        config.proxy = Some(Proxy::Direct);
        assert_eq!(KleiClient::new_with(config)?.get_latest_build().await?, 1);
        return Ok(());
    }
    let server = Server::start(|_| async { Response::json(json!({"release": [1]})) }).await?;
    let proxy = Server::start(|_| async { Response::json(json!({"release": [2]})) }).await?;
    let output = tokio::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "proxy_precedence_in_an_isolated_process",
            "--nocapture",
        ])
        .env(MARKER, format!("{}/builds", server.base))
        .env("HTTP_PROXY", &proxy.base)
        .env("http_proxy", &proxy.base)
        .env_remove("REQUEST_METHOD")
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .kill_on_drop(true)
        .output()
        .await?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
