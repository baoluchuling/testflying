use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
    Router,
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::{
    io::{Cursor, Read},
    path::PathBuf,
    time::Duration,
};
use store_api::{
    registry::{ConnectorInput, Registry},
    ApiState,
};
use store_protocol::{
    catalog::{CatalogApp, CatalogReport, CatalogStatus},
    crypto, upload, Platform, StoreReply,
};
use store_provider::reports::{Action, FileInfo, Kind, Origin, Request as ReportRequest, CHUNK};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
};
use tower::ServiceExt;

const ADMIN: &str = "report-fixture-admin-token";
const CLIENT: &str = "report-fixture-business-token";
const APP: &str = "com.example.reports";

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    call_with_scheme(app, method, path, token, body, "https").await
}

async fn call_with_scheme(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
    scheme: &str,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .header("x-forwarded-proto", scheme)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (
        status,
        response.headers().clone(),
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
}

#[tokio::test]
async fn report_routes_keep_vendor_shapes_and_stream_the_same_bytes() {
    exercise_report_routes(false).await;
}

#[tokio::test]
async fn internal_report_refresh_requires_https_administrator_and_node_capability() {
    exercise_report_routes(true).await;
}

async fn exercise_report_routes(refresh_supported: bool) {
    let state = ApiState::new(
        Registry::open(":memory:", &"44".repeat(32)).unwrap(),
        ADMIN.into(),
        CLIENT.into(),
        "https://store.example.test".into(),
        PathBuf::from("nonexistent-test-releases"),
        Duration::from_secs(3),
    )
    .unwrap();
    let node = state
        .registry
        .create(ConnectorInput {
            name: "Report fixture".into(),
        })
        .unwrap();
    let token = state.registry.token(&node);
    for platform in [Platform::Ios, Platform::Android] {
        state
            .registry
            .ingest_catalog(
                &node.connector_id,
                &token,
                true,
                &CatalogReport {
                    schema_version: 1,
                    report_id: uuid::Uuid::new_v4().to_string(),
                    platform,
                    status: CatalogStatus::Ready,
                    account_fingerprint: Some("a".repeat(64)),
                    error_code: None,
                    apps: vec![CatalogApp {
                        bundle_identifier: APP.into(),
                        name: "Reports".into(),
                        store_app_id: (platform == Platform::Ios).then(|| "12345".into()),
                    }],
                },
            )
            .unwrap();
    }
    let app = store_api::router(state.clone());
    let account = state
        .registry
        .resolve_account(Platform::Android, APP)
        .unwrap();
    let config = format!("/v1/accounts/{}/report-source", account.id);
    let source = json!({"source":{"bucket":"pubsite_prod_rev_123","promotionObject":null,"customListingObject":null}});
    assert_eq!(
        call(&app, "PUT", &config, CLIENT, source.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", &config, ADMIN, Value::Null).await.2,
        br#"{"source":null}"#
    );
    let (status, _, saved) = call(&app, "PUT", &config, ADMIN, source.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), source);
    let mut source_with_clicks = source.clone();
    source_with_clicks["source"]["clicksObject"] = json!("stats/clicks/{packageName}_{yyyyMM}.csv");
    let (status, _, saved) = call(&app, "PUT", &config, ADMIN, source_with_clicks.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        source_with_clicks
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://{}/v1/connectors/{}/ws",
        listener.local_addr().unwrap(),
        node.connector_id
    );
    let serving = app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, serving).await.unwrap() });
    let mut request = ws_url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request.headers_mut().insert(
        "sec-websocket-protocol",
        crypto::SUBPROTOCOL.parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("x-store-report-protocol", "1".parse().unwrap());
    if refresh_supported {
        request
            .headers_mut()
            .insert("x-google-stats-protocol", "1".parse().unwrap());
        request
            .headers_mut()
            .insert("x-store-report-refresh-protocol", "1".parse().unwrap());
        request
            .headers_mut()
            .insert("x-apple-report-instances-protocol", "1".parse().unwrap());
    }
    let (mut socket, _) = connect_async(request).await.unwrap();
    let key = state.registry.purpose_key(&node, "message");
    let mut handshake = crypto::handshake(&key, &node.connector_id, true).unwrap();
    let mut buffer = vec![0; crypto::HANDSHAKE_BYTES];
    let size = handshake
        .write_message(
            &serde_json::to_vec(&json!({
                "connectorId":node.connector_id,"baseUrl":null,"appCatalogVersion":1
            }))
            .unwrap(),
            &mut buffer,
        )
        .unwrap();
    socket
        .send(Message::Binary(buffer[..size].to_vec().into()))
        .await
        .unwrap();
    let Message::Binary(reply) = socket.next().await.unwrap().unwrap() else {
        panic!("handshake")
    };
    handshake.read_message(&reply, &mut buffer).unwrap();
    let mut channel = crypto::Channel::new(handshake).unwrap();
    for record in channel.encrypt(b"confirm").unwrap() {
        socket.send(Message::Binary(record.into())).await.unwrap();
    }
    let Message::Binary(ready) = socket.next().await.unwrap().unwrap() else {
        panic!("ready")
    };
    assert_eq!(channel.decrypt(&ready).unwrap().unwrap(), b"ready");

    let bytes: Vec<u8> = (0..(CHUNK + 37)).map(|value| (value % 251) as u8).collect();
    let expected = bytes.clone();
    // The Google object can be compressed, while Open and Read describe the decoded CSV.
    let google_object_size = bytes.len() - 37;
    let second_bytes = bytes.iter().rev().copied().collect::<Vec<_>>();
    let second_expected = second_bytes.clone();
    let apple_id = uuid::Uuid::new_v4().to_string();
    let apple_part_id = uuid::Uuid::new_v4().to_string();
    let failed_part_id = uuid::Uuid::new_v4().to_string();
    let google_id = uuid::Uuid::new_v4().to_string();
    let promotion_id = uuid::Uuid::new_v4().to_string();
    let worker = tokio::spawn(async move {
        while let Some(Ok(message)) = socket.next().await {
            let plain = match message {
                Message::Ping(bytes) => {
                    socket.send(Message::Pong(bytes)).await.unwrap();
                    continue;
                }
                Message::Binary(bytes) => channel.decrypt(&bytes).unwrap(),
                _ => continue,
            };
            let Some(plain) = plain else { continue };
            let request: ReportRequest = serde_json::from_slice(&plain).unwrap();
            assert!(request
                .store_report
                .scope
                .play_source
                .as_ref()
                .is_none_or(|source| source.clicks_object.is_none()));
            let command = request.store_report;
            let scope = command.scope;
            assert_eq!(scope.identifier, APP);
            let (file_id, file_name, origin) = match scope.platform {
                Platform::Ios => {
                    assert_eq!(scope.apple_app_id.as_deref(), Some("12345"));
                    (
                        &apple_id,
                        "apple.txt.gz",
                        Origin::Apple {
                            segment: "fixture-segment".into(),
                            checksum: "a".repeat(32),
                        },
                    )
                }
                Platform::Android => {
                    assert_eq!(scope.play_source.unwrap().bucket, "pubsite_prod_rev_123");
                    (
                        &google_id,
                        "google.csv",
                        Origin::Google {
                            name: "stats/reports.csv".into(),
                            generation: "123456".into(),
                        },
                    )
                }
            };
            let info = FileInfo {
                file_id: file_id.clone(),
                file_name: file_name.into(),
                size_bytes: bytes.len() as u64,
                origin,
            };
            let mut second = info.clone();
            second.file_id = apple_part_id.clone();
            second.origin = Origin::Apple {
                segment: "fixture-second-segment".into(),
                checksum: "b".repeat(32),
            };
            let mut failed = second.clone();
            failed.file_id = failed_part_id.clone();
            let promotion = FileInfo {
                file_id: promotion_id.clone(),
                file_name: "promotional_content_id.csv".into(),
                size_bytes: bytes.len() as u64,
                origin: Origin::Google {
                    name: "stats/promotional_content/fixture_promotional_content_id.csv".into(),
                    generation: "123456".into(),
                },
            };
            let (status, body) = match command.action {
                Action::List { query } => {
                    let files = if scope.platform == Platform::Ios {
                        assert_eq!(query.kind, Kind::AppleDownloadsDetailed);
                        if let Some(id) = query.instance_id.as_deref() {
                            assert_eq!(id, "instance-1");
                            assert_eq!(query.period, "2026-11-30");
                        }
                        match query.period.as_str() {
                            "2026-11-29" => vec![info, second],
                            "2026-11-28" => vec![info, failed],
                            "2026-11-27" => vec![],
                            _ => vec![info],
                        }
                    } else if query.kind == Kind::GooglePromotion {
                        let stored = |file: FileInfo| FileInfo {
                            size_bytes: google_object_size as u64,
                            ..file
                        };
                        match query.period.as_str() {
                            "2026-10" => vec![stored(promotion)],
                            "2026-11" => vec![stored(info), stored(promotion)],
                            _ => vec![],
                        }
                    } else {
                        vec![FileInfo {
                            size_bytes: google_object_size as u64,
                            ..info
                        }]
                    };
                    (200, json!({"files":files,"expiresIn":300}))
                }
                Action::Refresh { query } => {
                    assert!(refresh_supported);
                    assert_eq!(scope.platform, Platform::Ios);
                    assert_eq!(query.kind, Kind::AppleDownloadsDetailed);
                    assert_eq!(query.period, "2026-11-30");
                    (200, json!({"files":[second],"expiresIn":300}))
                }
                Action::GoogleStats => {
                    assert!(refresh_supported);
                    assert_eq!(scope.platform, Platform::Android);
                    let file = format!("stats/promotional_content/report_{APP}_202611.csv");
                    (200, json!({"files":[file],"promotionCandidates":[file]}))
                }
                Action::AppleInstances { query } => {
                    assert!(refresh_supported);
                    assert_eq!(scope.platform, Platform::Ios);
                    assert_eq!(query.kind, Kind::AppleDownloadsDetailed);
                    assert_eq!(query.limit, 1);
                    assert!(query.processing_dates.is_empty());
                    assert!(query.granularities.is_empty());
                    let next = match query.cursor.as_deref() {
                        None => Some("next+/="),
                        Some("next+/=") => None,
                        value => panic!("unexpected cursor {value:?}"),
                    };
                    (
                        200,
                        json!({
                            "instances":[{"id":"instance-1","processingDate":"2026-11-30","granularity":"daily"}],
                            "nextCursor":next,
                        }),
                    )
                }
                Action::Open { file_id: id } if id == failed_part_id => (
                    503,
                    json!({"error":{"code":"connector_unavailable","message":"Fixture unavailable"}}),
                ),
                Action::Open { file_id: id } if id == apple_part_id => {
                    (200, json!({"file":second}))
                }
                Action::Open { file_id: id } if id == promotion_id => {
                    (200, json!({"file":promotion}))
                }
                Action::Open { file_id: id } => {
                    assert_eq!(&id, file_id);
                    (200, json!({"file":info}))
                }
                Action::Read {
                    file_id: id,
                    offset,
                    length,
                } => {
                    assert!(&id == file_id || id == apple_part_id || id == promotion_id);
                    let bytes = if id == apple_part_id {
                        &second_bytes
                    } else {
                        &bytes
                    };
                    let start = offset as usize;
                    (
                        200,
                        json!({"fileId":id,"offset":offset,"sizeBytes":bytes.len(),
                        "data":upload::encode_chunk(&bytes[start..start + length as usize])}),
                    )
                }
            };
            let reply = StoreReply {
                request_id: request.request_id,
                status,
                body,
            };
            for record in channel
                .encrypt(&serde_json::to_vec(&reply).unwrap())
                .unwrap()
            {
                socket.send(Message::Binary(record.into())).await.unwrap();
            }
        }
    });

    let stats = format!("/v1/admin/apps/android/{APP}/reports/stats");
    assert_ne!(
        call(&app, "GET", &stats, CLIENT, Value::Null).await.0,
        StatusCode::OK
    );
    assert_ne!(
        call_with_scheme(&app, "GET", &stats, ADMIN, Value::Null, "http")
            .await
            .0,
        StatusCode::OK
    );
    let (status, _, body) = call(&app, "GET", &stats, ADMIN, Value::Null).await;
    if refresh_supported {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["promotionCandidates"][0],
            format!("stats/promotional_content/report_{APP}_202611.csv")
        );
    } else {
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "google_stats_upgrade_required"
        );
    }
    let clicks = format!("/v1/store-management/apps/android/{APP}/reports?reportType=storePerformanceClicksByLanguage&month=2026-11&language=en-US");
    let (status, _, body) = call(&app, "GET", &clicks, CLIENT, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
        "store_report_clicks_upgrade_required"
    );
    let legacy_with_language = clicks.replace(
        "storePerformanceClicksByLanguage",
        "storePerformanceCountry",
    );
    assert_eq!(
        call(&app, "GET", &legacy_with_language, CLIENT, Value::Null)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    for (platform, query) in [
        ("ios", "filter%5Bname%5D=App+Store+Downloads+Detailed&filter%5BprocessingDate%5D=2026-11-30&filter%5Bgranularity%5D=DAILY"),
        ("ios", "filter%5Bname%5D=App+Downloads+Detailed&filter%5BprocessingDate%5D=2026-11-30&filter%5Bgranularity%5D=DAILY"),
        ("android", "reportType=storePerformanceCountry&month=2026-11"),
    ] {
        let list = format!("/v1/store-management/apps/{platform}/{APP}/reports?{query}");
        let (status, _, body) = call(&app, "GET", &list, CLIENT, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let listed: Value = serde_json::from_slice(&body).unwrap();
        let url = if platform == "ios" {
            assert_eq!(listed["data"][0]["id"], "fixture-segment");
            assert_eq!(listed["data"][0]["attributes"]["sizeInBytes"], expected.len());
            listed["data"][0]["attributes"]["url"].as_str().unwrap()
        } else {
            assert_eq!(listed["items"][0]["generation"], "123456");
            assert_eq!(listed["items"][0]["size"], google_object_size.to_string());
            listed["items"][0]["mediaLink"].as_str().unwrap()
        };
        let path = url.strip_prefix("https://store.example.test").unwrap();
        assert_eq!(call(&app, "GET", path, "invalid-token", Value::Null).await.0, StatusCode::UNAUTHORIZED);
        let (status, _, body) = call(&app, "GET", path, CLIENT, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected);

        let direct = format!("/v1/store-management/apps/{platform}/{APP}/reports/download?{query}");
        let (status, headers, body) = call(&app, "GET", &direct, CLIENT, Value::Null).await;
        let (content_type, name) = if platform == "ios" {
            ("application/gzip", "apple.txt.gz")
        } else {
            ("text/csv", "google.csv")
        };
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], content_type);
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            format!("attachment; filename=\"{name}\""),
        );
        assert_eq!(headers[header::CONTENT_LENGTH], expected.len().to_string());
        assert_eq!(body, expected);
    }
    for (month, count) in [(10, 1), (11, 2), (12, 0)] {
        let path = format!("/v1/store-management/apps/android/{APP}/reports/download?reportType=promotionalContent&month=2026-{month}");
        let (status, headers, body) = call(&app, "GET", &path, CLIENT, Value::Null).await;
        if count == 0 {
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
                "store_report_empty"
            );
            continue;
        }
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
        let mut zip = zip::ZipArchive::new(Cursor::new(body)).unwrap();
        assert_eq!(zip.len(), count);
        for index in 0..count {
            let mut csv = Vec::new();
            zip.by_index(index).unwrap().read_to_end(&mut csv).unwrap();
            assert_eq!(csv, expected);
        }
    }
    let instances = format!("/v1/store-management/apps/ios/{APP}/reports/instances?filter%5Bname%5D=App+Downloads+Detailed&limit=1");
    let (status, _, body) = call(&app, "GET", &instances, CLIENT, Value::Null).await;
    let page: Value = serde_json::from_slice(&body).unwrap();
    if refresh_supported {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            page["data"][0]["attributes"]["processingDate"],
            "2026-11-30"
        );
        let next = page["links"]["next"]
            .as_str()
            .unwrap()
            .strip_prefix("https://store.example.test")
            .unwrap();
        let (status, _, body) = call(&app, "GET", next, CLIENT, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert!(serde_json::from_slice::<Value>(&body).unwrap()["links"]["next"].is_null());
        let download = page["data"][0]["links"]["download"]
            .as_str()
            .unwrap()
            .strip_prefix("https://store.example.test")
            .unwrap();
        let (status, _, body) = call(&app, "GET", download, CLIENT, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected);
    } else {
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            page["error"]["code"],
            "store_report_instances_upgrade_required"
        );
    }
    let direct = |day| {
        format!("/v1/store-management/apps/ios/{APP}/reports/download?filter%5Bname%5D=App+Downloads+Detailed&filter%5BprocessingDate%5D=2026-11-{day}")
    };
    assert_eq!(
        call(&app, "GET", &direct(29), "invalid-token", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, headers, zip_bytes) = call(&app, "GET", &direct(29), CLIENT, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"apple-downloads-detailed-2026-11-29.zip\""
    );
    assert_eq!(headers[header::CONTENT_LENGTH], zip_bytes.len().to_string());
    let mut zip = zip::ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
    assert_eq!(zip.len(), 2);
    for (entry, data) in [
        ("001-apple.txt.gz", &expected),
        ("002-apple.txt.gz", &second_expected),
    ] {
        let mut original = Vec::new();
        zip.by_name(entry)
            .unwrap()
            .read_to_end(&mut original)
            .unwrap();
        assert_eq!(&original, data);
    }
    for (day, status, error) in [
        (27, StatusCode::NOT_FOUND, "store_report_empty"),
        (28, StatusCode::SERVICE_UNAVAILABLE, "connector_unavailable"),
    ] {
        let (actual, headers, body) = call(&app, "GET", &direct(day), CLIENT, Value::Null).await;
        assert_eq!(actual, status);
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            error
        );
    }
    let refresh = format!("/v1/admin/apps/ios/{APP}/reports/refresh-download?filter%5Bname%5D=App+Downloads+Detailed&filter%5BprocessingDate%5D=2026-11-30");
    assert_eq!(
        call(&app, "POST", &refresh, CLIENT, Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call_with_scheme(&app, "POST", &refresh, ADMIN, Value::Null, "http")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "GET", &refresh, ADMIN, Value::Null).await.0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    let public_refresh = format!("{}&forceRefresh=true", direct(30));
    assert_eq!(
        call(&app, "GET", &public_refresh, CLIENT, Value::Null)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, headers, contents) = call(&app, "POST", &refresh, ADMIN, Value::Null).await;
    if refresh_supported {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers[header::CONTENT_TYPE], "application/gzip");
        assert_eq!(contents, second_expected);
    } else {
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&contents).unwrap()["error"]["code"],
            "store_report_refresh_upgrade_required"
        );
    }
    let (status, _, contents) = call(&app, "GET", &direct(30), CLIENT, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(contents, expected);
    worker.abort();
    server.abort();
}
