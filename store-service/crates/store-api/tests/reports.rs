use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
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
) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (
        status,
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
        call(&app, "GET", &config, ADMIN, Value::Null).await.1,
        br#"{"source":null}"#
    );
    let (status, saved) = call(&app, "PUT", &config, ADMIN, source.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), source);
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
    let apple_id = uuid::Uuid::new_v4().to_string();
    let google_id = uuid::Uuid::new_v4().to_string();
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
            let body = match command.action {
                Action::List { query } => {
                    if scope.platform == Platform::Ios {
                        assert_eq!(query.kind, Kind::AppleDownloadsDetailed);
                    }
                    json!({"files":[info],"expiresIn":300})
                }
                Action::Open { file_id: id } => {
                    assert_eq!(&id, file_id);
                    json!({"file":info})
                }
                Action::Read {
                    file_id: id,
                    offset,
                    length,
                } => {
                    assert_eq!(&id, file_id);
                    let start = offset as usize;
                    json!({"fileId":id,"offset":offset,"sizeBytes":bytes.len(),
                        "data":upload::encode_chunk(&bytes[start..start + length as usize])})
                }
            };
            let reply = StoreReply {
                request_id: request.request_id,
                status: 200,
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

    for (platform, query) in [
        ("ios", "filter%5Bname%5D=App+Store+Downloads+Detailed&filter%5BprocessingDate%5D=2026-11-30&filter%5Bgranularity%5D=DAILY"),
        ("ios", "filter%5Bname%5D=App+Downloads+Detailed&filter%5BprocessingDate%5D=2026-11-30&filter%5Bgranularity%5D=DAILY"),
        ("android", "reportType=storePerformanceCountry&month=2026-11"),
    ] {
        let list = format!("/v1/store-management/apps/{platform}/{APP}/reports?{query}");
        let (status, body) = call(&app, "GET", &list, CLIENT, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let listed: Value = serde_json::from_slice(&body).unwrap();
        let url = if platform == "ios" {
            assert_eq!(listed["data"][0]["id"], "fixture-segment");
            assert_eq!(listed["data"][0]["attributes"]["sizeInBytes"], expected.len());
            listed["data"][0]["attributes"]["url"].as_str().unwrap()
        } else {
            assert_eq!(listed["items"][0]["generation"], "123456");
            assert_eq!(listed["items"][0]["size"], expected.len().to_string());
            listed["items"][0]["mediaLink"].as_str().unwrap()
        };
        let path = url.strip_prefix("https://store.example.test").unwrap();
        assert_eq!(call(&app, "GET", path, "invalid-token", Value::Null).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&app, "GET", path, CLIENT, Value::Null).await, (StatusCode::OK, expected.clone()));
    }
    worker.abort();
    server.abort();
}
