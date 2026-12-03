//! OpenAPI output version selection and OpenAPI 3.2 → 3.1 downgrade helpers.
//!
//! Maintenance note: the downgrade traversal below covers every OpenAPI 3.2-only field modeled by
//! `oas 0.3` (plus JSON Schema extras such as root `$self`, `discriminator.defaultMapping`, and
//! `xml.nodeType`). When upgrading `oas` to `0.4+` (which adds typed fields for more 3.2
//! constructs), audit and extend `downgrade_*` accordingly.

use std::collections::BTreeSet;
use std::fmt;

use oas::{Callback, Header, MediaType, OpenAPIV3, Operation, Parameter, PathItem, Referenceable, RequestBody, Response, SchemaValue};
use serde_json::Value;

use super::collect_schema_references;

/// Target OpenAPI Specification version for generated documents.
///
/// Generated documents default to [`OpenApiVersion::V3_2`] (`"3.2.0"`). Select
/// [`OpenApiVersion::V3_1`] (`"3.1.0"`) when downstream consumers — such as bundled Redoc or
/// validators that only accept OpenAPI 3.1 — require a 3.1 document.
///
/// This enum is `#[non_exhaustive]` so future specification versions can be added without a
/// breaking change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OpenApiVersion {
    /// OpenAPI 3.1.0 (`"3.1.0"`).
    ///
    /// Keeps JSON Schema Draft 2020-12 constructs shared by 3.1 and 3.2 — including `anyOf`
    /// nullability, numeric exclusive bounds, schema `examples`, `$ref` siblings, `prefixItems`,
    /// `unevaluatedProperties`, and `contentMediaType` / `contentEncoding` / `contentSchema` —
    /// and omits OpenAPI 3.2-only fields (`MediaType::itemSchema`, root `$self`,
    /// `discriminator.defaultMapping`, and `xml.nodeType`), including fields introduced by
    /// `.openapi(..)` transforms. Component schemas registered only for omitted `itemSchema`
    /// entries are pruned unless referenced elsewhere in the final document.
    V3_1,
    /// OpenAPI 3.2.0 (`"3.2.0"`), the default.
    #[default]
    V3_2,
}

impl OpenApiVersion {
    /// The semantic version string written to the document's `openapi` field.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V3_1 => "3.1.0",
            Self::V3_2 => "3.2.0",
        }
    }
}

impl fmt::Display for OpenApiVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Apply `version` to `spec`, omitting OpenAPI 3.2-only fields when targeting 3.1.
///
/// Runs after user `.openapi(..)` transforms so 3.2-only fields introduced by either Gotcha or a
/// transform (`$self`, `MediaType.itemSchema`, `discriminator.defaultMapping`, `xml.nodeType`) are
/// stripped before final schema pruning. Any component schema names referenced by omitted
/// `itemSchema` entries are recorded in `dropped_items` so [`super::drop_removed_response_schemas`]
/// can prune item-only components that nothing else in the final document references.
pub(crate) fn apply_version(spec: &mut OpenAPIV3, version: OpenApiVersion, dropped_items: &mut BTreeSet<String>) {
    match version {
        OpenApiVersion::V3_2 => {}
        OpenApiVersion::V3_1 => {
            spec.openapi = version.as_str().to_owned();
            downgrade_to_3_1(spec, dropped_items);
        }
    }
}

