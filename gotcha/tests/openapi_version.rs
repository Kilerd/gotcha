#![cfg(feature = "openapi")]
// Cover `GotchaApp::openapi_version` alongside the builder until the trait is removed.
#![allow(deprecated)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use assert_json_diff::assert_json_eq;
use gotcha::axum::body::{to_bytes, Bytes};
use gotcha::axum::http::{Request, StatusCode};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::axum::Router;
use gotcha::gotcha_core::{registry::schema_or_ref, EnhancedSchema};
use gotcha::oas::Schema;
use gotcha::openapi::Binary;
use gotcha::{
    api, ConfigWrapper, EmptyConfig, Event, Gotcha, GotchaApp, GotchaContext, GotchaResult, GotchaRouter, Json, Multipart, OpenApiEndpoints, OpenApiVersion,
    Path, Query, Responsible, Schematic, Sse, WebSocketUpgrade,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tower::ServiceExt;

#[derive(Schematic, Serialize, Deserialize)]
struct Item {
    #[schematic(example = 42)]
    id: u32,
    name: String,
    nickname: Option<String>,
}

#[derive(Schematic, Deserialize)]
struct ItemQuery {
    limit: Option<u32>,
}

/// Multipart upload payload exercising `Binary` (`contentMediaType: application/octet-stream`).
#[derive(Schematic)]
struct UploadForm {
    file: Binary,
    title: String,
}

/// JSON payload carried inside an SSE event's `data` field, also exposed on a JSON route.
#[derive(Schematic, Serialize)]
struct Tick {
    seq: u64,
}

/// SSE envelope referenced only by `itemSchema`.
#[derive(Schematic, Serialize)]
struct ChatSseEvent {
    data: String,
    event: Option<String>,
    id: Option<String>,
    retry: Option<u32>,
}

/// Hand-written schema using JSON Schema 2020-12 `contentMediaType` + `contentSchema` inside an
/// SSE `itemSchema`.
struct TickEvent;

impl Schematic for TickEvent {
    fn name() -> &'static str {
        "TickEvent"
    }

    fn required() -> bool {
        true
    }

    fn type_() -> &'static str {
        "object"
    }

    fn generate_schema() -> EnhancedSchema {
        schema_or_ref("TickEvent", true, || {
            let payload = <Tick as Schematic>::generate_schema().schema;
            EnhancedSchema {
                required: true,
                schema: Schema {
                    _type: Some("object".into()),
                    description: Some("A parsed event whose data is JSON".into()),
                    extras: BTreeMap::from([(
                        "properties".into(),
                        json!({
                            "event": {"type": "string"},
                            "data": {
                                "type": "string",
                                "contentMediaType": "application/json",
                                "contentSchema": payload,
                            },
                        }),
                    )]),
                    ..Schema::default()
                },
            }
        })
    }
}

/// Hand-written body schema using JSON Schema 2020-12 `contentMediaType` + `contentSchema` on a
/// regular JSON response (must survive OpenAPI 3.1 output unchanged).
#[derive(Serialize)]
struct EncodedMessage;

impl Schematic for EncodedMessage {
    fn name() -> &'static str {
        "EncodedMessage"
    }

    fn required() -> bool {
        true
    }

    fn type_() -> &'static str {
        "object"
    }

    fn generate_schema() -> EnhancedSchema {
        schema_or_ref("EncodedMessage", true, || {
            let payload = <Tick as Schematic>::generate_schema().schema;
            EnhancedSchema {
                required: true,
                schema: Schema {
                    _type: Some("object".into()),
                    extras: BTreeMap::from([
                        (
                            "properties".into(),
                            json!({
                                "payload": {
                                    "type": "string",
                                    "contentMediaType": "application/json",
                                    "contentSchema": payload,
                                },
                            }),
                        ),
                        ("required".into(), json!(["payload"])),
                    ]),
                    ..Schema::default()
                },
            }
        })
    }
}

