//! Collect named schemas by Rust type identity and resolve their public component names.
//!
//! A collection scope prevents recursive expansion. Names are assigned only after every type
//! is known, so collisions cannot make the result depend on registration order.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;

use convert_case::{Case, Casing};
use oas::{Schema, SchemaValue};
use serde_json::Value;

use crate::{EnhancedSchema, Schematic};

thread_local! {
    static ACTIVE: RefCell<Option<Registry>> = const { RefCell::new(None) };
    /// The calls [`unless_reentered`] is running.
    static RUNNING: RefCell<BTreeSet<(&'static str, &'static str)>> = const { RefCell::new(BTreeSet::new()) };
    /// Whether [`probing`] is looking into a value.
    static PROBING: Cell<bool> = const { Cell::new(false) };
    /// Identities [`mark_dropped_response`] recorded in the active collection scope.
    static DROPPED: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
    /// Whether the active collection scope is currently building an OpenAPI 3.2 `itemSchema`.
    static IN_ITEM_SCHEMA: Cell<bool> = const { Cell::new(false) };
}

#[derive(Default)]
struct Registry {
    entries: BTreeMap<String, Entry>,
}

struct Entry {
    preferred: String,
    module: String,
    explicit: bool,
    registered_outside_item: bool,
    schema: Option<Schema>,
}

/// Values containing schema references that must be finalized after collection.
///
/// Implement this for custom collection results by forwarding to their schema-bearing fields.
/// Non-schema data does not need to be serialized or traversed.
pub trait SchemaReferences {
    /// Replace the temporary reference URIs in `names` with their final component URIs.
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>);
}

impl SchemaReferences for () {
    fn resolve_schema_references(&mut self, _: &BTreeMap<String, String>) {}
}

impl<T: SchemaReferences> SchemaReferences for Vec<T> {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        for value in self {
            value.resolve_schema_references(names);
        }
    }
}

impl SchemaReferences for EnhancedSchema {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        self.schema.resolve_schema_references(names);
    }
}

impl SchemaReferences for Schema {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        let mut value = self.to_value();
        resolve_json(&mut value, names, true);
        *self = serde_json::from_value(value).expect("reference replacement preserves schema structure");
    }
}

impl SchemaReferences for SchemaValue {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        if let Some(schema) = self.as_object_mut() {
            schema.resolve_schema_references(names);
        }
    }
}

fn resolve_document<T: serde::Serialize + serde::de::DeserializeOwned>(value: &mut T, names: &BTreeMap<String, String>) {
    let mut document = serde_json::to_value(&*value).expect("OpenAPI value is serializable");
    resolve_json(&mut document, names, false);
    *value = serde_json::from_value(document).expect("reference replacement preserves OpenAPI structure");
}

impl SchemaReferences for oas::Operation {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        resolve_document(self, names);
    }
}
impl SchemaReferences for oas::Parameter {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        resolve_document(self, names);
    }
}
impl SchemaReferences for oas::RequestBody {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        resolve_document(self, names);
    }
}

impl<K: Eq + Hash, V: SchemaReferences> SchemaReferences for HashMap<K, V> {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        for value in self.values_mut() {
            value.resolve_schema_references(names);
        }
    }
}
impl<K: Ord, V: SchemaReferences> SchemaReferences for BTreeMap<K, V> {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        for value in self.values_mut() {
            value.resolve_schema_references(names);
        }
    }
}

#[cfg(feature = "axum")]
impl<L: SchemaReferences, R: SchemaReferences> SchemaReferences for either::Either<L, R> {
    fn resolve_schema_references(&mut self, names: &BTreeMap<String, String>) {
        match self {
            Self::Left(value) => value.resolve_schema_references(names),
            Self::Right(value) => value.resolve_schema_references(names),
        }
    }
}