fn downgrade_to_3_1(spec: &mut OpenAPIV3, dropped: &mut BTreeSet<String>) {
    if let Some(extras) = &mut spec.extras {
        // `$self` was introduced in OpenAPI 3.2.0 and is disallowed in OpenAPI 3.1.0.
        extras.remove("$self");
        if extras.is_empty() {
            spec.extras = None;
        }
    }

    for path_item in spec.paths.values_mut() {
        downgrade_path_item(path_item, dropped);
    }

    if let Some(components) = &mut spec.components {
        if let Some(schemas) = &mut components.schemas {
            for schema in schemas.values_mut() {
                downgrade_schema_value(schema);
            }
        }
        if let Some(responses) = &mut components.responses {
            for response in responses.values_mut() {
                if let Referenceable::Data(response) = response {
                    downgrade_response(response, dropped);
                }
            }
        }
        if let Some(parameters) = &mut components.parameters {
            for parameter in parameters.values_mut() {
                if let Referenceable::Data(parameter) = parameter {
                    downgrade_parameter(parameter, dropped);
                }
            }
        }
        if let Some(request_bodies) = &mut components.request_bodies {
            for body in request_bodies.values_mut() {
                if let Referenceable::Data(body) = body {
                    downgrade_request_body(body, dropped);
                }
            }
        }
        if let Some(headers) = &mut components.headers {
            for header in headers.values_mut() {
                if let Referenceable::Data(header) = header {
                    downgrade_header(header, dropped);
                }
            }
        }
        if let Some(callbacks) = &mut components.callbacks {
            for callback in callbacks.values_mut() {
                if let Referenceable::Data(callback) = callback {
                    downgrade_callback(callback, dropped);
                }
            }
        }
    }
}

fn downgrade_path_item(path_item: &mut PathItem, dropped: &mut BTreeSet<String>) {
    if let Some(parameters) = &mut path_item.parameters {
        for parameter in parameters {
            if let Referenceable::Data(parameter) = parameter {
                downgrade_parameter(parameter, dropped);
            }
        }
    }
    for operation in [
        &mut path_item.get,
        &mut path_item.put,
        &mut path_item.post,
        &mut path_item.delete,
        &mut path_item.options,
        &mut path_item.head,
        &mut path_item.patch,
        &mut path_item.trace,
    ]
    .into_iter()
    .flatten()
    {
        downgrade_operation(operation, dropped);
    }
}

fn downgrade_operation(operation: &mut Operation, dropped: &mut BTreeSet<String>) {
    if let Some(parameters) = &mut operation.parameters {
        for parameter in parameters {
            if let Referenceable::Data(parameter) = parameter {
                downgrade_parameter(parameter, dropped);
            }
        }
    }
    if let Some(Referenceable::Data(body)) = &mut operation.request_body {
        downgrade_request_body(body, dropped);
    }
    if let Some(Referenceable::Data(response)) = &mut operation.responses.default {
        downgrade_response(response, dropped);
    }
    for response in operation.responses.data.values_mut() {
        if let Referenceable::Data(response) = response {
            downgrade_response(response, dropped);
        }
    }
    if let Some(callbacks) = &mut operation.callbacks {
        for callback in callbacks.values_mut() {
            if let Referenceable::Data(callback) = callback {
                downgrade_callback(callback, dropped);
            }
        }
    }
}

fn downgrade_callback(callback: &mut Callback, dropped: &mut BTreeSet<String>) {
    for path_item in callback.data.values_mut() {
        downgrade_path_item(path_item, dropped);
    }
}

fn downgrade_parameter(parameter: &mut Parameter, dropped: &mut BTreeSet<String>) {
    if let Some(schema) = &mut parameter.schema {
        downgrade_schema_value(schema);
    }
    if let Some(content) = &mut parameter.content {
        for media in content.values_mut() {
            downgrade_media_type(media, dropped);
        }
    }
}

fn downgrade_request_body(body: &mut RequestBody, dropped: &mut BTreeSet<String>) {
    for media in body.content.values_mut() {
        downgrade_media_type(media, dropped);
    }
}

fn downgrade_response(response: &mut Response, dropped: &mut BTreeSet<String>) {
    if let Some(headers) = &mut response.headers {
        for header in headers.values_mut() {
            if let Referenceable::Data(header) = header {
                downgrade_header(header, dropped);
            }
        }
    }
    if let Some(content) = &mut response.content {
        for media in content.values_mut() {
            downgrade_media_type(media, dropped);
        }
    }
}

