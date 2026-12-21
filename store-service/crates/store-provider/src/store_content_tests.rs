use super::*;
use axum::routing::{get, post};
use axum::{Json, Router};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn store_content_reads_and_replies_use_scoped_vendor_routes() {
    let submitted = Arc::new(AtomicUsize::new(0));
    let apple_submitted = submitted.clone();
    let mock = Router::new()
        .route("/v1/apps", get(|| async {
            Json(json!({"data":[{"id":"123","attributes":{"bundleId":"example.fixture"}}]}))
        }))
        .route("/v1/apps/123/appCustomProductPages", get(|| async {
            Json(json!({"data":[{"id":"page","attributes":{"name":"Page","visible":true},
                "relationships":{"appCustomProductPageVersions":{"data":[{"id":"version"}]}}}],
                "included":[{"type":"appCustomProductPageVersions","id":"version","attributes":{"state":"APPROVED"}}],
                "links":{"next":"?cursor=next%2Bpage"}}))
        }))
        .route("/v1/apps/123/appEvents", get(|| async {
            Json(json!({"data":[{"id":"event","attributes":{"eventState":"APPROVED","territorySchedules":[
                {"territories":["USA"],"publishStart":"2026-10-01T00:00:00Z","eventStart":"2026-10-02T00:00:00Z","eventEnd":"2026-10-03T00:00:00Z"}
            ]}}]}))
        }))
        .route("/v1/apps/123/relationships/customerReviews", get(|| async {
            Json(json!({"data":[{"type":"customerReviews","id":"owned"}]}))
        }))
        .route("/v1/customerReviewResponses", post(move |Json(body): Json<Value>| {
            let count = apple_submitted.clone();
            async move {
                assert_eq!(body["data"]["relationships"]["review"]["data"]["id"], "owned");
                assert_eq!(body["data"]["attributes"]["responseBody"], "fixture reply");
                count.fetch_add(1, Ordering::Relaxed);
                Json(json!({"data":{"id":"reply-id","attributes":{"responseBody":"fixture reply","state":"PENDING_PUBLISH"}}}))
            }
        }))
        .route("/androidpublisher/v3/applications/{app}/reviews/owned:reply", post(|axum::extract::Path(app): axum::extract::Path<String>, Json(body): Json<Value>| async move {
            assert_eq!(app, "example.fixture");
            assert_eq!(body, json!({"replyText":"fixture reply"}));
            Json(json!({"result":{"replyText":"fixture reply","lastEdited":{"seconds":"1","nanos":0}}}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let gateway = Gateway::new(ProviderConfig {
        mode: "live".into(),
        apple_base_url: base.clone(),
        google_base_url: base,
        ..ProviderConfig::default()
    })
    .unwrap();
    *gateway.inner.apple_token.lock().await = Some(("fixture".into(), u64::MAX));
    *gateway.inner.google_token.lock().await = Some(("fixture".into(), u64::MAX));
    let run = |platform, operation, payload| {
        let gateway = &gateway;
        async move {
            gateway
                .execute(&StoreRequest {
                    request_id: "fixture".into(),
                    platform,
                    bundle_identifier: "example.fixture".into(),
                    operation,
                    payload,
                })
                .await
        }
    };
    let pages = run(Platform::Ios, Operation::CustomProductPages, json!({}))
        .await
        .unwrap();
    assert_eq!(
        pages["customProductPages"][0]["versions"][0]["state"],
        "APPROVED"
    );
    assert_eq!(pages["nextPageToken"], "next+page");
    let events = run(Platform::Ios, Operation::InAppEvents, json!({}))
        .await
        .unwrap();
    assert_eq!(
        events["events"][0]["territorySchedules"][0]["territories"][0],
        "USA"
    );
    let unrelated = run(
        Platform::Ios,
        Operation::ReplyToStoreReview,
        json!({"reviewId":"unrelated","replyText":"fixture reply"}),
    )
    .await
    .unwrap_err();
    assert_eq!(unrelated.code, "store_review_not_found");
    assert_eq!(submitted.load(Ordering::Relaxed), 0);
    for platform in [Platform::Ios, Platform::Android] {
        let reply = run(
            platform,
            Operation::ReplyToStoreReview,
            json!({"reviewId":"owned","replyText":"fixture reply"}),
        )
        .await
        .unwrap();
        assert_eq!(reply["reply"]["text"], "fixture reply");
    }
    assert_eq!(submitted.load(Ordering::Relaxed), 1);
    server.abort();
    let _ = server.await;
}