/// Whole-body wrapper for an NDJSON endpoint that declares both `body` and `item`.
#[derive(Schematic, Serialize)]
struct BatchEnvelope {
    count: u32,
}

/// Per-item schema used only via `item = "StreamRecord"`.
#[derive(Schematic, Serialize)]
struct StreamRecord {
    line: String,
}

/// Inferred response type whose `200` entry is overridden by `WireSummary`, yet it stays in
/// `components.schemas` and references `ChatSseEvent` (also used as an SSE `item`).
#[derive(Schematic, Serialize)]
struct ChatHistory {
    events: Vec<ChatSseEvent>,
}

#[derive(Schematic, Serialize)]
struct WireSummary {
    total: usize,
}

/// Registered on purpose by a custom `Responsible` for client codegen, and also used as an SSE
/// `item` on another route.
#[derive(Schematic, Serialize)]
struct WsCodegenEvent {
    topic: String,
}

struct RegisteredWsContract;

impl IntoResponse for RegisteredWsContract {
    fn into_response(self) -> Response {
        StatusCode::OK.into_response()
    }
}

impl Responsible for RegisteredWsContract {
    const STATUSES: gotcha::response::Statuses = gotcha::response::Statuses::of(&[200]);

    fn response() -> gotcha::oas::Responses {
        let _ = <WsCodegenEvent as Schematic>::generate_schema();
        gotcha::response::response::<String>(200, "text/plain", "ws status")
    }
}

struct NoEvents;

impl futures_core::Stream for NoEvents {
    type Item = Result<Event, Infallible>;

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(None)
    }
}

#[api(id = "get_item", group = "items")]
async fn get_item(_id: Path<u32>, _query: Query<ItemQuery>) -> Json<Item> {
    Json(Item {
        id: 1,
        name: "widget".into(),
        nickname: None,
    })
}

#[api(
    id = "upload_file",
    group = "files",
    request_body(content_type = "multipart/form-data", body = "UploadForm", description = "File upload")
)]
async fn upload_file(_form: Multipart) -> Bytes {
    Bytes::new()
}

#[api(id = "get_encoded", group = "messages")]
async fn get_encoded() -> Json<EncodedMessage> {
    Json(EncodedMessage)
}

#[api(
    id = "chat_events",
    group = "streams",
    skip_response,
    responses(response(status = 200, content_type = "text/event-stream", item = "ChatSseEvent", description = "Server-sent chat events"))
)]
async fn chat_events() -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    Sse::new(NoEvents)
}

#[api(
    id = "tick_events",
    group = "streams",
    skip_response,
    responses(response(status = 200, content_type = "text/event-stream", item = "TickEvent", description = "Server-sent tick events"))
)]
async fn tick_events() -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    Sse::new(NoEvents)
}

#[api(
    id = "ndjson_records",
    group = "streams",
    skip_response,
    responses(response(
        status = 200,
        content_type = "application/jsonl",
        body = "BatchEnvelope",
        item = "StreamRecord",
        description = "Line-delimited records"
    ))
)]
async fn ndjson_records() -> Response {
    StatusCode::OK.into_response()
}

#[api(
    id = "shared_records",
    group = "streams",
    skip_response,
    responses(response(
        status = 200,
        content_type = "application/jsonl",
        body = "Item",
        item = "Item",
        description = "Shared schema stream"
    ))
)]
async fn shared_records() -> Response {
    StatusCode::OK.into_response()
}

#[api(
    id = "socket_upgrade",
    group = "streams",
    skip_response,
    responses(response(status = 101, description = "Switching protocols"))
)]
async fn socket_upgrade(_ws: WebSocketUpgrade) -> Response {
    StatusCode::SWITCHING_PROTOCOLS.into_response()
}

#[api(id = "overridden_history", responses(response(status = 200, body = "WireSummary")))]
async fn overridden_history() -> Json<ChatHistory> {
    Json(ChatHistory { events: Vec::new() })
}