// Only reference-bearing document/schema fields are traversed. In particular examples/defaults
// are application data, and a property named "example" is still a schema, not an annotation.
fn resolve_json(value: &mut Value, names: &BTreeMap<String, String>, schema: bool) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(|v| resolve_json(v, names, schema)),
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref") {
                if let Some(name) = names.get(reference) {
                    *reference = name.clone();
                }
            }
            for (key, child) in object {
                if key.starts_with("x-") || matches!(key.as_str(), "example" | "examples") || (schema && matches!(key.as_str(), "default" | "enum" | "const")) {
                    continue;
                }
                if schema && matches!(key.as_str(), "properties" | "patternProperties" | "$defs" | "definitions") {
                    if let Value::Object(properties) = child {
                        for property in properties.values_mut() {
                            resolve_json(property, names, true);
                        }
                    }
                } else if schema && key == "discriminator" {
                    if let Some(Value::Object(mapping)) = child.get_mut("mapping") {
                        for reference in mapping.values_mut() {
                            if let Some(name) = reference.as_str().and_then(|s| names.get(s)) {
                                *reference = Value::String(name.clone());
                            }
                        }
                    }
                } else {
                    resolve_json(child, names, schema || matches!(key.as_str(), "schema" | "itemSchema" | "contentSchema"));
                }
            }
        }
        _ => {}
    }
}

/// Run `call`, or return the default when the same `method` of `T` is reached again from inside it.
///
/// A type documented as a proxy can be contained in that proxy, and most of its methods do not pass
/// through what ends the recursion of a component. The first call already says what is on the wire.
#[doc(hidden)]
pub fn unless_reentered<T: ?Sized, R: Default>(method: &'static str, call: impl FnOnce() -> R) -> R {
    struct Finish((&'static str, &'static str));
    impl Drop for Finish {
        fn drop(&mut self) {
            RUNNING.with(|running| running.borrow_mut().remove(&self.0));
        }
    }
    let key = (std::any::type_name::<T>(), method);
    if !RUNNING.with(|running| running.borrow_mut().insert(key)) {
        return R::default();
    }
    let _finish = Finish(key);
    call()
}

fn reference(name: &str) -> String {
    format!("#/components/schemas/{name}")
}

/// Prefix of the reference a type carries before [`collect`] assigns its component name.
const TEMPORARY_REFERENCE_PREFIX: &str = "gotcha:rust-type:";

fn temporary_reference(identity: &str) -> String {
    // Outside the component namespace until finalized; never emitted in the assembled spec.
    format!("{TEMPORARY_REFERENCE_PREFIX}{identity}")
}

/// Record the schemas a response gotcha is about to remove references.
///
/// The `#[api(drop_default)]` expansion calls this with the inferred `default` response before
/// dropping it. Inside a collection scope, [`collect_with_dropped`] resolves the recorded
/// identities to component names, so document assembly can remove those components when nothing
/// else in the final document references them.
#[doc(hidden)]
pub fn mark_dropped_response(value: &impl serde::Serialize) {
    let Ok(value) = serde_json::to_value(value) else { return };
    let mut identities = Vec::new();
    identities_in(&value, &mut identities);
    DROPPED.with(|dropped| dropped.borrow_mut().extend(identities));
}

/// Collect schemas, finalize names, and rewrite references in both `f`'s result and components.
///
/// Nested scopes and unwinding restore the enclosing scope. Types registered more than once
/// are built only once. Custom result types implement [`SchemaReferences`].
pub fn collect<R: SchemaReferences>(f: impl FnOnce() -> R) -> (R, BTreeMap<String, Schema>) {
    let (result, schemas, _) = collect_with_dropped(f);
    (result, schemas)
}

/// Run `f` while marking newly registered schemas as originating from an OpenAPI 3.2 `itemSchema`.
///
/// Schemas that are also registered outside `itemSchema` (for example by another route, an
/// overridden inferred response, or a custom `Responsible` registering types for client codegen)
/// are marked `registered_outside_item` regardless of registration order, so 3.1 downgrades never
/// prune intentionally retained schemas.
pub(crate) fn in_item_schema<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_ITEM_SCHEMA.set(self.0);
        }
    }
    let _restore = Restore(IN_ITEM_SCHEMA.replace(true));
    f()
}

/// Like [`collect`], also returning the component names of the schemas responses marked with
/// [`mark_dropped_response`] referenced.
///
/// Names are resolved after the registry assigns them, so the caller gets final `components`
/// keys. Nested scopes discard their own records, exactly as they discard their schemas.
#[doc(hidden)]
pub fn collect_with_dropped<R: SchemaReferences>(f: impl FnOnce() -> R) -> (R, BTreeMap<String, Schema>, BTreeSet<String>) {
    let (result, schemas, dropped, _) = collect_with_tracking(f);
    (result, schemas, dropped)
}

