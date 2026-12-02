use super::*;

pub(super) fn require_node(
    node: &Connector,
    platform: Platform,
) -> std::result::Result<(), StoreError> {
    if platform != Platform::Android {
        return Err(StoreError::new(
            422,
            "invalid_store_payload",
            "Binary uploads require Android",
        ));
    }
    if node
        .connector_version
        .as_deref()
        .and_then(store_protocol::release::ConnectorVersion::parse)
        .is_none_or(|v| v < store_protocol::release::ConnectorVersion::parse("0.2.12").unwrap())
    {
        return Err(StoreError::new(
            409,
            "binary_upload_upgrade_required",
            "Upgrade this Store Connector to 0.2.12 or later for package uploads",
        ));
    }
    Ok(())
}

pub(super) async fn start(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    owner: Option<Extension<registry::Integration>>,
    Path((platform, identifier)): Path<(Platform, String)>,
    Json(input): Json<store_provider::binary::BinaryInput>,
) -> Result<Response> {
    input.validate()?;
    if platform != Platform::Android {
        return Err(StoreError::new(
            422,
            "invalid_store_payload",
            "Binary uploads require Android",
        )
        .into());
    }
    state.registry.require_forwarding(platform)?;
    let node = state.registry.resolve(platform, &identifier)?;
    require_node(&node, platform)?;
    if !state
        .transport
        .supports_async_store_images(&node, &state.registry.token(&node))
        .await?
    {
        return Err(StoreError::new(
            409,
            "binary_upload_upgrade_required",
            "Package uploads require background job support",
        )
        .into());
    }
    let mut payload = serde_json::to_value(input)
        .map_err(|_| StoreError::new(422, "invalid_store_payload", "Invalid package request"))?;
    // Omitted optional fields must remain omitted for strict source validation.
    payload.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    payload["operation"] = json!(store_provider::binary::OPERATION);
    let request = StoreRequest {
        request_id: context.0,
        platform,
        bundle_identifier: identifier,
        operation: Operation::StartStoreImageSync,
        payload,
    };
    state.registry.logs.record(logs::Event {
        name: "binary_upload.request",
        request_id: Some(request.request_id.clone()),
        connector_id: Some(node.connector_id.clone()),
        platform: Some(platform),
        identifier: Some(request.bundle_identifier.clone()),
        details: logs::payload_summary(&request.payload),
        ..Default::default()
    });
    store_jobs::start(&state, &node, owner.map(|v| v.0.id), request).await
}