#[api(id = "ws_contract")]
async fn ws_contract() -> RegisteredWsContract {
    RegisteredWsContract
}

#[api(
    id = "ws_sse_mirror",
    skip_response,
    responses(response(status = 200, content_type = "text/event-stream", item = "WsCodegenEvent", description = "Mirrored events"))
)]
async fn ws_sse_mirror() -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    Sse::new(NoEvents)
}

fn sample_app() -> Gotcha {
    Gotcha::new()
        .get("/items/{id}", get_item)
        .post("/files", upload_file)
        .get("/encoded", get_encoded)
        .get("/streams/chat", chat_events)
        .get("/streams/ticks", tick_events)
        .get("/streams/records", ndjson_records)
        .get("/streams/shared", shared_records)
        .get("/streams/socket", socket_upgrade)
}

fn openapi_3_1_validator() -> jsonschema::Validator {
    // Official OpenAPI 3.1.0 JSON Schema (https://spec.openapis.org/oas/3.1/schema/2022-10-07).
    let schema: Value = serde_json::from_str(include_str!("fixtures/openapi_3_1_schema.json")).unwrap();
    jsonschema::validator_for(&schema).expect("official OpenAPI 3.1.0 schema compiles")
}

/// Assert that every `#/components/schemas/<Name>` `$ref` anywhere in `spec` resolves to a schema
/// present under `components.schemas`.
fn assert_no_dangling_refs(spec: &Value) {
    fn walk(value: &Value, refs: &mut Vec<String>) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| walk(item, refs)),
            Value::Object(map) => {
                if let Some(Value::String(reference)) = map.get("$ref") {
                    refs.push(reference.clone());
                }
                for child in map.values() {
                    walk(child, refs);
                }
            }
            _ => {}
        }
    }

    let mut refs = Vec::new();
    walk(spec, &mut refs);
    let schemas = spec.get("components").and_then(|c| c.get("schemas")).and_then(Value::as_object);
    for reference in refs {
        if let Some(rest) = reference.strip_prefix("#/components/schemas/") {
            let name = rest.split('/').next().unwrap_or(rest);
            assert!(
                schemas.is_some_and(|map| map.contains_key(name)),
                "dangling schema reference {reference:?}; present schemas: {:?}",
                schemas.map(|map| map.keys().collect::<Vec<_>>())
            );
        }
    }
}