/// Like [`collect_with_dropped`], also returning the component names of schemas registered outside
/// any `itemSchema` scope.
///
/// Used by OpenAPI 3.1 downgrade pruning so schemas registered on purpose (such as by custom
/// `Responsible` implementations) are kept even when also used as an `itemSchema`.
#[doc(hidden)]
pub fn collect_with_tracking<R: SchemaReferences>(f: impl FnOnce() -> R) -> (R, BTreeMap<String, Schema>, BTreeSet<String>, BTreeSet<String>) {
    struct Restore(Option<Registry>, BTreeSet<String>, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|active| *active.borrow_mut() = self.0.take());
            DROPPED.with(|dropped| *dropped.borrow_mut() = std::mem::take(&mut self.1));
            IN_ITEM_SCHEMA.set(self.2);
        }
    }
    let previous_dropped = DROPPED.with(|dropped| std::mem::take(&mut *dropped.borrow_mut()));
    let previous_in_item = IN_ITEM_SCHEMA.replace(false);
    let _restore = Restore(
        ACTIVE.with(|active| active.borrow_mut().replace(Registry::default())),
        previous_dropped,
        previous_in_item,
    );
    let mut result = f();
    let registry = ACTIVE.with(|active| active.borrow_mut().take()).expect("active collection");
    let names = registry.names();
    let dropped = DROPPED.with(|dropped| dropped.borrow().iter().filter_map(|identity| names.get(identity).cloned()).collect());
    let registered_outside_item = registry
        .entries
        .iter()
        .filter(|(_, entry)| entry.registered_outside_item)
        .map(|(identity, _)| names[identity].clone())
        .collect();
    let references = names.iter().map(|(identity, name)| (temporary_reference(identity), reference(name))).collect();
    result.resolve_schema_references(&references);
    let schemas = registry
        .entries
        .into_iter()
        .map(|(identity, entry)| {
            let mut schema = entry.schema.expect("schema construction completed");
            schema.resolve_schema_references(&references);
            (names[&identity].clone(), schema)
        })
        .collect();
    (result, schemas, dropped, registered_outside_item)
}

/// The identities the active collection scope held at one point.
pub(crate) struct Checkpoint(Option<BTreeSet<String>>);

/// Remember the schemas the active collection scope already holds.
///
/// Outside a collection scope schemas are built inline and there is nothing to roll back.
pub(crate) fn checkpoint() -> Checkpoint {
    Checkpoint(ACTIVE.with(|active| active.borrow().as_ref().map(|registry| registry.entries.keys().cloned().collect())))
}

/// Drop every schema registered since `checkpoint` that `value` does not reference, directly or
/// through another schema.
///
/// A crate that builds more responses than it documents (the `#[api(errors(STATUS = "..."))]`
/// shorthand builds the error type's whole contract and keeps one entry) uses this to avoid
/// registering components the emitted document never references. Entries that existed at the
/// checkpoint stay: something else in the document may already use them.
pub(crate) fn discard_unreferenced(checkpoint: Checkpoint, value: &impl serde::Serialize) {
    let Some(existing) = checkpoint.0 else {
        return;
    };
    let Ok(value) = serde_json::to_value(value) else {
        return;
    };
    let mut pending = Vec::new();
    identities_in(&value, &mut pending);
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(registry) = active.as_mut() else {
            return;
        };
        let mut reachable = BTreeSet::new();
        while let Some(identity) = pending.pop() {
            if !reachable.insert(identity.clone()) {
                continue;
            }
            let Some(schema) = registry.entries.get(&identity).and_then(|entry| entry.schema.as_ref()) else {
                continue;
            };
            let schema = serde_json::to_value(schema).expect("schema is serializable");
            identities_in(&schema, &mut pending);
        }
        registry
            .entries
            .retain(|identity, _| existing.contains(identity) || reachable.contains(identity));
    });
}