fn downgrade_header(header: &mut Header, dropped: &mut BTreeSet<String>) {
    if let Some(schema) = &mut header.schema {
        downgrade_schema_value(schema);
    }
    if let Some(content) = &mut header.content {
        for media in content.values_mut() {
            downgrade_media_type(media, dropped);
        }
    }
}

fn downgrade_media_type(media: &mut MediaType, dropped: &mut BTreeSet<String>) {
    // `itemSchema` was introduced in OpenAPI 3.2.0 and is rejected by the OpenAPI 3.1.0 schema.
    // Omit it rather than promoting it to `schema`, because an item schema describes one parsed
    // stream item rather than the complete HTTP body.
    if let Some(item_schema) = media.item_schema.take() {
        let mut refs = Vec::new();
        collect_schema_references(&serde_json::to_value(&item_schema).expect("itemSchema is serializable"), &mut refs);
        dropped.extend(refs);
    }
    if let Some(schema) = &mut media.schema {
        downgrade_schema_value(schema);
    }
    if let Some(encodings) = &mut media.encoding {
        for encoding in encodings.values_mut() {
            if let Some(headers) = &mut encoding.headers {
                for header in headers.values_mut() {
                    if let Referenceable::Data(header) = header {
                        downgrade_header(header, dropped);
                    }
                }
            }
        }
    }
}

fn downgrade_schema_value(value: &mut SchemaValue) {
    let Some(schema) = value.as_object_mut() else {
        return;
    };
    if let Some(content_schema) = &mut schema.content_schema {
        downgrade_schema_value(content_schema);
    }
    if let Some(Value::Object(discriminator)) = schema.extras.get_mut("discriminator") {
        // `discriminator.defaultMapping` was introduced in OpenAPI 3.2.0.
        discriminator.remove("defaultMapping");
    }
    if let Some(Value::Object(xml)) = schema.extras.get_mut("xml") {
        // `xml.nodeType` was introduced in OpenAPI 3.2.0.
        xml.remove("nodeType");
    }
    for (key, child) in &mut schema.extras {
        if matches!(key.as_str(), "discriminator" | "xml") {
            continue;
        }
        downgrade_schema_extra(key, child);
    }
}

fn downgrade_schema_extra(key: &str, value: &mut Value) {
    match key {
        "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
            if let Value::Object(map) = value {
                for subschema in map.values_mut() {
                    downgrade_schema_json(subschema);
                }
            }
        }
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
            if let Value::Array(items) = value {
                for subschema in items {
                    downgrade_schema_json(subschema);
                }
            }
        }
        "items"
        | "additionalProperties"
        | "unevaluatedProperties"
        | "unevaluatedItems"
        | "not"
        | "if"
        | "then"
        | "else"
        | "contains"
        | "propertyNames"
        | "contentSchema" => {
            downgrade_schema_json(value);
        }
        _ => {}
    }
}