async fn fetch_body(router: &Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(Request::builder().uri(uri).body(gotcha::axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, bytes.to_vec())
}

#[test]
fn default_version_stays_3_2_with_item_schemas() {
    let default_spec = serde_json::to_value(sample_app().into_openapi()).unwrap();
    let explicit_3_2 = serde_json::to_value(sample_app().openapi_version(OpenApiVersion::V3_2).into_openapi()).unwrap();
    assert_eq!(default_spec["openapi"], "3.2.0");
    assert_json_eq!(default_spec, explicit_3_2);

    let chat_media = &default_spec["paths"]["/streams/chat"]["get"]["responses"]["200"]["content"]["text/event-stream"];
    assert_eq!(chat_media["itemSchema"]["$ref"], "#/components/schemas/ChatSseEvent");
}

#[test]
fn snapshots_match_3_2_and_3_1_documents() {
    let spec_3_2 = serde_json::to_value(sample_app().into_openapi()).unwrap();
    let spec_3_1 = serde_json::to_value(sample_app().openapi_version(OpenApiVersion::V3_1).into_openapi()).unwrap();

    let expected_3_2: Value = serde_json::from_str(include_str!("fixtures/openapi_version_3_2.json")).unwrap();
    let expected_3_1: Value = serde_json::from_str(include_str!("fixtures/openapi_version_3_1.json")).unwrap();

    assert_json_eq!(spec_3_2, expected_3_2);
    assert_json_eq!(spec_3_1, expected_3_1);
}

#[test]
fn v3_1_output_validates_against_official_openapi_3_1_schema() {
    let validator = openapi_3_1_validator();

    let spec_3_1 = serde_json::to_value(sample_app().openapi_version(OpenApiVersion::V3_1).into_openapi()).unwrap();
    let errors: Vec<String> = validator.iter_errors(&spec_3_1).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "OpenAPI 3.1.0 validation failed:\n{}", errors.join("\n"));
    assert_no_dangling_refs(&spec_3_1);

    // Every emitted component schema must also be a valid JSON Schema Draft 2020-12 schema.
    for (name, schema) in spec_3_1["components"]["schemas"].as_object().unwrap() {
        assert!(
            jsonschema::draft202012::meta::is_valid(schema),
            "component schema {name} is not valid JSON Schema 2020-12: {schema}"
        );
    }

    // Negative controls: the 3.2.0 document and a 3.1.0 document containing `itemSchema` must be rejected.
    let spec_3_2 = serde_json::to_value(sample_app().into_openapi()).unwrap();
    assert!(!validator.is_valid(&spec_3_2), "3.2.0 document must fail the OpenAPI 3.1.0 schema");

    let mut invalid_3_1 = spec_3_1.clone();
    invalid_3_1["paths"]["/streams/chat"]["get"]["responses"]["200"]["content"]["text/event-stream"]
        .as_object_mut()
        .unwrap()
        .insert("itemSchema".into(), json!({"type": "string"}));
    assert!(
        !validator.is_valid(&invalid_3_1),
        "3.1.0 document with `itemSchema` must fail the OpenAPI 3.1.0 schema"
    );
}

#[test]
fn streaming_sse_and_json_schema_2020_12_content_keywords_in_v3_1() {
    let spec = serde_json::to_value(sample_app().openapi_version(OpenApiVersion::V3_1).into_openapi()).unwrap();
    assert_eq!(spec["openapi"], "3.1.0");

    // SSE item-only endpoints omit `itemSchema` without inventing a whole-body `schema`.
    let chat_media = &spec["paths"]["/streams/chat"]["get"]["responses"]["200"]["content"]["text/event-stream"];
    assert_eq!(chat_media, &json!({}));
    let tick_media = &spec["paths"]["/streams/ticks"]["get"]["responses"]["200"]["content"]["text/event-stream"];
    assert_eq!(tick_media, &json!({}));

    // Streaming endpoints with both `body` and `item` keep `schema` and omit `itemSchema`.
    let records_media = &spec["paths"]["/streams/records"]["get"]["responses"]["200"]["content"]["application/jsonl"];
    assert_eq!(records_media, &json!({"schema": {"$ref": "#/components/schemas/BatchEnvelope"}}));
    let shared_media = &spec["paths"]["/streams/shared"]["get"]["responses"]["200"]["content"]["application/jsonl"];
    assert_eq!(shared_media, &json!({"schema": {"$ref": "#/components/schemas/Item"}}));

    // WebSocket upgrade stays bodyless.
    let ws = &spec["paths"]["/streams/socket"]["get"]["responses"]["101"];
    assert_eq!(ws, &json!({"description": "Switching protocols"}));

    // Schemas referenced only by omitted `itemSchema` entries are pruned; schemas still
    // referenced by regular bodies or `contentSchema` remain.
    let schemas = spec["components"]["schemas"].as_object().unwrap();
    assert!(!schemas.contains_key("ChatSseEvent"), "item-only SSE schema must be pruned");
    assert!(!schemas.contains_key("TickEvent"), "item-only SSE envelope must be pruned");
    assert!(!schemas.contains_key("StreamRecord"), "item-only NDJSON schema must be pruned");
    assert!(schemas.contains_key("BatchEnvelope"), "whole-body schema must remain");
    assert!(schemas.contains_key("Item"), "shared schema must remain");
    assert!(schemas.contains_key("Tick"), "schema still referenced by EncodedMessage must remain");

    // JSON Schema 2020-12 `contentMediaType` and `contentSchema` remain intact in OpenAPI 3.1.
    assert_eq!(
        schemas["UploadForm"]["properties"]["file"],
        json!({"type": "string", "contentMediaType": "application/octet-stream"})
    );
    assert_eq!(
        schemas["EncodedMessage"]["properties"]["payload"],
        json!({
            "type": "string",
            "contentMediaType": "application/json",
            "contentSchema": {"$ref": "#/components/schemas/Tick"}
        })
    );
}