/// Collect the type identities `value` refers to through temporary references.
fn identities_in(value: &serde_json::Value, into: &mut Vec<String>) {
    match value {
        serde_json::Value::String(reference) => {
            if let Some(identity) = reference.strip_prefix(TEMPORARY_REFERENCE_PREFIX) {
                into.push(identity.to_owned());
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| identities_in(item, into)),
        serde_json::Value::Object(fields) => fields.values().for_each(|field| identities_in(field, into)),
        _ => {}
    }
}

impl Registry {
    fn names(&self) -> BTreeMap<String, String> {
        let mut names: BTreeMap<_, _> = self.entries.iter().map(|(id, entry)| (id.clone(), entry.preferred.clone())).collect();
        let mut depth: BTreeMap<String, usize> = BTreeMap::new();
        let mut collisions = BTreeSet::new();
        loop {
            let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (id, name) in &names {
                groups.entry(name.clone()).or_default().push(id.clone());
            }
            let mut changed = false;
            for (name, ids) in groups.into_iter().filter(|(_, ids)| ids.len() > 1) {
                collisions.insert((name.clone(), ids.clone()));
                // A unique explicit name wins over generated names that happen to match it.
                let explicit: Vec<_> = ids
                    .iter()
                    .filter(|id| self.entries[*id].explicit && self.entries[*id].preferred == name)
                    .collect();
                let original: Vec<_> = ids.iter().filter(|id| self.entries[*id].preferred == name).collect();
                let reserved = if explicit.len() == 1 {
                    Some(explicit[0])
                } else if original.len() == 1 {
                    Some(original[0])
                } else {
                    None
                };
                for id in &ids {
                    if reserved == Some(id) {
                        continue;
                    }
                    let entry = &self.entries[id];
                    let level = depth.entry(id.clone()).or_default();
                    *level += 1;
                    let modules: Vec<_> = entry.module.split("::").filter(|s| !s.is_empty()).collect();
                    let candidate = if *level <= modules.len() {
                        format!("{}{}", modules[modules.len() - *level..].join("_").to_case(Case::Pascal), entry.preferred)
                    } else {
                        // PascalCase and generic shortening can themselves collide. The complete
                        // identity's bytes provide an injective, order-independent last resort.
                        let suffix: String = id.bytes().map(|b| format!("{b:02x}")).collect();
                        format!("{}_{suffix}{}", entry.preferred, "_".repeat(*level - modules.len() - 1))
                    };
                    names.insert(id.clone(), candidate);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for (name, ids) in collisions {
            let resolved: Vec<_> = ids.iter().map(|id| format!("{id} => {}", names[id])).collect();
            tracing::warn!(schema_name = %name, types = ?ids, resolved_names = ?resolved,
                "OpenAPI schema name collision; using distinct component names. Use #[schematic(name = \"...\")] to choose a unique public name");
        }
        names
    }
}

/// Register a custom schema whose explicit identity is its public name.
///
/// Derived implementations use [`schema_or_ref_for`] to distinguish Rust types. Handwritten
/// implementations should use that function too when separate types may share a display name.
pub fn schema_or_ref(name: &str, required: bool, build: impl FnOnce() -> EnhancedSchema) -> EnhancedSchema {
    register(&format!("legacy:{name}"), name.to_owned(), "", true, required, build)
}

/// Register a derived type by its full Rust type name, independently of its component name.
///
/// `name` is an explicit override when present. Otherwise generic arguments are included in
/// the preferred component name; module prefixes are added only when names collide.
#[doc(hidden)]
pub fn schema_or_ref_for<T: ?Sized>(name: Option<&str>, module: &str, required: bool, build: impl FnOnce() -> EnhancedSchema) -> EnhancedSchema {
    let identity = std::any::type_name::<T>();
    let preferred = name.map(str::to_owned).unwrap_or_else(|| short_type_name(identity));
    register(identity, preferred, module, name.is_some(), required, build)
}

/// Look into a value in a scope of its own, so that nothing it registers stays in the document.
///
/// What a probe builds is thrown away apart from its answer about the value itself, which the
/// branches of an enum flattened further inside do not change. So those branches stop at
/// [`unexamined_branch`], without a probe of their own. That also ends a value leading back to
/// itself through a flattened enum, and keeps the cost at one probe per branch of the document.
fn probing<R: SchemaReferences>(probe: impl FnOnce() -> R) -> (R, BTreeMap<String, Schema>) {
    struct Finish(bool);
    impl Drop for Finish {
        fn drop(&mut self) {
            PROBING.set(self.0);
        }
    }
    let _finish = Finish(PROBING.replace(true));
    collect(probe)
}

/// What a flattened enum's branch contributes to a probe further up: see [`probing`].
fn unexamined_branch() -> EnhancedSchema {
    EnhancedSchema {
        schema: Schema::default(),
        required: true,
    }
}

/// Whether nothing is left of a map's schema without its `additionalProperties`, so nothing in it
/// can refer to a scope thrown away or hold a branch a probe stopped at.
fn is_plain_map(schema: &Schema) -> bool {
    schema._ref.is_none() && schema.content_schema.is_none() && schema.extras.is_empty()
}

/// The schema of the value a newtype variant wraps, on a branch written without a tag.
///
/// A flattened enum's branch composes with the parent's fields, so a map's
/// A flattened enum's branch composes with the parent's fields, so a map's
/// `additionalProperties` cannot stay on it, and neither can `additionalProperties: false` on a
/// value with `deny_unknown_fields`, which a reference would bring along. A plain map, and a value
/// that closes, are probed in a scope of their own: a type would otherwise stay registered with
/// nothing left referencing it. Any other value with the keyword is hand-written and is built for
/// real, because the probe's answer may not stand alone.
#[doc(hidden)]
pub fn wrapped_value_schema<T: Schematic>(flattening: bool) -> EnhancedSchema {
    if flattening {
        if PROBING.get() {
            return unexamined_branch();
        }
        let (mut probe, components) = probing(T::generate_schema);
        let has_keyword = probe.schema.extras.remove("additionalProperties").is_some();
        if has_keyword && is_plain_map(&probe.schema) {
            return probe;
        }
        // Also without the root's keyword: what a hand-written value composes can still close it.
        if closes_object(&probe.schema.to_value(), &components, &mut BTreeSet::new()) {
            // Outside any probe, so the branches inside are opened too. A value reached again
            // through its own branches ends in its reference.
            if let Some(open) = unless_reentered::<T, _>("open_value_schema", || Some(open_value_schema::<T>())) {
                return open;
            }
        }
        let mut value = T::generate_schema();
        if has_keyword {
            value.schema.extras.remove("additionalProperties");
        }
        return value;
    }
    T::generate_schema()
}

/// Whether `schema` refuses properties it does not declare, through references and compositions
/// that apply to the same object.
fn closes_object(schema: &Value, components: &BTreeMap<String, Schema>, visited: &mut BTreeSet<String>) -> bool {
    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
        return true;
    }
    if let Some(name) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/components/schemas/"))
    {
        return visited.insert(name.to_owned())
            && components
                .get(name)
                .is_some_and(|component| closes_object(&component.to_value(), components, visited));
    }
    ["oneOf", "anyOf", "allOf"]
        .iter()
        .filter_map(|keyword| schema[*keyword].as_array())
        .flatten()
        .any(|branch| closes_object(branch, components, visited))
}

/// The schema of a value with `deny_unknown_fields` when it composes with a parent's fields: what
/// it declares, inline and without the closing keyword.
fn open_value_schema<T: Schematic>() -> EnhancedSchema {
    match T::flatten_schema() {
        Some(schema) => EnhancedSchema {
            schema: serde_json::from_value(schema).expect("a flatten schema is a schema"),
            required: T::required(),
        },
        None => object_of_fields::<T>(true),
    }
}

/// [`wrapped_value_schema`] for an internally tagged enum, whose newtype variants merge a struct's
/// fields: a struct becomes an object of its fields, not a component of its own. What one object of
/// fields cannot say stays a reference: a value that may be absent, or that flattens an enum.
#[doc(hidden)]
pub fn wrapped_value_fields_schema<T: Schematic>(flattening: bool) -> EnhancedSchema {
    if flattening && PROBING.get() {
        return unexamined_branch();
    }
    let flattens_enum = || {
        let mut flattened = None;
        probing(|| flattened = T::flatten_schema());
        flattened.is_some()
    };
    if T::fields().is_empty() || !T::required() || flattens_enum() {
        return wrapped_value_schema::<T>(flattening);
    }
    object_of_fields::<T>(flattening)
}

/// A value's fields as an object of its own, not a component.
fn object_of_fields<T: Schematic>(flattening: bool) -> EnhancedSchema {
    let mut properties = HashMap::new();
    let mut required = vec![];
    for (name, field) in T::fields() {
        properties.insert(name.to_owned(), field.schema.to_value());
        if field.required {
            required.push(name);
        }
    }
    let mut schema = Schema {
        _type: Some("object".into()),
        description: T::doc(),
        ..Schema::default()
    };
    schema.extras.insert("properties".to_owned(), serde_json::json!(properties));
    schema.extras.insert("required".to_owned(), serde_json::json!(required));
    if !flattening {
        if let Some(additional) = T::additional_properties() {
            schema.extras.insert("additionalProperties".to_owned(), additional);
        }
    }
    EnhancedSchema { schema, required: true }
}

/// Record `length(min/max)` constraints with the keyword that matches the schema's type.
///
/// Strings get `minLength`/`maxLength`, arrays `minItems`/`maxItems`, and objects
/// `minProperties`/`maxProperties`. The `Schematic` derive emits a call to this for every
/// `#[validate(length(..))]` field, so the keyword follows the generated schema (a set or a map
/// gets the keywords of the array or object it serializes to) rather than the Rust type written
/// on the field, including when `#[schematic(as = "..")]` changes the described type.
///
/// A bound already present on the schema (for example the exact item count of `[T; N]`) is kept
/// when it is tighter: the larger lower bound and the smaller upper bound win.
///
/// The type is read through the `anyOf` union `Option<T>` produces. A schema whose type is not
/// visible (`$ref` and other composed schemas) keeps the string keywords.
#[doc(hidden)]
pub fn apply_length_constraints(schema: &mut Schema, min: Option<u64>, max: Option<u64>) {
    let (min_keyword, max_keyword) = length_keywords(schema);
    if let Some(min) = min {
        let lower = schema.extras.get(min_keyword).and_then(Value::as_u64).map_or(min, |existing| existing.max(min));
        schema.extras.insert(min_keyword.to_owned(), serde_json::json!(lower));
    }
    if let Some(max) = max {
        let upper = schema.extras.get(max_keyword).and_then(Value::as_u64).map_or(max, |existing| existing.min(max));
        schema.extras.insert(max_keyword.to_owned(), serde_json::json!(upper));
    }
}

/// The `(min, max)` keywords for a schema's serialized type.
fn length_keywords(schema: &Schema) -> (&'static str, &'static str) {
    match schema_kind(schema) {
        Some("array") => ("minItems", "maxItems"),
        Some("object") => ("minProperties", "maxProperties"),
        // Strings and schemas whose type is not visible keep the string keywords.
        _ => ("minLength", "maxLength"),
    }
}

/// The JSON type name of `schema`, looking through the `anyOf` union `Option<T>` produces.
fn schema_kind(schema: &Schema) -> Option<&'static str> {
    match &schema._type {
        Some(oas::SchemaType::Single(name)) => match name.as_str() {
            "string" => return Some("string"),
            "array" => return Some("array"),
            "object" => return Some("object"),
            _ => {}
        },
        Some(oas::SchemaType::Multiple(names)) => {
            for name in names {
                match name.as_str() {
                    "string" => return Some("string"),
                    "array" => return Some("array"),
                    "object" => return Some("object"),
                    _ => {}
                }
            }
        }
        None => {}
    }
    // `Option<T>` is `anyOf: [T, {"type": "null"}]`.
    let branches = schema.extras.get("anyOf")?.as_array()?;
    branches.iter().find_map(|branch| {
        let branch: Schema = serde_json::from_value(branch.clone()).ok()?;
        schema_kind(&branch)
    })
}

fn short_type_name(identity: &str) -> String {
    // Keep the last segment of each qualified path, including paths inside generic arguments.
    // Punctuation separates arguments. Any lossy spelling collision is resolved by names().
    let mut chars = identity.chars().peekable();
    let mut without_lifetimes = String::new();
    while let Some(character) = chars.next() {
        if character == '\'' {
            let mut word = String::new();
            while chars.peek().is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                word.push(chars.next().unwrap());
            }
            if chars.peek() == Some(&'\'') {
                // A character const argument, rather than a lifetime.
                chars.next();
                without_lifetimes.push_str(&word);
            }
        } else {
            without_lifetimes.push(character);
        }
    }
    without_lifetimes
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .filter(|part| !part.is_empty())
        .map(|part| part.rsplit("::").next().unwrap_or(part))
        .collect::<Vec<_>>()
        .join("_")
}

fn register(identity: &str, preferred: String, module: &str, explicit: bool, required: bool, build: impl FnOnce() -> EnhancedSchema) -> EnhancedSchema {
    let collecting = ACTIVE.with(|active| active.borrow().is_some());
    if !collecting {
        return build();
    }
    let outside_item = !IN_ITEM_SCHEMA.get();
    let known = ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let entries = &mut active.as_mut().unwrap().entries;
        if let Some(entry) = entries.get_mut(identity) {
            if outside_item {
                entry.registered_outside_item = true;
            }
            true
        } else {
            entries.insert(
                identity.to_owned(),
                Entry {
                    preferred,
                    module: module.to_owned(),
                    explicit,
                    registered_outside_item: outside_item,
                    schema: None,
                },
            );
            false
        }
    });
    if !known {
        let built = build();
        ACTIVE.with(|active| active.borrow_mut().as_mut().unwrap().entries.get_mut(identity).unwrap().schema = Some(built.schema));
    }
    EnhancedSchema {
        schema: Schema::reference(temporary_reference(identity)),
        required,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_and_encoded_content_references_preserve_siblings_and_payloads() {
        use serde_json::json;
        let temporary = "gotcha:rust-type:Item";
        let final_ref = "#/components/schemas/Item";
        let payload = json!({"$ref": temporary});
        let mut body: oas::RequestBody = serde_json::from_value(json!({
            "content": {"application/jsonl": {
                "schema": true,
                "itemSchema": {
                    "$ref": temporary,
                    "description": "Item with encoded data",
                    "properties": {
                        "example": {"$ref": temporary},
                        "data": {
                            "type": "string", "contentMediaType": "application/json",
                            "contentSchema": {"$ref": temporary, "default": payload}
                        }
                    },
                    "examples": [payload], "default": payload, "const": payload, "enum": [payload]
                },
                "example": payload
            }}
        }))
        .unwrap();
        body.resolve_schema_references(&BTreeMap::from([(temporary.into(), final_ref.into())]));
        let value = serde_json::to_value(body).unwrap();
        let media = &value["content"]["application/jsonl"];
        let item = &media["itemSchema"];
        assert_eq!(media["schema"], true);
        assert_eq!(item["$ref"], final_ref);
        assert_eq!(item["description"], "Item with encoded data");
        assert_eq!(item["properties"]["example"]["$ref"], final_ref);
        assert_eq!(item["properties"]["data"]["contentSchema"]["$ref"], final_ref);
        assert_eq!(item["properties"]["data"]["contentSchema"]["default"], payload);
        assert_eq!(item["examples"], json!([payload]));
        assert_eq!(item["enum"], json!([payload]));
        assert_eq!(item["const"], payload);
        assert_eq!(item["default"], payload);
        assert_eq!(media["example"], payload);
        let mut boolean = SchemaValue::Boolean(false);
        boolean.resolve_schema_references(&BTreeMap::new());
        assert_eq!(serde_json::to_value(boolean).unwrap(), false);
    }

    fn object_schema() -> EnhancedSchema {
        EnhancedSchema {
            schema: Schema {
                _type: Some("object".into()),
                format: None,
                nullable: None,
                description: None,
                extras: BTreeMap::new(),
                ..Schema::default()
            },
            required: true,
        }
    }

    fn is_ref(schema: &EnhancedSchema) -> bool {
        schema.schema._ref.is_some()
    }

    #[test]
    fn separate_assemblies_do_not_share_schemas() {
        // Two apps in one process (e.g. a data port and an admin port) each assemble their own
        // spec; neither may pick up the other's components.
        let (_, data_port) = collect(|| schema_or_ref("DataModel", true, object_schema));
        let (_, admin_port) = collect(|| schema_or_ref("AdminModel", true, object_schema));

        assert_eq!(data_port.keys().collect::<Vec<_>>(), ["DataModel"]);
        assert_eq!(admin_port.keys().collect::<Vec<_>>(), ["AdminModel"]);
    }

    #[test]
    fn outside_a_scope_schemas_stay_inline() {
        let schema = schema_or_ref("Standalone", true, object_schema);
        assert!(!is_ref(&schema), "no active scope means the historical inline behavior");
        assert_eq!(schema.schema.to_value()["type"], "object");
    }

    #[test]
    fn nested_scopes_restore_the_enclosing_one() {
        let (_, outer) = collect(|| {
            let (_, inner) = collect(|| schema_or_ref("Inner", true, object_schema));
            assert_eq!(inner.keys().collect::<Vec<_>>(), ["Inner"]);
            // Still collecting into the outer scope after the inner one finished.
            assert!(is_ref(&schema_or_ref("Outer", true, object_schema)));
        });
        assert_eq!(outer.keys().collect::<Vec<_>>(), ["Outer"]);
    }

    #[test]
    fn a_panic_does_not_strand_the_scope() {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| collect::<()>(|| panic!("assembly failed"))));
        std::panic::set_hook(hook);
        assert!(result.is_err());

        // The thread is usable again: with no scope active, schemas are inline once more.
        assert!(!is_ref(&schema_or_ref("AfterPanic", true, object_schema)), "scope leaked past a panic");
    }
}
