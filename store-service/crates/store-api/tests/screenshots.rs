mod support;
use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::{
    io::Cursor,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use store_api::{registry::Registry, ApiState, ScreenshotUploader};
use store_protocol::crypto;
use tokio::sync::mpsc;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};
use tower::ServiceExt;

const ADMIN: &str = "test-screenshot-admin-token";
const BUSINESS: &str = "test-screenshot-business-token";

fn state() -> Arc<ApiState> {
    state_with_releases(PathBuf::from("unused-releases"))
}

fn state_with_releases(release_root: PathBuf) -> Arc<ApiState> {
    state_with_database(release_root, ":memory:")
}

fn state_with_database(release_root: PathBuf, database: &str) -> Arc<ApiState> {
    ApiState::new(
        Registry::open(database, "test-screenshot-signing-key-0123456789").unwrap(),
        ADMIN.into(),
        BUSINESS.into(),
        "https://center.example.invalid/store-api".into(),
        release_root,
        Duration::from_secs(1),
    )
    .unwrap()
}

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn screenshot_socket(
    addr: std::net::SocketAddr,
    id: &str,
    token: &str,
    key: &str,
) -> (Socket, crypto::Channel) {
    let mut request = format!("ws://{addr}/v1/connectors/{id}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
        .headers_mut()
        .insert("x-forwarded-proto", "https".parse().unwrap());
    request.headers_mut().insert(
        "sec-websocket-protocol",
        crypto::SUBPROTOCOL.parse().unwrap(),
    );
    let mut socket = connect_async(request).await.unwrap().0;
    let mut handshake = crypto::handshake(key, id, true).unwrap();
    let mut buffer = vec![0; crypto::HANDSHAKE_BYTES];
    let registration = json!({"connectorId":id}).to_string();
    let size = handshake
        .write_message(registration.as_bytes(), &mut buffer)
        .unwrap();
    socket
        .send(Message::Binary(buffer[..size].to_vec().into()))
        .await
        .unwrap();
    let Message::Binary(reply) = socket.next().await.unwrap().unwrap() else {
        panic!("missing handshake")
    };
    handshake.read_message(&reply, &mut buffer).unwrap();
    let mut channel = crypto::Channel::new(handshake).unwrap();
    for record in channel.encrypt(b"confirm").unwrap() {
        socket.send(Message::Binary(record.into())).await.unwrap();
    }
    let Message::Binary(reply) = socket.next().await.unwrap().unwrap() else {
        panic!("missing ready")
    };
    assert_eq!(
        channel.decrypt(&reply).unwrap().as_deref(),
        Some(b"ready".as_slice())
    );
    (socket, channel)
}

async fn wait_for_screenshot_wake(
    socket: &mut Socket,
    channel: &mut crypto::Channel,
    seconds: u64,
) {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => {
                    assert_eq!(
                        channel.decrypt(&bytes).unwrap().as_deref(),
                        Some(b"screenshot_job_available".as_slice())
                    );
                    break;
                }
                Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.unwrap(),
                other => panic!("Unexpected screenshot frame: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
}

fn screenshot_payload(mut body: Value) -> Value {
    body["target"] = json!([{"locale":"en-US","page":"home","device":"phone"}]);
    body
}

async fn send(app: &Router, method: &str, path: &str, token: &str, body: Value) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("x-forwarded-proto", "https")
                .header("x-screenshot-protocol", "3")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn send_legacy(
    database: &std::path::Path,
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
) -> Response {
    if path.ends_with("/claim") {
        return app
            .clone()
            .oneshot(
                Request::post(path)
                    .header("x-forwarded-proto", "https")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
    }
    let response = send(app, method, path, token, body).await;
    if method != "POST"
        || path != "/v1/screenshot-jobs"
        || response.status() != StatusCode::ACCEPTED
    {
        return response;
    }
    let mut job = value(response).await;
    let id = job["jobId"].as_str().unwrap().to_owned();
    rusqlite::Connection::open(database)
        .unwrap()
        .execute("UPDATE screenshot_jobs SET targets=NULL WHERE id=?1", [&id])
        .unwrap();
    job["jobId"] = json!(id);
    (
        StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(job),
    )
        .into_response()
}

async fn value(response: Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

async fn node(app: &Router, name: &str, kind: &str) -> (String, String) {
    let response = send(
        app,
        "POST",
        "/v1/connectors",
        ADMIN,
        json!({"name":name,"kind":kind}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = value(response).await;
    assert_eq!(body["connector"]["kind"], kind);
    (
        body["connector"]["connectorId"].as_str().unwrap().into(),
        body["installation"]["token"].as_str().unwrap().into(),
    )
}

async fn integration(app: &Router, name: &str, nodes: &[&str]) -> String {
    let response = send(
        app,
        "POST",
        "/v1/integrations",
        ADMIN,
        json!({"name":name,"connectorIds":nodes}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    value(response).await["token"].as_str().unwrap().into()
}

async fn bind_app(registry: &Registry, app: &Router, token: &str, node: &str) {
    let store = registry
        .list()
        .unwrap()
        .into_iter()
        .find(|n| n.kind == store_api::registry::ConnectorKind::Store)
        .unwrap_or_else(|| {
            registry
                .create(store_api::registry::ConnectorInput {
                    name: "Catalog fixture".into(),
                })
                .unwrap()
        });
    support::catalog(
        registry,
        &store.connector_id,
        store_protocol::Platform::Ios,
        &["com.example.app"],
    );
    let response = send(
        app,
        "PUT",
        "/v1/apps/ios/com.example.app/screenshot-connector",
        token,
        json!({"connectorId":node}),
    )
    .await;
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn screenshot_discovery_and_app_bindings_route_precisely_without_touching_store_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("routing.sqlite");
    let state = state_with_database(PathBuf::from("unused-releases"), database.to_str().unwrap());
    let app = store_api::router(state.clone());
    let (mac_a, token_a) = node(&app, "Mac A", "screenshot").await;
    let (mac_b, _) = node(&app, "Mac B", "screenshot").await;
    let (disabled, _) = node(&app, "Disabled Mac", "screenshot").await;
    let (store, _) = node(&app, "Store", "store").await;
    for platform in [
        store_protocol::Platform::Ios,
        store_protocol::Platform::Android,
    ] {
        support::catalog(&state.registry, &store, platform, &["com.example.App"]);
    }
    let token = integration(&app, "routing", &[]).await;
    state.registry.set_enabled(&disabled, false).unwrap();
    assert_eq!(
        send(
            &app,
            "GET",
            "/v1/screenshot-connectors",
            BUSINESS,
            Value::Null
        )
        .await
        .status(),
        403
    );
    let listed = value(
        send(
            &app,
            "GET",
            "/v1/screenshot-connectors",
            &token,
            Value::Null,
        )
        .await,
    )
    .await;
    let nodes = listed["connectors"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert!(nodes
        .iter()
        .all(|n| n["kind"] == "screenshot" && n["enabled"] == true));
    assert!(!listed.to_string().contains(&token_a));
    let ios = "/v1/apps/ios/com.example.App/screenshot-connector";
    let android = "/v1/apps/android/com.example.App/screenshot-connector";
    let payload = screenshot_payload(
        json!({"platform":"ios","bundleIdentifier":"com.example.App","prompt":"  完整截图要求\n  "}),
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/v1/screenshot-jobs",
            &token,
            screenshot_payload(payload.clone())
        )
        .await
        .status(),
        404
    );
    for (id, status) in [(&store, 422), (&disabled, 409)] {
        assert_eq!(
            send(&app, "PUT", ios, &token, json!({"connectorId":id}))
                .await
                .status(),
            status
        );
    }
    assert_eq!(
        send(&app, "PUT", ios, BUSINESS, json!({"connectorId":mac_a}))
            .await
            .status(),
        401
    );
    assert_eq!(
        send(&app, "PUT", ios, &token, json!({"connectorId":mac_a}))
            .await
            .status(),
        200
    );
    assert_eq!(
        send(&app, "PUT", android, &token, json!({"connectorId":mac_b}))
            .await
            .status(),
        200
    );
    // Compatibility initialization now belongs to this account platform. The
    // Android choice may differ from iOS, but cannot overwrite its own selection.
    assert_eq!(
        send(&app, "PUT", android, &token, json!({"connectorId":mac_a}))
            .await
            .status(),
        409
    );
    assert_eq!(
        send(
            &app,
            "PUT",
            "/v1/apps/ios/com.example.App/connector",
            ADMIN,
            json!({"connectorId":store})
        )
        .await
        .status(),
        200
    );
    let store_binding = value(
        send(
            &app,
            "GET",
            "/v1/apps/ios/com.example.App/connector",
            ADMIN,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(store_binding["connectorId"], store);
    assert_eq!(
        value(send(&app, "GET", ios, &token, Value::Null).await).await["connector"]["connectorId"],
        mac_a
    );
    assert_eq!(
        send(
            &app,
            "GET",
            "/v1/apps/ios/com.example.app/screenshot-connector",
            &token,
            Value::Null
        )
        .await
        .status(),
        404
    );
    let first = value(
        send(
            &app,
            "POST",
            "/v1/screenshot-jobs",
            &token,
            screenshot_payload(payload.clone()),
        )
        .await,
    )
    .await;
    assert_eq!(first["connectorId"], mac_a);
    assert_eq!(first["platform"], "ios");
    let mut other = screenshot_payload(payload.clone());
    other["platform"] = json!("android");
    assert_eq!(
        value(send(&app, "POST", "/v1/screenshot-jobs", &token, other).await).await["connectorId"],
        mac_b
    );
    assert_eq!(
        send(&app, "PUT", ios, &token, json!({"connectorId":mac_b}))
            .await
            .status(),
        409
    );
    let account = state
        .registry
        .resolve_account(store_protocol::Platform::Ios, "com.example.App")
        .unwrap();
    assert_eq!(
        send(
            &app,
            "PATCH",
            &format!("/v1/accounts/{}", account.id),
            ADMIN,
            json!({"screenshotConnectorId":mac_b})
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        value(
            send(
                &app,
                "POST",
                "/v1/screenshot-jobs",
                &token,
                screenshot_payload(payload.clone())
            )
            .await
        )
        .await["connectorId"],
        mac_b
    );
    let persisted =
        state_with_database(PathBuf::from("unused-releases"), database.to_str().unwrap());
    let persisted = store_api::router(persisted);
    assert_eq!(
        value(send(&persisted, "GET", ios, &token, Value::Null).await).await["connector"]
            ["connectorId"],
        mac_b
    );
    let claim = value(
        send(
            &app,
            "POST",
            &format!("/v1/connectors/{mac_a}/screenshot-jobs/claim"),
            &token_a,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(claim["jobId"], first["jobId"]);
    assert!(claim["prompt"]
        .as_str()
        .unwrap()
        .ends_with(payload["prompt"].as_str().unwrap()));
    assert_eq!(claim["prompt"], payload["prompt"]);
    assert_eq!(
        send(&app, "DELETE", ios, &token, Value::Null)
            .await
            .status(),
        410
    );
    let forwarding = format!(
        "/v1/accounts/{}/apps/ios/{}/forwarding",
        account.id,
        payload["bundleIdentifier"].as_str().unwrap()
    );
    assert_eq!(
        send(&app, "PUT", &forwarding, ADMIN, json!({"enabled":false}))
            .await
            .status(),
        204
    );
    assert_eq!(
        send(&app, "GET", ios, &token, Value::Null).await.status(),
        503
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/v1/screenshot-jobs",
            &token,
            screenshot_payload(payload.clone())
        )
        .await
        .status(),
        503
    );
    let prior = value(
        send(
            &app,
            "GET",
            &format!("/v1/screenshot-jobs/{}", first["jobId"].as_str().unwrap()),
            &token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(prior["connectorId"], mac_a);
    assert_eq!(
        send(&app, "PUT", &forwarding, ADMIN, json!({"enabled":true}))
            .await
            .status(),
        204
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/v1/screenshot-jobs",
            &token,
            json!({"connectorId":mac_a,"prompt":"legacy"})
        )
        .await
        .status(),
        422
    );
    assert_eq!(
        send(
            &app,
            "PATCH",
            &format!("/v1/accounts/{}", account.id),
            ADMIN,
            json!({"screenshotConnectorId":mac_a})
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        send(&app, "PUT", ios, ADMIN, json!({"connectorId":mac_a}))
            .await
            .status(),
        200
    );
    state.registry.set_enabled(&mac_a, false).unwrap();
    assert_eq!(
        send(&app, "POST", "/v1/screenshot-jobs", &token, payload)
            .await
            .status(),
        503
    );
}

#[tokio::test]
async fn old_screenshot_jobs_survive_schema_migration_with_their_original_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("old.sqlite");
    rusqlite::Connection::open(&database).unwrap().execute_batch("CREATE TABLE screenshot_jobs(id TEXT PRIMARY KEY,connector_id TEXT NOT NULL,integration_id TEXT NOT NULL,profile TEXT NOT NULL,prompt TEXT NOT NULL,status TEXT NOT NULL,created_at INTEGER NOT NULL,deadline INTEGER NOT NULL,lease TEXT,result TEXT,error TEXT);").unwrap();
    let state = state_with_database(PathBuf::from("unused-releases"), database.to_str().unwrap());
    let app = store_api::router(state);
    let (mac, mac_token) = node(&app, "Legacy Mac", "screenshot").await;
    let token = integration(&app, "legacy", &[]).await;
    let integrations = value(send(&app, "GET", "/v1/integrations", ADMIN, Value::Null).await).await;
    let id = "00000000-0000-4000-8000-000000000001";
    let now = store_protocol::upload::now().unwrap() as i64;
    rusqlite::Connection::open(&database).unwrap().execute("INSERT INTO screenshot_jobs(id,connector_id,integration_id,profile,prompt,status,created_at,deadline) VALUES(?1,?2,?3,'','old prompt','queued',?4,?5)",rusqlite::params![id,mac,integrations["integrations"][0]["id"].as_str().unwrap(),now,now+60]).unwrap();
    let claimed = value(
        send(
            &app,
            "POST",
            &format!("/v1/connectors/{mac}/screenshot-jobs/claim"),
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(claimed["prompt"], "old prompt");
    assert_eq!(claimed["platform"], Value::Null);
    assert_eq!(
        value(
            send(
                &app,
                "GET",
                &format!("/v1/screenshot-jobs/{id}"),
                &token,
                Value::Null
            )
            .await
        )
        .await["status"],
        "running"
    );
}

#[tokio::test]
async fn jobs_are_claimed_once_and_their_png_is_forwarded_once() {
    let (messages, mut received) = mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/upload", listener.local_addr().unwrap());
    let attempts = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new().route(
        "/upload",
        post(move |headers: HeaderMap, bytes: Bytes| {
            let messages = messages.clone();
            let attempts = attempts.clone();
            async move {
                messages.send((headers, bytes)).unwrap();
                if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                    (
                        StatusCode::OK,
                        Json(json!({"imageUrl":"https://cdn.example.invalid/screenshot.png","imageData":"never persisted"})),
                    )
                } else {
                    (StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null))
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let database = tempfile::tempdir().unwrap();
    let database_path = database.path().join("registry.sqlite3");
    let state = state_with_database(
        PathBuf::from("unused-releases"),
        database_path.to_str().unwrap(),
    );
    let app = store_api::router_with_screenshots(
        state.clone(),
        Some(ScreenshotUploader::new(&url, Some("upstream-only-test-token")).unwrap()),
    );
    let (mac, mac_token) = node(&app, "Screenshot Mac", "screenshot").await;
    let installation = value(
        send_legacy(
            &database_path,
            &app,
            "GET",
            &format!("/v1/connectors/{mac}/installation"),
            ADMIN,
            Value::Null,
        )
        .await,
    )
    .await;
    let message_key = installation["messageKey"].as_str().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let center_app = app.clone();
    let center = tokio::spawn(async move { axum::serve(listener, center_app).await.unwrap() });
    let (mut socket, mut channel) = screenshot_socket(addr, &mac, &mac_token, message_key).await;
    assert!(state.transport.connected(&mac));
    let (store, store_token) = node(&app, "Store Connector", "store").await;
    let client = integration(&app, "screenshots", &[&store]).await;
    bind_app(&state.registry, &app, &client, &mac).await;
    let peer = integration(&app, "same Mac, different integration", &[&mac]).await;
    let submit = "/v1/screenshot-jobs";
    let prompt = "  请打开设置并保留当前页面。\n  ";
    let payload = screenshot_payload(
        json!({"platform":"ios","bundleIdentifier":"com.example.app","profile":"ios-iphone","prompt":prompt}),
    );
    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "POST",
            submit,
            BUSINESS,
            screenshot_payload(payload.clone())
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "POST",
            submit,
            &client,
            json!({"connectorId":store,"profile":"ios-iphone","prompt":prompt})
        )
        .await
        .status(),
        422
    );
    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "PUT",
            "/v1/apps/ios/com.example.app/connector",
            ADMIN,
            json!({"connectorId":mac})
        )
        .await
        .status(),
        422
    );
    let store_list = value(
        send_legacy(
            &database_path,
            &app,
            "GET",
            "/v1/store-management/connectors",
            &client,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(store_list["connectors"].as_array().unwrap().len(), 1);
    let response = send_legacy(
        &database_path,
        &app,
        "POST",
        submit,
        &client,
        screenshot_payload(payload.clone()),
    )
    .await;
    assert_eq!(response.status(), 202);
    wait_for_screenshot_wake(&mut socket, &mut channel, 2).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let job = value(response).await;
    let id = job["jobId"].as_str().unwrap();
    let status = format!("{submit}/{id}");
    assert_eq!(
        send_legacy(&database_path, &app, "GET", &status, &peer, Value::Null)
            .await
            .status(),
        404
    );
    let prefix = format!("/v1/connectors/{mac}/screenshot-jobs");
    let claim = format!("{prefix}/claim");
    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &store_token,
            Value::Null
        )
        .await
        .status(),
        401
    );
    let claim_reply = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(claim_reply["jobId"], id);
    assert!(claim_reply["prompt"].as_str().unwrap().ends_with(prompt));
    assert!(claim_reply["prompt"]
        .as_str()
        .unwrap()
        .contains("com.example.app"));
    assert_eq!(claim_reply["platform"], "ios");
    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null
        )
        .await
        .status(),
        204
    );
    assert_eq!(
        value(send_legacy(&database_path, &app, "GET", &status, &client, Value::Null).await).await
            ["status"],
        "running"
    );

    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let upload = |job: &str, lease: &str| {
        app.clone().oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("{prefix}/{job}/image"))
                .header("x-forwarded-proto", "https")
                .header(header::AUTHORIZATION, format!("Bearer {mac_token}"))
                .header(header::CONTENT_TYPE, "image/png")
                .header("x-screenshot-lease", lease)
                .body(Body::from(png.clone()))
                .unwrap(),
        )
    };
    assert_eq!(
        upload(id, "99999999-9999-4999-8999-999999999999")
            .await
            .unwrap()
            .status(),
        409
    );
    let lease = claim_reply["lease"].as_str().unwrap();
    assert_eq!(upload(id, lease).await.unwrap().status(), 204);
    assert_eq!(upload(id, lease).await.unwrap().status(), 409);
    let (headers, body) = received.try_recv().unwrap();
    assert!(received.try_recv().is_err());
    assert_eq!(
        headers[header::AUTHORIZATION],
        "Bearer upstream-only-test-token"
    );
    assert_eq!(headers["idempotency-key"], id);
    assert!(headers[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("multipart/form-data;"));
    assert!(body.windows(png.len()).any(|window| window == png));
    let status =
        value(send_legacy(&database_path, &app, "GET", &status, &client, Value::Null).await).await;
    assert_eq!(status["status"], "succeeded");
    assert_eq!(
        status["result"]["imageUrl"],
        "https://cdn.example.invalid/screenshot.png"
    );
    assert!(status.get("prompt").is_none() && status.get("lease").is_none());
    assert!(status["result"].get("imageData").is_none());

    socket.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.transport.connected(&mac) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let failed_job = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            submit,
            &client,
            screenshot_payload(payload.clone()),
        )
        .await,
    )
    .await;
    let (mut socket, mut channel) = screenshot_socket(addr, &mac, &mac_token, message_key).await;
    wait_for_screenshot_wake(&mut socket, &mut channel, 2).await;
    let failed_id = failed_job["jobId"].as_str().unwrap();
    let claimed = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(
        upload(failed_id, claimed["lease"].as_str().unwrap())
            .await
            .unwrap()
            .status(),
        502
    );
    let failed_status = format!("{submit}/{failed_id}");
    let failed = value(
        send_legacy(
            &database_path,
            &app,
            "GET",
            &failed_status,
            &client,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["errorCode"], "upstream_rejected");

    let abandoned = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            submit,
            &client,
            screenshot_payload(payload.clone()),
        )
        .await,
    )
    .await;
    wait_for_screenshot_wake(&mut socket, &mut channel, 2).await;
    let claimed = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(claimed["jobId"], abandoned["jobId"]);
    let next = send_legacy(
        &database_path,
        &app,
        "POST",
        submit,
        &client,
        screenshot_payload(
            json!({"platform":"ios","bundleIdentifier":"com.example.app","prompt":prompt}),
        ),
    )
    .await;
    assert_eq!(next.status(), 202);
    let next = value(next).await;
    let next_status = format!("{submit}/{}", next["jobId"].as_str().unwrap());
    let pending = value(
        send_legacy(
            &database_path,
            &app,
            "GET",
            &next_status,
            &client,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(pending.get("profile"), Some(&Value::Null));
    wait_for_screenshot_wake(&mut socket, &mut channel, 2).await;
    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null
        )
        .await
        .status(),
        204
    );
    rusqlite::Connection::open(&database_path)
        .unwrap()
        .execute(
            "UPDATE screenshot_jobs SET deadline=0 WHERE id=?1",
            [abandoned["jobId"].as_str().unwrap()],
        )
        .unwrap();
    wait_for_screenshot_wake(&mut socket, &mut channel, 12).await;
    let claimed = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(claimed["jobId"], next["jobId"]);
    assert_eq!(claimed.get("profile"), Some(&Value::Null));
    assert!(claimed["prompt"].as_str().unwrap().ends_with(prompt));

    assert_eq!(
        send_legacy(
            &database_path,
            &app,
            "GET",
            "/v1/screenshot-artifacts",
            ADMIN,
            Value::Null
        )
        .await
        .status(),
        404
    );
    server.abort();
    let _ = server.await;
    center.abort();
    let _ = center.await;
}

#[tokio::test]
async fn installer_is_an_https_admin_only_mac_package_for_the_selected_node() {
    let releases = tempfile::tempdir().unwrap();
    let mac_release = releases.path().join("darwin-arm64");
    std::fs::create_dir(&mac_release).unwrap();
    let executable = mac_release.join("screenshot-connector");
    let app = store_api::router(state_with_releases(releases.path().into()));
    let (mac, token) = node(&app, "Mac", "screenshot").await;
    let (store, _) = node(&app, "Store", "store").await;
    let client = integration(&app, "external", &[&mac]).await;
    let url = format!("/v1/connectors/{mac}/screenshot-installer");
    for non_admin in ["", &token, &client] {
        assert_eq!(
            send(&app, "GET", &url, non_admin, Value::Null)
                .await
                .status(),
            401
        );
    }
    assert_eq!(
        send(
            &app,
            "GET",
            &format!("/v1/connectors/{store}/screenshot-installer"),
            ADMIN,
            Value::Null
        )
        .await
        .status(),
        422
    );
    let plain = app
        .clone()
        .oneshot(
            Request::get(&url)
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN}"))
                .header("x-forwarded-proto", "http")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(plain.status(), 403);
    for unsupported in [
        b"\xcf\xfa\xed\xfe\x07\0\0\x01".as_slice(),
        b"\xca\xfe\xba\xbe".as_slice(),
    ] {
        std::fs::write(&executable, unsupported).unwrap();
        assert_eq!(
            send(&app, "GET", &url, ADMIN, Value::Null).await.status(),
            503
        );
    }
    std::fs::write(&executable, b"\xcf\xfa\xed\xfe\x0c\0\0\x01fixture").unwrap();
    let response = send(&app, "GET", &url, ADMIN, Value::Null).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/zip");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    assert_eq!(zip.len(), 7);
    {
        let file = zip.by_name("update-trust.json").unwrap();
        assert_eq!(file.unix_mode().unwrap() & 0o777, 0o600);
        let trust: store_update::Trust = serde_json::from_reader(file).unwrap();
        assert_eq!(trust.node_id, mac);
        assert_eq!(trust.target, "darwin-arm64");
        assert_eq!(trust.server_url, "https://center.example.invalid/store-api");
        assert!(store_update::valid_public_key(&trust.public_key));
    }
    {
        let config = zip.by_name("connector.json").unwrap();
        assert_eq!(config.unix_mode().unwrap() & 0o777, 0o600);
        let config: Value = serde_json::from_reader(config).unwrap();
        assert_eq!(config["kind"], "screenshot");
        assert_eq!(config["connectorId"], mac);
        assert_eq!(config["token"], token);
        assert_eq!(config["messageKey"].as_str().unwrap().len(), 64);
        assert_eq!(
            config["serverUrl"],
            "https://center.example.invalid/store-api"
        );
        assert!(config.get("profiles").is_none() && config.get("projectRoots").is_none());
        assert!(config.get("codexPermissionProfile").is_none());
        assert!(config.get("codexPath").is_none() && config.get("codexHome").is_none());
    }
    for name in [
        "run.sh",
        "install.sh",
        "screenshot-connector",
        "README.md",
        "testflying-prod-ca.crt",
    ] {
        assert!(zip.by_name(name).is_ok(), "{name}");
    }
    assert_eq!(
        zip.by_name("run.sh").unwrap().unix_mode().unwrap() & 0o777,
        0o700
    );
}

#[tokio::test]
async fn jobs_run_without_a_destination_and_only_image_delivery_fails() {
    let database = tempfile::tempdir().unwrap();
    let database_path = database.path().join("registry.sqlite3");
    let state = state_with_database(
        PathBuf::from("unused-releases"),
        database_path.to_str().unwrap(),
    );
    let app = store_api::router(state.clone());
    let (mac, mac_token) = node(&app, "Mac", "screenshot").await;
    let token = integration(&app, "external", &[&mac]).await;
    bind_app(&state.registry, &app, &token, &mac).await;
    let payload = screenshot_payload(
        json!({"platform":"ios","bundleIdentifier":"com.example.app","prompt":"Open settings"}),
    );
    let submit = "/v1/screenshot-jobs";
    let response = app
        .clone()
        .oneshot(
            Request::post(submit)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-proto", "http")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(ScreenshotUploader::new("http://external.example.invalid/upload", None).is_err());

    let response = send_legacy(
        &database_path,
        &app,
        "POST",
        submit,
        &token,
        screenshot_payload(payload.clone()),
    )
    .await;
    assert_eq!(response.status(), 202);
    let job = value(response).await;
    let id = job["jobId"].as_str().unwrap();
    let prefix = format!("/v1/connectors/{mac}/screenshot-jobs");
    let claim = format!("{prefix}/claim");
    let response = send_legacy(
        &database_path,
        &app,
        "POST",
        &claim,
        &mac_token,
        Value::Null,
    )
    .await;
    assert_eq!(response.status(), 200);
    let claimed = value(response).await;
    assert_eq!(claimed["jobId"], id);
    assert!(claimed["prompt"]
        .as_str()
        .unwrap()
        .ends_with("Open settings"));
    let job_status = format!("{submit}/{id}");
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let upload = |lease: &str| {
        app.clone().oneshot(
            Request::put(format!("{prefix}/{id}/image"))
                .header("x-forwarded-proto", "https")
                .header(header::AUTHORIZATION, format!("Bearer {mac_token}"))
                .header(header::CONTENT_TYPE, "image/png")
                .header("x-screenshot-lease", lease)
                .body(Body::from(png.clone()))
                .unwrap(),
        )
    };
    assert_eq!(
        upload("99999999-9999-4999-8999-999999999999")
            .await
            .unwrap()
            .status(),
        409
    );
    let running = value(
        send_legacy(
            &database_path,
            &app,
            "GET",
            &job_status,
            &token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(running["status"], "running");
    let lease = claimed["lease"].as_str().unwrap();
    let response = upload(lease).await.unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(
        value(response).await["error"]["code"],
        "screenshot_upload_unconfigured"
    );
    assert_eq!(upload(lease).await.unwrap().status(), 409);
    let failed = value(
        send_legacy(
            &database_path,
            &app,
            "GET",
            &job_status,
            &token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["errorCode"], "screenshot_upload_unconfigured");
    let next = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            submit,
            &token,
            screenshot_payload(payload),
        )
        .await,
    )
    .await;
    let claimed = value(
        send_legacy(
            &database_path,
            &app,
            "POST",
            &claim,
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(claimed["jobId"], next["jobId"]);
}

async fn screenshot_json(
    app: &Router,
    path: &str,
    token: &str,
    lease: &str,
    body: Value,
) -> Response {
    app.clone()
        .oneshot(
            Request::post(path)
                .header("x-forwarded-proto", "https")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-screenshot-lease", lease)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn duo_public_input_selects_screens_and_other_devices_ignore_screen() {
    for (device, screen, expected) in [
        ("foldable", None, vec!["inner", "outer"]),
        ("foldable", Some("inner"), vec!["inner"]),
        ("foldable", Some("outer"), vec!["outer"]),
        ("phone", Some("anything"), vec![]),
        ("tablet", Some("inner"), vec![]),
    ] {
        let state = state();
        let app = store_api::router(state.clone());
        let (mac, worker) = node(&app, "Duo fixture", "screenshot").await;
        let client = integration(&app, "Duo client", &[]).await;
        bind_app(&state.registry, &app, &client, &mac).await;
        let mut target = json!({"locale":"en","page":"home","device":device});
        if let Some(screen) = screen {
            target["screen"] = json!(screen);
        }
        let payload = json!({"platform":"ios","bundleIdentifier":"com.example.app","prompt":"Capture home","target":[target]});
        let response = send(&app, "POST", "/v1/screenshot-jobs", &client, payload).await;
        assert_eq!(response.status(), 202);
        let job = value(response).await;
        let id = job["jobId"].as_str().unwrap();
        let status = value(
            send(
                &app,
                "GET",
                &format!("/v1/screenshot-jobs/{id}"),
                &client,
                Value::Null,
            )
            .await,
        )
        .await;
        let screens: Vec<_> = status["target"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["screen"].as_str())
            .collect();
        assert_eq!(screens, expected);
        let claim = value(
            app.clone()
                .oneshot(
                    Request::post(format!("/v1/connectors/{mac}/screenshot-jobs/claim"))
                        .header("x-forwarded-proto", "https")
                        .header("x-screenshot-protocol", "3")
                        .header("x-screenshot-timing-protocol", "1")
                        .header(header::AUTHORIZATION, format!("Bearer {worker}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let node_targets: Vec<store_protocol::screenshot::ScreenshotTarget> =
            serde_json::from_value(claim["target"].clone()).unwrap();
        assert_eq!(node_targets.len(), expected.len().max(1));
        assert_eq!(
            claim["executionTimeoutSeconds"],
            (30 + 15 * node_targets.len()) * 60
        );
        if device != "foldable" {
            assert_eq!(claim["prompt"], "Capture home");
        }
    }
}

#[tokio::test]
async fn structured_submission_generates_one_scoped_uuid_and_rejects_caller_ids() {
    let state = state();
    let app = store_api::router(state.clone());
    let (mac, worker) = node(&app, "V2 fixture", "screenshot").await;
    let client = integration(&app, "V2 primary", &[]).await;
    let peer = integration(&app, "V2 peer", &[]).await;
    bind_app(&state.registry, &app, &client, &mac).await;
    let payload = json!({"platform":"ios","bundleIdentifier":"com.example.app","prompt":"  exact\n","target":[{"locale":"en-US","page":"home","device":"phone"}]});
    let submit = "/v1/screenshot-jobs";
    assert_eq!(
        send(&app, "GET", submit, &client, Value::Null)
            .await
            .status(),
        405
    );
    assert_eq!(
        send(&app, "GET", "/v1/screenshot-jobs/", &client, Value::Null)
            .await
            .status(),
        404
    );
    assert_eq!(
        send(
            &app,
            "GET",
            "/v1/screenshot-jobs/not-a-uuid",
            &client,
            Value::Null
        )
        .await
        .status(),
        404
    );
    for missing in ["platform", "bundleIdentifier", "prompt", "target"] {
        let mut bad = payload.clone();
        bad.as_object_mut().unwrap().remove(missing);
        assert_eq!(send(&app, "POST", submit, &client, bad).await.status(), 422);
    }
    let response = send(&app, "POST", submit, &client, payload.clone()).await;
    assert_eq!(response.status(), 202);
    let job = value(response).await;
    let id = job["jobId"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(id).is_ok());
    assert!(job.get("taskId").is_none());
    let repeated_response = send(&app, "POST", submit, &client, payload.clone()).await;
    assert_eq!(repeated_response.status(), 202);
    let repeated = value(repeated_response).await;
    assert!(uuid::Uuid::parse_str(repeated["jobId"].as_str().unwrap()).is_ok());
    assert!(repeated.get("taskId").is_none());
    assert_ne!(repeated["jobId"], job["jobId"]);
    let status_path = format!("{submit}/{id}");
    assert_eq!(
        send(&app, "GET", &status_path, &peer, Value::Null)
            .await
            .status(),
        404
    );
    let status = value(send(&app, "GET", &status_path, &client, Value::Null).await).await;
    assert_eq!(status["jobId"], job["jobId"]);
    assert!(status.get("taskId").is_none());
    for target in [
        json!([]),
        json!([{"locale":"en-US","page":"home","device":"desktop"}]),
        json!([{"locale":"en-US","page":"home","device":"phone","theme":"auto"}]),
        json!([{"locale":"en-US","page":"home","device":"phone","theme":"light"}]),
        json!([{"locale":"en-US","page":"home","device":"phone","theme":null}]),
        json!([{"locale":"en-US","page":"home","device":"phone"},{"locale":"zh-CN","page":"settings","device":"tablet"}]),
    ] {
        let mut bad = payload.clone();
        bad["target"] = target;
        assert_eq!(send(&app, "POST", submit, &client, bad).await.status(), 422);
    }
    for field in ["jobId", "taskId", "clientRequestId", "callback"] {
        let mut bad = payload.clone();
        bad[field] = json!("unexpected");
        assert_eq!(send(&app, "POST", submit, &client, bad).await.status(), 422);
    }
    let path = format!("/v1/connectors/{mac}/screenshot-jobs/claim");
    let response = app
        .clone()
        .oneshot(
            Request::post(&path)
                .header("x-forwarded-proto", "https")
                .header(header::AUTHORIZATION, format!("Bearer {worker}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    let previous_protocol = app
        .clone()
        .oneshot(
            Request::post(&path)
                .header("x-forwarded-proto", "https")
                .header("x-screenshot-protocol", "2")
                .header(header::AUTHORIZATION, format!("Bearer {worker}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(previous_protocol.status(), 409);
    assert_eq!(
        value(previous_protocol).await["error"]["code"],
        "screenshot_connector_upgrade_required"
    );
    let queued = value(send(&app, "GET", &status_path, &client, Value::Null).await).await;
    assert_eq!(queued["status"], "queued");
    let claim = value(
        app.clone()
            .oneshot(
                Request::post(&path)
                    .header("x-forwarded-proto", "https")
                    .header("x-screenshot-protocol", "3")
                    .header("x-screenshot-timing-protocol", "1")
                    .header("x-screenshot-review-protocol", "1")
                    .header("x-screenshot-failure-protocol", "1")
                    .header(header::AUTHORIZATION, format!("Bearer {worker}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(claim["jobId"], job["jobId"]);
    assert!(claim.get("taskId").is_none());
    assert_eq!(claim["prompt"], payload["prompt"]);
    assert_eq!(claim["reviewBeforeCompletion"], true);
    assert_eq!(claim["failureDetailsSupported"], true);
    let base = format!("/v1/connectors/{mac}/screenshot-jobs/{id}");
    for (suffix, body) in [
        ("finish", json!({})),
        (
            "discard",
            json!({"targetIndex":0,"objectKey":"materials/missing.png"}),
        ),
    ] {
        assert_eq!(
            send(
                &app,
                "POST",
                &format!("{base}/{suffix}"),
                &client,
                body.clone()
            )
            .await
            .status(),
            401
        );
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("{base}/{suffix}"))
                    .header("x-forwarded-proto", "https")
                    .header(header::AUTHORIZATION, format!("Bearer {worker}"))
                    .header("x-screenshot-lease", claim["lease"].as_str().unwrap())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 409);
        let code = if suffix == "finish" {
            "screenshot_targets_incomplete"
        } else {
            "screenshot_discard_unavailable"
        };
        assert_eq!(value(response).await["error"]["code"], code);
    }
    assert_eq!(claim["target"], payload["target"]);
    assert_eq!(
        claim["executionTimeoutSeconds"],
        30 * 60 + payload["target"].as_array().unwrap().len() * 15 * 60
    );
    let path = format!("{base}/failure");
    let failure = json!({"code":"codex_reported_failure","details":{"reason":"Missing runtime","requiresFinalization":true}});
    assert_eq!(
        send(&app, "POST", &path, &client, failure.clone())
            .await
            .status(),
        401
    );
    for (body, expected) in [
        (
            json!({"code":"codex_reported_failure","details":{"reason":"x".repeat(2001)}}),
            422,
        ),
        (
            json!({"code":"codex_reported_failure","details":{"prompt":"secret"}}),
            422,
        ),
        (failure, 204),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post(&path)
                    .header("x-forwarded-proto", "https")
                    .header(header::AUTHORIZATION, format!("Bearer {worker}"))
                    .header("x-screenshot-lease", claim["lease"].as_str().unwrap())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
    }
    let failed = value(send(&app, "GET", &status_path, &client, Value::Null).await).await;
    assert_eq!(failed["errorCode"], "codex_reported_failure");
    assert!(failed["error"]
        .as_str()
        .unwrap()
        .contains("Missing runtime"));
}

#[tokio::test]
async fn direct_oss_ticket_is_bound_to_worker_file_lease_and_verified_before_idempotent_completion()
{
    use axum::{response::IntoResponse, routing::put};
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;
    let object = Arc::new(Mutex::new(None::<(HeaderMap, Vec<u8>)>));
    let puts = Arc::new(AtomicUsize::new(0));
    let heads = Arc::new(AtomicUsize::new(0));
    let stored = object.clone();
    let uploads = puts.clone();
    let handler = put(move |headers: HeaderMap, body: Bytes| {
        let stored = stored.clone();
        let uploads = uploads.clone();
        async move {
            assert!(headers.get(header::AUTHORIZATION).is_none());
            assert_eq!(headers["x-oss-forbid-overwrite"], "true");
            uploads.fetch_add(1, Ordering::SeqCst);
            *stored.lock().unwrap() = Some((headers, body.to_vec()));
            StatusCode::OK
        }
    });
    let stored = object.clone();
    let checks = heads.clone();
    let mock = Router::new().route(
        "/{*key}",
        handler.head(move |headers: HeaderMap| {
            let stored = stored.clone();
            let checks = checks.clone();
            async move {
                assert!(headers.get(header::AUTHORIZATION).is_none());
                checks.fetch_add(1, Ordering::SeqCst);
                let stored = stored.lock().unwrap();
                let Some((headers, body)) = stored.as_ref() else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let mut reply = StatusCode::OK.into_response();
                for name in [
                    "content-type",
                    "content-md5",
                    "x-oss-meta-sha256",
                    "x-oss-meta-md5",
                ] {
                    reply.headers_mut().insert(
                        header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                        headers[name].clone(),
                    );
                }
                reply.headers_mut().insert(
                    header::CONTENT_LENGTH,
                    body.len().to_string().parse().unwrap(),
                );
                reply
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let state = state();
    let app = store_api::router(state.clone());
    let configured=send(&app,"PUT","/v1/screenshot-settings",ADMIN,json!({"oss":{"enabled":true,"region":"cn-hangzhou","bucket":"fixture-bucket","endpoint":endpoint,"prefix":"screenshots","accessKeyId":"fixture-access-id","accessKeySecret":"fixture-access-secret","publicBaseUrl":"https://cdn.fixture.example"}})).await;
    assert_eq!(configured.status(), 200);
    let view = value(configured).await;
    assert_eq!(view["oss"]["accessKeySecretConfigured"], true);
    assert!(!view.to_string().contains("fixture-access-secret"));
    let (mac, mac_token) = node(&app, "Direct OSS Mac", "screenshot").await;
    let (other, other_token) = node(&app, "Other Mac", "screenshot").await;
    let client = integration(&app, "direct screenshots", &[&mac]).await;
    bind_app(&state.registry, &app, &client, &mac).await;
    let job=value(send(&app,"POST","/v1/screenshot-jobs",&client,screenshot_payload(json!({"platform":"ios","bundleIdentifier":"com.example.app","prompt":"Capture fixture"}))).await).await;
    let claimed = value(
        send(
            &app,
            "POST",
            &format!("/v1/connectors/{mac}/screenshot-jobs/claim"),
            &mac_token,
            Value::Null,
        )
        .await,
    )
    .await;
    let public_job = job["jobId"].as_str().unwrap();
    let job = job["jobId"].as_str().unwrap();
    let lease = claimed["lease"].as_str().unwrap();
    let prefix = format!("/v1/connectors/{mac}/screenshot-jobs/{job}");
    let prepare = format!("{prefix}/upload-ticket");
    let complete = format!("{prefix}/complete");
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let sha256 = hex::encode(Sha256::digest(&png));
    let md5 = "00000000000000000000000000000000";
    let metadata = json!({"targetIndex":0,"sizeBytes":png.len(),"sha256":sha256,"md5":md5});
    assert_eq!(
        screenshot_json(&app, &prepare, "wrong", lease, metadata.clone())
            .await
            .status(),
        401
    );
    assert_eq!(
        screenshot_json(
            &app,
            &prepare,
            &mac_token,
            "99999999-9999-4999-8999-999999999999",
            metadata.clone()
        )
        .await
        .status(),
        409
    );
    assert_eq!(
        screenshot_json(
            &app,
            &format!("/v1/connectors/{other}/screenshot-jobs/{job}/upload-ticket"),
            &other_token,
            lease,
            metadata.clone()
        )
        .await
        .status(),
        409
    );
    let prepared = screenshot_json(&app, &prepare, &mac_token, lease, metadata.clone()).await;
    assert_eq!(prepared.status(), 200);
    let ticket = value(prepared).await;
    let key = ticket["objectKey"].as_str().unwrap();
    assert!(!key.contains(job));
    let (shard, filename) = key
        .strip_prefix("screenshots/materials/")
        .unwrap()
        .split_once('/')
        .unwrap();
    let image_id = filename.strip_suffix(".png").unwrap();
    assert_eq!(image_id.len(), 32);
    assert!(image_id
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(shard, &image_id[..2]);
    assert!(ticket["uploadUrl"]
        .as_str()
        .unwrap()
        .contains("x-oss-signature="));
    let repeated =
        value(screenshot_json(&app, &prepare, &mac_token, lease, metadata.clone()).await).await;
    assert_eq!(ticket["objectKey"], repeated["objectKey"]);
    let mut changed = metadata.clone();
    changed["md5"] = json!("11111111111111111111111111111111");
    assert_eq!(
        screenshot_json(&app, &prepare, &mac_token, lease, changed)
            .await
            .status(),
        409
    );
    assert_eq!(
        screenshot_json(
            &app,
            &complete,
            &mac_token,
            lease,
            json!({"imageUrl":"https://attacker.example"})
        )
        .await
        .status(),
        422
    );
    let absent =
        screenshot_json(&app, &complete, &mac_token, lease, json!({"targetIndex":0})).await;
    assert_eq!(absent.status(), 409);
    assert_eq!(
        value(absent).await["error"]["code"],
        "screenshot_object_missing"
    );
    // This client is independent of the center's authentication and sends only raw PNG.
    let direct = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let mut upload = direct.put(ticket["uploadUrl"].as_str().unwrap());
    for (name, value) in ticket["headers"].as_object().unwrap() {
        upload = upload.header(name.as_str(), value.as_str().unwrap());
    }
    assert_eq!(upload.body(png.clone()).send().await.unwrap().status(), 200);
    assert_eq!(object.lock().unwrap().as_ref().unwrap().1, png);
    // Notification-only saves do not invalidate the existing OSS ticket.
    assert_eq!(send(&app,"PUT","/v1/screenshot-settings",ADMIN,json!({"notification":{"url":"https://notify.fixture.example","token":"fixture-notification-secret"}})).await.status(),200);
    {
        let mut stored = object.lock().unwrap();
        stored
            .as_mut()
            .unwrap()
            .0
            .insert("x-oss-meta-sha256", "mismatch".parse().unwrap());
    }
    assert_eq!(
        screenshot_json(&app, &complete, &mac_token, lease, json!({"targetIndex":0}))
            .await
            .status(),
        422
    );
    object
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .0
        .insert("x-oss-meta-sha256", sha256.parse().unwrap());
    let delivered =
        screenshot_json(&app, &complete, &mac_token, lease, json!({"targetIndex":0})).await;
    assert_eq!(delivered.status(), 200);
    let delivered = value(delivered).await;
    assert_eq!(delivered["delivered"], true);
    assert_eq!(delivered["result"]["notificationStatus"], "pending");
    assert_eq!(delivered["result"]["images"][0]["sha256"], sha256);
    let image = &delivered["result"]["images"][0];
    assert_eq!(
        image["imageUrl"],
        format!("https://cdn.fixture.example/{key}")
    );
    assert!(image.get("imageUrlExpiresAt").is_none());
    assert!(!image["imageUrl"].as_str().unwrap().contains(job));
    let checks = heads.load(Ordering::SeqCst);
    let repeated =
        value(screenshot_json(&app, &complete, &mac_token, lease, json!({"targetIndex":0})).await)
            .await;
    assert_eq!(repeated, delivered);
    assert_eq!(heads.load(Ordering::SeqCst), checks);
    assert_eq!(puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        screenshot_json(
            &app,
            &complete,
            &mac_token,
            "99999999-9999-4999-8999-999999999999",
            json!({"targetIndex":0})
        )
        .await
        .status(),
        409
    );
    let status = value(
        send(
            &app,
            "GET",
            &format!("/v1/screenshot-jobs/{public_job}"),
            &client,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(status["status"], "succeeded");
    assert_eq!(status["result"]["images"], delivered["result"]["images"]);
    assert_eq!(status["result"]["notificationStatus"], "pending");
    assert!(status["result"]["notificationError"].is_null());
    assert!(status["result"]["notificationResults"].is_null());
    assert!(!status.to_string().contains("fixture-access-secret"));
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn unconfigured_oss_fails_at_upload_ticket_after_job_claim() {
    let state = state();
    let app = store_api::router(state.clone());
    let (mac, token) = node(&app, "Unconfigured OSS Mac", "screenshot").await;
    let client = integration(&app, "unconfigured direct screenshots", &[&mac]).await;
    bind_app(&state.registry, &app, &client, &mac).await;
    let queued=send(&app,"POST","/v1/screenshot-jobs",&client,screenshot_payload(json!({"platform":"ios","bundleIdentifier":"com.example.app","prompt":"Capture before checking storage"}))).await;
    assert_eq!(queued.status(), 202);
    let job = value(queued).await;
    let claimed = value(
        send(
            &app,
            "POST",
            &format!("/v1/connectors/{mac}/screenshot-jobs/claim"),
            &token,
            Value::Null,
        )
        .await,
    )
    .await;
    let reply = screenshot_json(
        &app,
        &format!(
            "/v1/connectors/{mac}/screenshot-jobs/{}/upload-ticket",
            job["jobId"].as_str().unwrap()
        ),
        &token,
        claimed["lease"].as_str().unwrap(),
        json!({"targetIndex":0,"sizeBytes":64,"sha256":"a".repeat(64),"md5":"b".repeat(32)}),
    )
    .await;
    assert_eq!(reply.status(), 503);
    assert_eq!(
        value(reply).await["error"]["code"],
        "screenshot_oss_not_configured"
    );
    let status = value(
        send(
            &app,
            "GET",
            &format!("/v1/screenshot-jobs/{}", job["jobId"].as_str().unwrap()),
            &client,
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(status["status"], "failed");
    assert_eq!(status["errorCode"], "screenshot_oss_not_configured");
}