#[test]
fn empty_components_are_omitted_when_only_item_schemas_were_registered() {
    let spec = Gotcha::new()
        .openapi_version(OpenApiVersion::V3_1)
        .get("/streams/chat", chat_events)
        .into_openapi();
    assert_eq!(spec.openapi, "3.1.0");
    assert!(spec.components.is_none(), "no empty components object should remain");
    assert!(openapi_3_1_validator().is_valid(&serde_json::to_value(&spec).unwrap()));
}

#[tokio::test]
async fn served_openapi_json_and_into_openapi_and_trait_agree() {
    struct VersionedApp(OpenApiVersion);

    impl GotchaApp for VersionedApp {
        type State = ();
        type Config = EmptyConfig;

        async fn state(&self, _: &ConfigWrapper<EmptyConfig>) -> GotchaResult<()> {
            Ok(())
        }

        fn openapi_endpoints(&self) -> Option<OpenApiEndpoints> {
            Some(OpenApiEndpoints {
                redoc_path: Some("/redoc".into()),
                ..Default::default()
            })
        }

        fn openapi_version(&self) -> OpenApiVersion {
            self.0
        }

        fn routes(&self, router: GotchaRouter<GotchaContext<(), EmptyConfig>>) -> GotchaRouter<GotchaContext<(), EmptyConfig>> {
            router.get("/streams/chat", chat_events).get("/items/{id}", get_item)
        }
    }

    for version in [OpenApiVersion::V3_2, OpenApiVersion::V3_1] {
        let builder_app = || {
            Gotcha::from_state(())
                .openapi_endpoints(Some(OpenApiEndpoints {
                    redoc_path: Some("/redoc".into()),
                    ..Default::default()
                }))
                .openapi_version(version)
                .get("/streams/chat", chat_events)
                .get("/items/{id}", get_item)
        };
        let trait_app = VersionedApp(version);

        let exported_builder = serde_json::to_vec(&builder_app().into_openapi()).unwrap();
        let exported_trait = serde_json::to_vec(&trait_app.openapi_document()).unwrap();
        assert_eq!(exported_builder, exported_trait, "builder and trait export must match for {version}");

        let builder_router = builder_app()
            .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
            .unwrap();
        let trait_router = trait_app
            .build_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
            .await
            .unwrap();

        for router in [builder_router, trait_router] {
            let (status, body) = fetch_body(&router, "/openapi.json").await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body, exported_builder, "served /openapi.json must match into_openapi() for {version}");

            let (redoc_status, redoc_html) = fetch_body(&router, "/redoc").await;
            assert_eq!(redoc_status, StatusCode::OK);
            assert!(String::from_utf8(redoc_html).unwrap().contains("spec-url='/openapi.json'"));
        }
    }
}