fn downgrade_schema_json(value: &mut Value) {
    let Value::Object(object) = value else {
        return;
    };
    if let Some(Value::Object(discriminator)) = object.get_mut("discriminator") {
        discriminator.remove("defaultMapping");
    }
    if let Some(Value::Object(xml)) = object.get_mut("xml") {
        xml.remove("nodeType");
    }
    for (key, child) in object.iter_mut() {
        if matches!(key.as_str(), "discriminator" | "xml") {
            continue;
        }
        downgrade_schema_extra(key, child);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use oas::{Components, Schema};
    use serde_json::json;

    use super::*;

    #[test]
    fn default_version_is_3_2_and_displays_semver() {
        assert_eq!(OpenApiVersion::default(), OpenApiVersion::V3_2);
        assert_eq!(OpenApiVersion::V3_2.as_str(), "3.2.0");
        assert_eq!(OpenApiVersion::V3_1.as_str(), "3.1.0");
        assert_eq!(OpenApiVersion::V3_2.to_string(), "3.2.0");
        assert_eq!(OpenApiVersion::V3_1.to_string(), "3.1.0");
    }

    #[test]
    fn downgrade_strips_3_2_only_fields_and_preserves_3_1_keywords() {
        let mut spec = OpenAPIV3 {
            openapi: "3.2.0".into(),
            info: crate::openapi::default_info(),
            servers: None,
            paths: BTreeMap::from([(
                "/stream".into(),
                PathItem {
                    get: Some(Operation {
                        responses: oas::Responses {
                            default: None,
                            data: BTreeMap::from([(
                                "200".into(),
                                Referenceable::Data(Response {
                                    description: "stream".into(),
                                    headers: None,
                                    content: Some(BTreeMap::from([(
                                        "text/event-stream".into(),
                                        MediaType {
                                            schema: None,
                                            item_schema: Some(Schema::reference("#/components/schemas/StreamEvent").into()),
                                            example: None,
                                            examples: None,
                                            encoding: None,
                                        },
                                    )])),
                                    links: None,
                                }),
                            )]),
                        },
                        ..Operation::new(oas::Responses::new())
                    }),
                    ..PathItem::new()
                },
            )]),
            components: Some(Components {
                schemas: Some(BTreeMap::from([
                    (
                        "StreamEvent".into(),
                        Schema {
                            _type: Some("object".into()),
                            ..Schema::default()
                        }
                        .into(),
                    ),
                    (
                        "BinaryPayload".into(),
                        Schema {
                            _type: Some("string".into()),
                            content_media_type: Some("application/octet-stream".into()),
                            content_encoding: Some("base64".into()),
                            content_schema: Some(Box::new(Schema::object().into())),
                            extras: BTreeMap::from([
                                (
                                    "discriminator".into(),
                                    json!({"propertyName": "kind", "defaultMapping": "#/components/schemas/Fallback"}),
                                ),
                                ("xml".into(), json!({"name": "payload", "nodeType": "element"})),
                                (
                                    "properties".into(),
                                    json!({
                                        "nested": {
                                            "type": "object",
                                            "discriminator": {"propertyName": "variant", "defaultMapping": "#/components/schemas/Default"},
                                            "xml": {"name": "nested", "nodeType": "attribute"}
                                        }
                                    }),
                                ),
                            ]),
                            ..Schema::default()
                        }
                        .into(),
                    ),
                ])),
                ..Components::default()
            }),
            security: None,
            tags: None,
            external_docs: None,
            extras: Some(BTreeMap::from([
                ("$self".into(), json!("https://example.com/openapi.json")),
                ("x-keep".into(), json!(true)),
            ])),
        };

        let mut dropped = BTreeSet::new();
        apply_version(&mut spec, OpenApiVersion::V3_1, &mut dropped);

        assert_eq!(spec.openapi, "3.1.0");
        assert!(dropped.contains("StreamEvent"));

        let value = serde_json::to_value(&spec).unwrap();
        assert!(value.get("$self").is_none());
        assert_eq!(value["x-keep"], json!(true));

        let media = &value["paths"]["/stream"]["get"]["responses"]["200"]["content"]["text/event-stream"];
        assert!(media.get("itemSchema").is_none());
        assert!(media.get("schema").is_none());

        let payload = &value["components"]["schemas"]["BinaryPayload"];
        assert_eq!(payload["contentMediaType"], "application/octet-stream");
        assert_eq!(payload["contentEncoding"], "base64");
        assert_eq!(payload["contentSchema"], json!({"type": "object"}));
        assert_eq!(payload["discriminator"], json!({"propertyName": "kind"}));
        assert_eq!(payload["xml"], json!({"name": "payload"}));
        assert_eq!(payload["properties"]["nested"]["discriminator"], json!({"propertyName": "variant"}));
        assert_eq!(payload["properties"]["nested"]["xml"], json!({"name": "nested"}));
    }
}
