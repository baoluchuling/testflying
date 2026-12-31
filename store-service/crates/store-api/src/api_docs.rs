//! Authenticated discovery of the center's public contract; no node calls.
use super::*;

const MARKDOWN: &str = include_str!("../../../docs/store-api.md");
const OPENAPI: &str = include_str!("../../../docs/openapi.yaml");
const PATH: &str = "/v1/store-management/api-docs";
const APP: &str = "/v1/store-management/apps/{platform}/{bundleIdentifier}";

#[derive(Deserialize, Default)]
pub(super) struct DocumentQuery {
    format: Option<String>,
}

pub(super) async fn read(Query(query): Query<DocumentQuery>) -> Result<Response> {
    let response = match query.format.as_deref().unwrap_or("json") {
        "json" => Json(catalog()).into_response(),
        "markdown" => (
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            MARKDOWN,
        )
            .into_response(),
        "openapi" => (
            [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
            OPENAPI,
        )
            .into_response(),
        _ => {
            return Err(StoreError::new(
                422,
                "invalid_document_format",
                "Supported documentation formats: json, markdown, openapi",
            )
            .into());
        }
    };
    Ok(response)
}

fn catalog() -> Value {
    let locale = json!({"name":"locale","in":"query","type":"string","required":false,
        "description":"商店语言，去首尾空白、忽略大小写精确匹配；省略或空白查全部，未命中不回退"});
    let device = json!({"name":"device","in":"query","type":"string","required":false,
        "enum":["phone","tablet","foldable"],"omittedBehavior":"all",
        "description":"省略或空白查全部；Android 不支持 foldable，不传 all"});
    let mut endpoints = vec![
        endpoint(
            1,
            "GET",
            "supported-locales",
            "查询现有商店语言",
            json!([]),
            None,
        ),
        endpoint(2, "GET", "store-listings", "查询商店文案", json!([]), None),
        endpoint(
            3,
            "GET",
            "store-images",
            "按语言和设备查询图片、截图",
            json!([locale, device]),
            None,
        ),
        endpoint(
            4,
            "GET",
            "store-releases",
            "查询版本和状态；iOS 返回各版本及是否可编辑",
            json!([]),
            None,
        ),
        endpoint(
            5,
            "GET",
            "store-reviews",
            "查询评论及当前页筛选",
            json!([
                {"name":"pageSize","in":"query","type":"integer","default":50,"minimum":1,"maximumByPlatform":{"ios":200,"android":100}},
                {"name":"pageToken","in":"query","type":"string"},
                {"name":"startIndex","in":"query","type":"string","platforms":["android"]},
                {"name":"translationLanguage","in":"query","type":"string","platforms":["android"]},
                {"name":"sort","in":"query","type":"string","platforms":["ios"],"default":"-createdDate"},
                {"name":"rating","in":"query","type":"integer","minimum":1,"maximum":5},
                {"name":"locale","in":"query","type":"string"},
                {"name":"territory","in":"query","type":"string"},
                {"name":"date","in":"query","type":"string","format":"date"},
                {"name":"startDate","in":"query","type":"string","format":"date"},
                {"name":"endDate","in":"query","type":"string","format":"date"},
                {"name":"timezone","in":"query","type":"string","default":"Asia/Shanghai"}
            ]),
            None,
        ),
        endpoint(
            6,
            "GET",
            "product-page-optimizations",
            "查询 Apple PPO；Android 返回空列表",
            json!([]),
            None,
        ),
        endpoint(
            7,
            "POST",
            "product-page-optimizations",
            "创建 Apple PPO；仅 iOS",
            json!([]),
            Some("PPO"),
        ),
        endpoint(
            8,
            "POST",
            "preflight",
            "写入前检查；响应须判断 canSync",
            json!([]),
            Some("Preflight"),
        ),
        endpoint(
            9,
            "POST",
            "sync",
            "同步文案、版本说明、图片或 CPP；响应须判断 status",
            json!([]),
            Some("Sync"),
        ),
    ];
    endpoints.push(endpoint(
        10,
        "POST",
        "store-releases",
        "创建 iOS App Store 版本，不送审",
        json!([]),
        Some("CreateStoreRelease"),
    ));
    endpoints.push(json!({"id":"read-store-image-sync-job","group":"store","method":"GET","path":format!("{APP}/sync-jobs/{{jobId}}"),"summary":"查询本人图片异步任务的实际执行状态和结果","authentication":["integrationToken","businessToken"],"requiresBinding":false,"parameters":[{"name":"jobId","in":"path","required":true,"type":"string"}]}));
    for (number, resource, summary) in [
        (
            12,
            "custom-product-pages",
            "查询 iOS 自定义产品页及版本状态",
        ),
        (13, "in-app-events", "查询 iOS 应用内活动及各地区排期"),
    ] {
        let mut item = endpoint(
            number,
            "GET",
            resource,
            summary,
            json!([
                {"name":"pageSize","in":"query","type":"integer","minimum":1,"maximum":50,"default":25},
                {"name":"pageToken","in":"query","type":"string"}
            ]),
            None,
        );
        item["platforms"] = json!(["ios"]);
        endpoints.push(item);
    }
    endpoints.push(endpoint(
        14,
        "POST",
        "store-reviews/{reviewId}/reply",
        "发布或更新商店评论回复",
        json!([{"name":"reviewId","in":"path","required":true,"type":"string"}]),
        Some("StoreReviewReply"),
    ));
    endpoints.push(json!({"id":"upload-android-binary","group":"binary","method":"POST","path":format!("{APP}/binary-uploads"),"platforms":["android"],"summary":"受理AAB/APK上传任务，仅保存草稿，不送审","authentication":["integrationToken","businessToken"],"requestSchema":"#/components/schemas/BinaryUploadInput"}));
    endpoints.push(json!({"id":"read-android-binary-job","group":"binary","method":"GET","path":format!("{APP}/binary-upload-jobs/{{jobId}}"),"summary":"查询本人安装包任务最终结果","authentication":["integrationToken","businessToken"]}));
    let apple_report_names = store_provider::reports::Kind::APPLE
        .into_iter()
        .filter_map(store_provider::reports::Kind::apple_name)
        .chain(["App Downloads Standard", reports::APP_DOWNLOADS_DETAILED])
        .collect::<Vec<_>>();
    let report_query = json!([
        {"name":"filter[name]","in":"query","type":"string","platforms":["ios"],"required":true,"enum":apple_report_names,
            "description":"App Downloads Detailed 和 App Store Downloads Detailed 查询同一份下载明细"},
        {"name":"filter[processingDate]","in":"query","type":"string","format":"date","platforms":["ios"],"required":true},
        {"name":"filter[granularity]","in":"query","type":"string","platforms":["ios"],"enum":["DAILY","WEEKLY","MONTHLY"],"default":"DAILY"},
        {"name":"filter[instanceId]","in":"query","type":"string","platforms":["ios"],"description":"只返回对应 Apple 实例的分片，沿用实例的生成日和粒度"},
        {"name":"reportType","in":"query","type":"string","platforms":["android"],"required":true,"enum":store_provider::reports::Kind::GOOGLE.map(|kind|kind.google_name().unwrap())},
        {"name":"month","in":"query","type":"string","platforms":["android"],"required":true,"format":"YYYY-MM"},
        {"name":"language","in":"query","type":"string","platforms":["android"],"description":"仅 storePerformanceClicksByLanguage 可用，按 CSV 中的语言值筛选"}
    ]);
    endpoints.extend([
        json!({"id":"list-apple-report-instances","group":"reports","method":"GET","path":format!("{APP}/reports/instances"),
            "platforms":["ios"],"summary":"分页查询 Apple 报表实例，返回分片列表和下载链接",
            "authentication":["integrationToken","businessToken"],
            "parameters":[
                {"name":"filter[name]","in":"query","type":"string","required":true,"enum":apple_report_names},
                {"name":"filter[processingDate]","in":"query","type":"string","description":"一个或多个逗号分隔的 Apple 生成日，YYYY-MM-DD"},
                {"name":"filter[granularity]","in":"query","type":"string","description":"DAILY、WEEKLY、MONTHLY，可用逗号分隔"},
                {"name":"limit","in":"query","type":"integer","minimum":1,"maximum":200,"default":50},
                {"name":"cursor","in":"query","type":"string","description":"沿用 links.next 提供的游标"}]}),
        json!({"id":"list-store-reports","group":"reports","method":"GET","path":format!("{APP}/reports"),
            "summary":"按应用和期间列出 Apple 报表分片或 Google 报表对象","authentication":["integrationToken","businessToken"],
            "responseSchema":"#/components/schemas/StoreReportList",
            "parameters":report_query}),
        json!({"id":"download-store-report","group":"reports","method":"GET","path":format!("{APP}/reports/{{fileId}}"),
            "summary":"下载节点准备的报表文件","authentication":["integrationToken","businessToken"],
            "parameters":[{"name":"fileId","in":"path","required":true,"type":"string","format":"uuid"}],
            "contentTypes":{"ios":"application/gzip","android":"text/csv"}}),
        json!({"id":"query-and-download-store-reports","group":"reports","method":"GET","path":format!("{APP}/reports/download"),
            "summary":"按应用和期间查询并下载报表，Google 推广活动始终返回 ZIP，其他报表单文件直接返回，多文件打包为 ZIP",
            "authentication":["integrationToken","businessToken"],"parameters":report_query,
            "contentTypes":{"single":{"ios":"application/gzip","android":"text/csv"},"multiple":"application/zip","promotionalContent":"application/zip"},
            "emptyError":{"status":404,"code":"store_report_empty"},"maxArchiveReportBytes":reports::MAX_ARCHIVE_REPORT_BYTES}),
    ]);
    endpoints.push(json!({"id":"list-connectors","group":"node","method":"GET",
        "path":"/v1/store-management/connectors","summary":"查询全部启用的商店节点",
        "authentication":["integrationToken","businessToken"],"requiresBinding":false,"parameters":[]}));
    endpoints.push(json!({"id":"bind-connector","group":"node","method":"PUT",
        "path":"/v1/apps/{platform}/{bundleIdentifier}/connector","summary":"兼容校验：确认目录自动选择的商店节点",
        "authentication":["integrationToken","adminToken"],"requiresBinding":false,
        "requestBody":{"required":["connectorId"],"properties":{"connectorId":{"type":"string","format":"uuid"}}}}));
    endpoints.extend([
        json!({"id":"list-screenshot-connectors","group":"screenshot","method":"GET","path":"/v1/screenshot-connectors","summary":"列出启用的截图 Mac 节点及连接状态","authentication":["integrationToken"],"transport":["https"],"requiresBinding":false}),
        json!({"id":"bind-screenshot-connector","group":"screenshot","method":"PUT","path":"/v1/apps/{platform}/{bundleIdentifier}/screenshot-connector","summary":"为已验证应用启用账号截图节点；更换节点需修改账号配置","authentication":["integrationToken","adminToken"],"transport":["https"],"requiresBinding":false,"requestSchema":"#/components/schemas/ScreenshotBindingInput"}),
        json!({"id":"read-screenshot-binding","group":"screenshot","method":"GET","path":"/v1/apps/{platform}/{bundleIdentifier}/screenshot-connector","summary":"查询应用当前截图节点绑定","authentication":["integrationToken","adminToken"],"transport":["https"],"requiresBinding":false}),
        json!({"id":"unbind-screenshot-connector","group":"screenshot","method":"DELETE","path":"/v1/apps/{platform}/{bundleIdentifier}/screenshot-connector","summary":"已停用的旧解绑接口，返回410 manual_binding_removed","authentication":["integrationToken","adminToken"],"transport":["https"],"requiresBinding":false}),
        json!({"id":"submit-screenshot-job","group":"screenshot","method":"POST","path":"/v1/screenshot-jobs","summary":"按平台和包名触发截图，中心选择已绑定的 Mac","authentication":["integrationToken"],"transport":["https"],"requiresBinding":true,"bindingResource":"screenshot-connector","requestSchema":"#/components/schemas/ScreenshotJobInput"}),
        json!({"id":"read-screenshot-job","group":"screenshot","method":"GET","path":"/v1/screenshot-jobs/{jobId}","summary":"可选排障：用触发接口返回的 jobId 查询结果","authentication":["integrationToken"],"transport":["https"],"requiresBinding":false}),
    ]);
    endpoints.extend([
        json!({"id":"list-accounts","group":"account","method":"GET","path":"/v1/store-management/accounts","summary":"查询账号和目录元信息，不含节点凭据","authentication":["integrationToken","businessToken"],"requiresBinding":false,"responseSchema":"#/components/schemas/PublicAccountList"}),
        json!({"id":"list-account-apps","group":"account","method":"GET","path":"/v1/store-management/accounts/{accountId}/apps","summary":"查询账号应用与独立截图路由状态","authentication":["integrationToken","businessToken"],"requiresBinding":false,"responseSchema":"#/components/schemas/AccountAppList"}),
        json!({"id":"read-app-account","group":"account","method":"GET","path":"/v1/apps/{platform}/{bundleIdentifier}/account","summary":"查询精确应用账号归属","authentication":["integrationToken","businessToken"],"requiresBinding":false,"responseSchema":"#/components/schemas/PublicAccountResponse"}),
        json!({"id":"bind-app-account","group":"account","method":"PUT","path":"/v1/apps/{platform}/{bundleIdentifier}/account","summary":"兼容校验自动归属，不改写目录或应用开关","authentication":["integrationToken","adminToken"],"requiresBinding":false,"requestSchema":"#/components/schemas/AccountBindingInput","responseSchema":"#/components/schemas/PublicAccountResponse"}),
    ]);
    let capture_notification = json!({"method":"POST","configuredUrl":"Studio /api/hooks/captures","allowedSchemes":["http","https"],"reconcileMethod":"GET","reconcilePathSuffix":"/{jobId}","required":["upstream_job_id","revision","status","items"],"status":["done","partial","failed"],"itemRequired":["slot","language","url"],"itemOptional":["version","screen"],"fieldMapping":{"upstream_job_id":"jobId","slot":"target.page","language":"target.locale","url":"imageUrl","version":"sha256","screen":"target.screen (iOS Duo only)"},"screen":{"enum":["inner","outer"],"presentFor":"ios/foldable","uniqueBy":["slot","language","screen"],"echoRequiredIn":["POST response items","GET callback_results"],"otherDevices":"omitted"},"maxBodyBytes":2097152,"retryWindowHours":24,"noRecaptureOnRetry":true,"missingConfigBlocksExecution":false});
    let screenshot_contract = json!({"requiresConnectorUpgrade":true,"taskProtocol":3,"uploadProtocol":"direct-oss-v2","settingsAdminPath":"/v1/screenshot-settings","notificationProtocol":"capture-v1","centerReceivesImage":false,"routing":"exact platform + bundleIdentifier ownership, then account screenshot connector and per-app suppression; existing jobs keep their assigned node",
        "skill":{"adminPath":"/v1/screenshot-skill","setupPath":"/connector-setup/api/screenshot-skill","workerPath":"/v1/connectors/{id}/screenshot-skill/{version}","claimCapabilityHeader":"X-Screenshot-Skill-Protocol","claimCapabilityVersion":1,"explicitCodexSkillInput":true,"failedUpdateBlocksExecution":true,"requiresInitialConnectorUpgrade":true,"promptPreserved":true},
            "required":["platform","bundleIdentifier","prompt","target"],"connectorIdInSubmit":false,"requiresStoreBinding":false,"requiresStoreCredentials":false,
            "jobId":{"generatedBy":"center","format":"uuid","callerSupplies":false,"returnedBy":"POST /v1/screenshot-jobs","lookupPath":"/v1/screenshot-jobs/{jobId}","queryRequiredForExecution":false,"submitReplay":"creates another job; do not automatically retry"},
            "target":{"type":"array","minItems":1,"maxItems":256,"maxUtf8Bytes":65536,"required":["locale","page","device"],"optional":["screen"],"screen":{"appliesTo":{"platform":"ios","device":"foldable"},"enum":["inner","outer"],"omittedOrNull":"both","otherDevices":"ignored","maxExpandedImages":256,"maxItemsWhenAllBoth":128,"maxItemsWhenAllSingle":256,"executionOrder":"input order, inner then outer when both","requiresConnectorReinstall":false},"localeMaxBytes":80,"pageMaxUtf8Bytes":128,"device":["phone","tablet","foldable"],"singleDevicePerJob":true,"uniqueBy":["page","locale"],"duplicatesAllowed":false,"expandsCartesianProduct":false},
            "states":["queued","running","uploading","succeeded","failed"],"taskVisibility":"same issuing integration token only",
            "prompt":{"maxUtf8Bytes":16384,"preservedVerbatim":true,"iosDuoException":"center appends execution targetIndex to screen mapping; original text remains intact","appIdentityProvidedToWorker":true,"structuredContextTool":"get_capture_task"},
            "results":{"images":"target order; each image carries targetIndex and original target","partialResultsOnFailure":true,"reviewFailureCallback":"partial with explicitly approved images only, otherwise failed with empty items","completeWhen":"all targets have confirmed uploads and review tasks have final approval","imageUrl":"stable unsigned HTTPS PNG; no jobId in path","objectKey":"{prefix}/materials/{imageId[0..2]}/{32lowerhexImageId}.png","notificationIndependent":true},
            "limits":{"queuedPerNode":20,"parallelJobsPerNode":1,"retentionDays":7,"maxPngBytes":16777216},
            "notification":capture_notification,
            "centerSavesImage":false,"missingUploadDestinationDoesNotBlockExecution":true,"storeForwardingSwitchesApply":false});
    let store_image_jobs = json!({"submitPath":format!("{APP}/sync"),"queryPath":format!("{APP}/sync-jobs/{{jobId}}"),"httpStatus":200,"acceptanceStatus":"succeeded","acceptanceExecutionStatus":"queued","jobId":"center requestId; caller does not supply","selector":{"operations":["update_app_metadata","update_marketing_page"],"syncScopes":["store_images"],"imageOnly":true},"textAndMixedRequests":"remain synchronous","requiresStoreConnectorUpgrade":true,"oldNodes":"remain synchronous without jobId","sources":["urls","assets.assetId","assets.downloadUrl"],"states":["queued","running","succeeded","failed","unknown"],"visibility":"same creating integration or business credential and exact app/platform","retentionDays":7,"nodePollingSeconds":5,"initialSuccessMeaning":"validated and accepted; not actual upload completion","nodeOwnsFiles":"preuploaded assets pinned before acceptance; URL download uses temporary files; cleanup follows actual background completion","replay":"never automatically retry store writes; unknown requires manual reconciliation"});
    let mut store_image_jobs = store_image_jobs;
    store_image_jobs["textAndMixedRequests"] = json!("single-language requests remain synchronous; iOS and Android localizations batches are asynchronous");
    let multi_locale_sync = json!({"platforms":["ios","android"],"operation":"update_app_metadata","field":"localizations","minItems":1,"maxItems":50,"itemRequired":["locale","metadata"],"itemOptional":["syncScopes"],"uniqueLocaleIgnoringCase":true,"cannotMixTopLevel":["locale","metadata","syncScopes"],"minimumStoreConnectorVersion":"0.2.9","upgradeError":"store_batch_upgrade_required","async":true,"queryPath":format!("{APP}/sync-jobs/{{jobId}}"),"android":{"googleEditCount":1,"commitCount":1,"failureBeforeCommit":"discard edit; do not commit"},"ios":{"sameLatestEditableVersion":true,"atomic":false,"autoSubmitForReview":false,"partialFailureDetails":["versionId","localeResults","completedLocales","remainingLocales","failedLocale","partialUpdatesPossible"]},"unknownOutcome":"never replay automatically","singleLanguageCompatible":true});
    let sync_contract = json!({"versionSelection":"iOS 节点自动定位最新版本；顶层 version 不接收或转发，最新版本不可编辑直接失败，不回退到旧版本","operations":["update_app_metadata","update_marketing_page"],
        "multiLocaleSync":multi_locale_sync,
        "releaseNotes":{"field":"metadata.releaseNotes","optional":true,"scope":"release_notes","includedInDefaultTextScopes":true,"platforms":["ios","android"],"multiLanguage":true,"minimumStoreConnectorVersion":"0.2.10","upgradeError":"store_release_notes_upgrade_required","standaloneOperationSupported":false,"android":"only when selected, merge notes into one existing release; preserve track, status, version codes and other locales; one edit/commit","ios":"whatsNew on the same latest editable version; no automatic review"},
        "androidCommit":{"changesNotSentForReview":"omitted","changesInReviewBehavior":"ERROR_IF_IN_REVIEW","maySendForReview":true,"draftOnly":false},
        "syncScopes":["metadata","description","keywords","promotional_text","short_description","title","subtitle","video","store_images","marketing_text","release_notes"],
        "imageSlots":{"ios":["phone_screenshots","tablet_screenshots","foldable_screenshots"],"android":["phone_screenshots","tablet_screenshots","feature_graphic_url"]},
        "selection":"读取用 query device，写入用 metadata.storeImages 或 marketingPage.storeImages 中的槽位；未传槽位保留、显式空数组清空所选槽位",
        "textSelection":"未传字段保留；选中文字字段的显式空字符串按清空处理；版本说明是可选的 metadata.releaseNotes，可与文案图片同批更新",
        "appleImages":"上传 Asset Library 并提交uploaded=true后替换placements和排序，不等待processing；多步写入非事务，不自动重放"
    });
    json!({
        "schemaVersion":1,"contractVersion":"2026-12-28","title":"中心统一接口文档：商店、账号、节点与截图任务",
        "scope":"center-api-contract","requiresConnectorUpgrade":true,
        "description":"中心公开接口契约；不是对节点在线状态、本地平台配置或商店账号权限的实时探测",
        "authentication":{"integrationToken":{"transport":["https"],"header":"Authorization: Bearer INTEGRATION_TOKEN"},
            "businessToken":{"transport":["http","https"],"header":"Authorization: Bearer STORE_API_TOKEN","canBind":false},
            "adminToken":{"transport":["http","https"],"canReadApiDocs":false,"canBind":true}},
        "applicationIdentity":{"platform":["ios","android"],"identifier":"iOS Bundle ID / Android 包名，大小写精确匹配"},
        "endpoints":endpoints,
        "endpointCounts":{"store":14,"binary":2,"node":2,"screenshot":6,"account":4,"reports":4,"uploads":4},
        "androidBinaryUploads":{"minimumStoreConnectorVersion":"0.2.12","sources":["downloadUrl","assetId"],"formats":["aab","apk"],"maxBytes":1073741824,"trackFixed":"internal","callerTrackAllowed":false,"releaseStatus":"draft","autoSubmitForReview":false,"autoDistributeToTesters":false,"replaceDraft":{"default":false,"requiresExplicitTrue":true,"preservesReleaseNotes":true},"pendingReviewOrApprovedUnpublished":"reject; handle in Google Play Console","versionCode":"read from package; each new build must use an unused versionCode","initialSuccessMeaning":"validated and accepted, not Google upload completion","states":["queued","running","succeeded","failed","unknown"],"unknownOutcome":"reconcile in Console; never automatically replay","queryPath":format!("{APP}/binary-upload-jobs/{{jobId}}"),"retentionDays":7},
        "storeReports":{
            "minimumStoreConnectorVersion":"0.2.14","schedule":"on-demand","maxFileBytes":134217728,
            "centerRetainsFiles":false,"requestUsesExistingStoreAuthorization":true,
            "cache":{"querySeconds":store_provider::reports::CACHE_SECONDS,"fileSeconds":store_provider::reports::CACHE_SECONDS,"minimumStoreConnectorVersion":"0.2.20"},
            "queryAndDownload":{"method":"GET","path":format!("{APP}/reports/download"),
                "usesListParameters":true,"multipleFiles":"application/zip","maxArchiveReportBytes":reports::MAX_ARCHIVE_REPORT_BYTES},
            "apple":{"format":"txt.gz","list":"data","downloadField":"attributes.url","period":"Apple processingDate","requiresExistingOngoingRequest":true,"customProductPages":"Detailed",
                "instances":{"path":format!("{APP}/reports/instances"),"minimumStoreConnectorVersion":"0.2.20","nextPage":"links.next","download":"data[].links.download"}},
            "google":{"format":"csv","list":"items","downloadField":"mediaLink","period":"YYYY-MM","catalogCacheSeconds":store_provider::reports::CACHE_SECONDS,
                "customListingRequiresVerifiedObject":true,"promotionRequiresConfiguredObject":false,
                "automaticObjectDiscovery":{"minimumStoreConnectorVersion":"0.2.27","reportTypes":["promotionalContent","customStoreListing","storePerformanceClicksByLanguage"]},
                "promotion":{"reportType":"promotionalContent","downloadFormat":"application/zip","files":["overview","promotional_content_id"]},
                "clicksByLanguage":{"reportType":"storePerformanceClicksByLanguage","minimumStoreConnectorVersion":"0.2.22","requiresConfiguredObject":false,"optionalLanguage":true},
                "sourceAdminPath":"/v1/accounts/{accountId}/report-source","sourceSetupPath":"/connector-setup/api/accounts/{accountId}/report-source",
                "sourceMethods":["GET","PUT"],"sourceFields":["bucket"],"legacySourceFields":["promotionObject","customListingObject","clicksObject"]}},
        "screenshots":screenshot_contract,
        "androidDirectoryManagement":{
            "platforms":["android"],"authentication":["adminToken","setupSession"],
            "add":{"method":"POST","path":"/v1/accounts/{accountId}/apps","required":["bundleIdentifier"],"optional":["name"],"status":201},
            "remove":{"method":"DELETE","path":"/v1/accounts/{accountId}/apps/{bundleIdentifier}","status":204},
            "setupPrefix":"/connector-setup/api/accounts","iosSupported":false,
            "sources":["catalog","manual","retained"],"requiresConnectorUpgrade":false,
            "preservesExistingData":true,"refreshPreservesManualAndRetained":true,
            "removedApplicationsRestoredByReports":false,"readdClearsRemoval":true,
            "legacyManualOwnershipFlag":"accounts.manualOwnership=false describes legacy binding PUT overrides; Android directory additions create membership and do not use that PUT"
        },
        "accounts":{"routing":"ownership before availability; all exact directory candidates, including disabled accounts and merchant nodes, participate in ambiguity","directoryRequiresStoreConnectorUpgrade":true,"queryCallsProviders":false,"lastCatalogAtUnit":"unix_seconds","screenshotEnabledMeaning":"execution resolver route available, not node online; false for disabled, ambiguous or unavailable rows","screenshotResolutionStatusSuccess":"resolved","adminPath":"/v1/accounts","setupPath":"/connector-setup/api/accounts","screenshotBinding":{"method":"PUT","adminPath":"/v1/accounts/store-connectors/{storeConnectorId}/screenshot-connector","setupPath":"/connector-setup/api/accounts/store-connectors/{storeConnectorId}/screenshot-connector","requiredNullableField":"connectorId","scope":"all platform directories of one Store Connector identity","futurePlatformsInherit":true,"adminListField":"screenshotBindings","publicNodeIds":false},"forwardingDefault":true,"manualOwnership":false,"forwardingAdminPath":"/v1/accounts/{accountId}/apps/{platform}/{identifier}/forwarding","forwardingSetupPath":"/connector-setup/api/accounts/{accountId}/apps/{platform}/{identifier}/forwarding","forwardingDisabledError":{"status":503,"code":"app_forwarding_disabled"},"credentials":"store credentials remain on nodes; public account views omit connector IDs and fingerprints"},
        "adminDiagnostics":{"authentication":["adminToken"],"method":"GET","path":"/v1/connectors/{id}/logs/latest",
            "summary":"读取指定商店节点最新 JSONL 日志文件；中心流式转发，不保存文件副本",
            "requiresConnectorUpgrade":true,"oldNodeError":{"status":409,"code":"logs_upgrade_required"},
            "sources":["connector","upgrade"],"upgradeManager":{"minimumStoreConnectorVersion":"0.2.15",
                "target":"windows-amd64","transport":"wss","requiresInstalledNode":true,
                "hour":"optional UTC hours since Unix epoch","maxBytes":8388608,"retentionDays":7,
                "unsupportedError":{"status":409,"code":"upgrade_logs_upgrade_required"}}},
        "forwarding":{"administratorRead":"/v1/forwarding","administratorUpdate":"/v1/forwarding/{platform}","requestBody":{"enabled":"boolean"},"disabledError":{"status":503,"code":"platform_forwarding_disabled"},"scope":"new store reads, writes and image uploads; existing admitted requests continue; connections, diagnostics and docs remain available"},
        "iosVersions":{"creation":{"method":"POST","path":format!("{APP}/store-releases"),"platform":"ios","required":["versionString"],"releaseType":"MANUAL","submitsForReview":false},"listFields":["id","versionString","platform","state","appStoreState","appVersionState","editable","isLatest","createdDate"],"validationOwner":"connector","selection":"latest version only for writes; locked versions stop writes, read-only queries remain available"},
        "uploadEndpoints":[
            {"method":"POST","path":format!("{APP}/uploads"),"summary":"申请图片上传凭据","requestSchema":"#/components/schemas/UploadInput","authentication":["integrationToken","businessToken"]},
            {"method":"PUT","path":format!("{APP}/uploads/{{assetId}}"),"summary":"按返回的 uploadUrl 上传原始文件字节","authentication":["uploadToken"],"contentTypes":["image/png","image/jpeg"],"maxBytes":67108864},
            {"method":"POST","path":format!("{APP}/binary-uploads/prepare"),"summary":"申请安装包上传票据，仅Android","authentication":["integrationToken","businessToken"],"requestSchema":"#/components/schemas/BinaryFileInput"},
            {"method":"PUT","path":format!("{APP}/binary-uploads/{{assetId}}"),"summary":"流式上传原始AAB/APK，中心不保存包体","authentication":["uploadToken"],"contentTypes":["application/octet-stream","application/vnd.android.package-archive"],"maxBytes":1073741824}
        ],
        "imageQuery":{"resource":"store-images","parameters":[locale,device],
            "localeSource":"supported-locales 返回当前应用已有语言，不是平台全量语言字典",
            "ios":{"versionRequired":false,"devices":{"phone":["phone_screenshots"],"tablet":["tablet_screenshots"],"foldable":["foldable_screenshots"]},"provider":"apple-asset-library-placements"},
            "android":{"versionRequired":false,"devices":{"phone":["phone_screenshots"],"tablet":["seven_inch_screenshots","ten_inch_screenshots"]},"unsupportedDevice":{"foldable":{"status":422,"code":"unsupported_image_device"}}},
            "examples":[format!("{APP}/store-images?locale=en-US&device=phone"),format!("{APP}/store-images?locale=zh-Hans&device=tablet"),format!("{APP}/store-images?locale=ja&device=foldable")]
        },
        "storeImageJobs":store_image_jobs,
        "sync":sync_contract,
        "limitations":["Android 不支持通过store-releases创建新版本；binary-uploads单独保存草稿。Android不支持独立折叠屏图片、CPP 或创建 PPO","无独立通用送审、发布、评论回复、CPP 列表或删除、PPO 启停接口"],
        "documentation":{"formats":["json","markdown","openapi"],"markdownUrl":format!("{PATH}?format=markdown"),"openapiUrl":format!("{PATH}?format=openapi"),"markdown":MARKDOWN}
    })
}

fn endpoint(
    number: u8,
    method: &str,
    resource: &str,
    summary: &str,
    parameters: Value,
    schema: Option<&str>,
) -> Value {
    let mut value = json!({"number":number,"id":format!("{}-{resource}",method.to_ascii_lowercase()),
        "group":"store","method":method,"path":format!("{APP}/{resource}"),"summary":summary,
        "authentication":["integrationToken","businessToken"],"requiresBinding":true,"parameters":parameters});
    if let Some(schema) = schema {
        value["requestSchema"] = json!(format!("#/components/schemas/{schema}"));
    }
    value
}