#[test]
fn parent_version_wins_over_nested_and_merged_routers_and_transforms_run_after() {
    let child_3_1 = GotchaRouter::<GotchaContext<gotcha::EmptyState, EmptyConfig>>::default()
        .openapi_version(OpenApiVersion::V3_1)
        .get("/chat", chat_events);
    let merged_3_2 = GotchaRouter::<GotchaContext<gotcha::EmptyState, EmptyConfig>>::default()
        .openapi_version(OpenApiVersion::V3_2)
        .get("/ticks", tick_events);

    // Parent defaults to 3.2: child's V3_1 does not downgrade the parent document.
    let parent_default = Gotcha::new().nest("/api", child_3_1).into_openapi();
    assert_eq!(parent_default.openapi, "3.2.0");
    assert!(
        serde_json::to_value(&parent_default).unwrap()["paths"]["/api/chat"]["get"]["responses"]["200"]["content"]["text/event-stream"]
            .get("itemSchema")
            .is_some()
    );

    // Parent selects 3.1 (last call wins): merged child's V3_2 does not override it.
    let parent_3_1 = Gotcha::new()
        .openapi_version(OpenApiVersion::V3_2)
        .openapi_version(OpenApiVersion::V3_1)
        .merge(merged_3_2)
        .openapi(|mut spec| {
            // Transforms observe the target version string ("3.1.0"), and any 3.2-only fields
            // they introduce are stripped afterwards when targeting 3.1.
            assert_eq!(spec.openapi, "3.1.0");
            spec.extras = Some(BTreeMap::from([
                ("$self".into(), json!("https://example.com/openapi.json")),
                ("x-retained-event".into(), json!({"$ref": "#/components/schemas/TickEvent"})),
            ]));
            // Inject a transform-only component referenced only by a transform-added itemSchema,
            // plus nested `discriminator.defaultMapping` and `xml.nodeType`.
            let schemas = spec.components.get_or_insert_default().schemas.get_or_insert_with(BTreeMap::new);
            schemas.insert(
                "TransformOnlyItem".into(),
                Schema {
                    _type: Some("object".into()),
                    ..Schema::default()
                }
                .into(),
            );
            schemas.insert(
                "TransformXmlModel".into(),
                Schema {
                    _type: Some("object".into()),
                    extras: BTreeMap::from([
                        ("xml".into(), json!({"name": "root", "nodeType": "element"})),
                        (
                            "properties".into(),
                            json!({
                                "kind": {
                                    "type": "object",
                                    "discriminator": {
                                        "propertyName": "type",
                                        "defaultMapping": "#/components/schemas/Tick"
                                    },
                                    "xml": {"name": "kind", "nodeType": "attribute"}
                                }
                            }),
                        ),
                    ]),
                    ..Schema::default()
                }
                .into(),
            );
            let gotcha::oas::Referenceable::Data(resp) = spec
                .paths
                .get_mut("/ticks")
                .unwrap()
                .get
                .as_mut()
                .unwrap()
                .responses
                .data
                .get_mut("200")
                .unwrap()
            else {
                panic!("expected inline 200 response");
            };
            resp.content.as_mut().unwrap().insert(
                "application/x-ndjson".into(),
                gotcha::oas::MediaType {
                    schema: None,
                    item_schema: Some(Schema::reference("#/components/schemas/TransformOnlyItem").into()),
                    example: None,
                    examples: None,
                    encoding: None,
                },
            );
            spec
        })
        .into_openapi();

    let value = serde_json::to_value(&parent_3_1).unwrap();
    assert_eq!(value["openapi"], "3.1.0");
    assert!(value.get("$self").is_none(), "transform-added $self must be stripped in 3.1");
    assert!(value["paths"]["/ticks"]["get"]["responses"]["200"]["content"]["text/event-stream"]
        .get("itemSchema")
        .is_none());
    assert!(
        value["paths"]["/ticks"]["get"]["responses"]["200"]["content"]["application/x-ndjson"]
            .get("itemSchema")
            .is_none(),
        "transform-added itemSchema must be stripped in 3.1"
    );
    assert!(
        value["components"]["schemas"].get("TransformOnlyItem").is_none(),
        "component referenced only by stripped transform itemSchema must be pruned"
    );
    assert_eq!(value["components"]["schemas"]["TransformXmlModel"]["xml"], json!({"name": "root"}));
    assert_eq!(
        value["components"]["schemas"]["TransformXmlModel"]["properties"]["kind"]["discriminator"],
        json!({"propertyName": "type"})
    );
    assert_eq!(
        value["components"]["schemas"]["TransformXmlModel"]["properties"]["kind"]["xml"],
        json!({"name": "kind"})
    );
    assert!(value["components"]["schemas"].get("TickEvent").is_some());
    assert!(value["components"]["schemas"].get("Tick").is_some());
    assert_no_dangling_refs(&value);
    let errors: Vec<String> = openapi_3_1_validator().iter_errors(&value).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "OpenAPI 3.1.0 validation failed:\n{}", errors.join("\n"));
}

#[test]
fn v3_1_pruning_never_leaves_dangling_refs_or_drops_intentionally_registered_schemas() {
    let validator = openapi_3_1_validator();

    // (a) Overridden inferred response `ChatHistory` references `ChatSseEvent`, which is also
    // used as an SSE `item`. Verify both route orders keep `ChatHistory` AND `ChatSseEvent`.
    for spec in [
        Gotcha::new()
            .openapi_version(OpenApiVersion::V3_1)
            .get("/history", overridden_history)
            .get("/streams/chat", chat_events)
            .into_openapi(),
        Gotcha::new()
            .openapi_version(OpenApiVersion::V3_1)
            .get("/streams/chat", chat_events)
            .get("/history", overridden_history)
            .into_openapi(),
    ] {
        let value = serde_json::to_value(&spec).unwrap();
        let schemas = value["components"]["schemas"].as_object().unwrap();
        assert!(schemas.contains_key("WireSummary"));
        assert!(schemas.contains_key("ChatHistory"));
        assert!(
            schemas.contains_key("ChatSseEvent"),
            "referenced by retained ChatHistory; must not leave dangling $ref"
        );
        assert_no_dangling_refs(&value);
        assert!(validator.is_valid(&value));
    }

    // (b) A schema registered on purpose by a custom `Responsible` (`WsCodegenEvent`) stays even
    // when another route also uses it as an SSE `item`, regardless of route registration order.
    for spec in [
        Gotcha::new()
            .openapi_version(OpenApiVersion::V3_1)
            .get("/ws", ws_contract)
            .get("/ws/stream", ws_sse_mirror)
            .into_openapi(),
        Gotcha::new()
            .openapi_version(OpenApiVersion::V3_1)
            .get("/ws/stream", ws_sse_mirror)
            .get("/ws", ws_contract)
            .into_openapi(),
    ] {
        let value = serde_json::to_value(&spec).unwrap();
        let schemas = value["components"]["schemas"].as_object().unwrap();
        assert!(schemas.contains_key("WsCodegenEvent"), "intentionally registered schema must stay in 3.1");
        assert_no_dangling_refs(&value);
        assert!(validator.is_valid(&value));
    }

    // (c) A retained component added by a `.openapi(..)` transform that references an item-only
    // schema (`StreamRecord`) keeps `StreamRecord` alive so no dangling `$ref` is left behind.
    let spec = Gotcha::new()
        .openapi_version(OpenApiVersion::V3_1)
        .get("/streams/records", ndjson_records)
        .openapi(|mut spec| {
            spec.components.get_or_insert_default().schemas.get_or_insert_with(BTreeMap::new).insert(
                "ClientArchive".into(),
                Schema {
                    _type: Some("object".into()),
                    extras: BTreeMap::from([(
                        "properties".into(),
                        json!({"records": {"type": "array", "items": {"$ref": "#/components/schemas/StreamRecord"}}}),
                    )]),
                    ..Schema::default()
                }
                .into(),
            );
            spec
        })
        .into_openapi();
    let value = serde_json::to_value(&spec).unwrap();
    let schemas = value["components"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("ClientArchive"));
    assert!(schemas.contains_key("StreamRecord"), "referenced by retained transform component ClientArchive");
    assert_no_dangling_refs(&value);
    assert!(validator.is_valid(&value));
}
