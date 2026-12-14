use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use prost_reflect::{DescriptorPool, EnumDescriptor, FieldDescriptor, Kind, MessageDescriptor};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::grpc::GrpcTransport;
use crate::grpc::metadata::normalize_and_validate_metadata;
use crate::grpc::reflection::introspect_via_reflection;
use crate::grpc::schema::LocalSchemaCache;
use crate::grpc::target::parse_grpc_endpoint;
use crate::protocol::{GrpcSchemaConfig, GrpcTarget};
use crate::redact::{SecretScrubber, looks_like_credential, sanitize_grpc_message};
use crate::transport::{TransportError, TransportErrorKind};

pub const INTROSPECT_SCHEMA_VERSION: u32 = 1;
const MAX_INTROSPECT_MESSAGES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntrospectSchema {
    pub version: u32,
    pub source: String,
    pub services: Vec<IntrospectService>,
    pub messages: BTreeMap<String, IntrospectMessage>,
    pub enums: BTreeMap<String, IntrospectEnum>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntrospectService {
    pub full_name: String,
    pub methods: Vec<IntrospectMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntrospectMethod {
    pub name: String,
    pub full_name: String,
    pub client_streaming: bool,
    pub server_streaming: bool,
    pub input_type: String,
    pub output_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntrospectMessage {
    pub full_name: String,
    pub fields: Vec<IntrospectField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntrospectField {
    pub name: String,
    pub json_name: String,
    pub number: u32,
    pub kind: String,
    pub repeated: bool,
    pub is_map: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_key_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_value_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_value_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oneof: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wkt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntrospectEnum {
    pub full_name: String,
    pub values: Vec<String>,
}

/// Machine-readable stdin request envelope for `nuntio grpc introspect --stdio`.
/// Keeps authentication metadata off process `argv` so credentials are never visible to `ps`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioIntrospectRequest {
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub metadata: Vec<StdioIntrospectMetadata>,
    #[serde(default)]
    pub schema: Option<StdioIntrospectSchema>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioIntrospectMetadata {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioIntrospectSchema {
    #[serde(default)]
    pub proto_files: Vec<String>,
    #[serde(default)]
    pub import_paths: Vec<String>,
    #[serde(default)]
    pub protoset_files: Vec<String>,
}

/// Unified parameters for executing gRPC schema introspection from CLI flags or `--stdio`.
#[derive(Debug, Clone)]
pub struct IntrospectParams {
    pub target: Option<String>,
    pub metadata: Vec<(String, String)>,
    pub schema: GrpcSchemaConfig,
    pub service: Option<String>,
    pub timeout: Duration,
}

impl IntrospectParams {
    pub fn from_stdio_json(raw: &str, default_timeout: Duration) -> Result<Self, TransportError> {
        let req: StdioIntrospectRequest = serde_json::from_str(raw).map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!("invalid introspect JSON on stdin: {err}"),
            )
        })?;
        let mut schema = GrpcSchemaConfig::default();
        if let Some(s) = req.schema {
            for p in s.proto_files {
                let t = p.trim();
                if t.is_empty() {
                    return Err(TransportError::new(
                        TransportErrorKind::InvalidInput,
                        "schema.proto_files entries cannot be empty",
                    ));
                }
                schema.proto_files.push(PathBuf::from(t));
            }
            for p in s.import_paths {
                let t = p.trim();
                if t.is_empty() {
                    return Err(TransportError::new(
                        TransportErrorKind::InvalidInput,
                        "schema.import_paths entries cannot be empty",
                    ));
                }
                schema.import_paths.push(PathBuf::from(t));
            }
            for p in s.protoset_files {
                let t = p.trim();
                if t.is_empty() {
                    return Err(TransportError::new(
                        TransportErrorKind::InvalidInput,
                        "schema.protoset_files entries cannot be empty",
                    ));
                }
                schema.protoset_files.push(PathBuf::from(t));
            }
            if schema.proto_files.is_empty() && !schema.import_paths.is_empty() {
                return Err(TransportError::new(
                    TransportErrorKind::InvalidInput,
                    "schema.import_paths requires at least one entry in schema.proto_files",
                ));
            }
        }
        let timeout = match req.timeout_ms {
            Some(0) => {
                return Err(TransportError::new(
                    TransportErrorKind::InvalidInput,
                    "timeout_ms must be greater than zero",
                ));
            }
            Some(ms) => Duration::from_millis(ms),
            None => default_timeout,
        };
        Ok(Self {
            target: req
                .target
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            metadata: req
                .metadata
                .into_iter()
                .map(|m| (m.name, m.value))
                .collect(),
            schema,
            service: req
                .service
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            timeout,
        })
    }
}

/// Run gRPC schema introspection against local `.proto`/protoset files (offline, exclusive
/// precedence) or against a live server via reflection (`v1` with `v1alpha` fallback).
pub async fn introspect_grpc(
    transport: &GrpcTransport,
    params: &IntrospectParams,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<IntrospectSchema, TransportError> {
    if *cancel_rx.borrow() {
        return Err(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        ));
    }

    let mut scrubber = SecretScrubber::new();
    for (k, v) in &params.metadata {
        let lower = k.to_ascii_lowercase();
        if lower.contains("auth")
            || lower.contains("token")
            || lower.contains("secret")
            || lower.contains("key")
            || lower.contains("cookie")
            || lower.contains("password")
            || looks_like_credential(v)
        {
            scrubber.add_secret(v);
        }
    }

    let deadline = Instant::now() + params.timeout;

    if params.schema.has_local_schema() {
        if params.schema.proto_files.is_empty() && !params.schema.import_paths.is_empty() {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                "--proto-import requires at least one .proto file (--proto)",
            ));
        }
        let cache = LocalSchemaCache::new();
        let pool = cache
            .load_pool(
                &params.schema,
                deadline,
                params.timeout,
                &mut cancel_rx,
                &scrubber,
            )
            .await?;
        let schema = build_introspect_schema(&pool, "local", params.service.as_deref())?;
        return Ok(schema);
    }

    let raw_target = params.target.as_deref().ok_or_else(|| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            "specify a gRPC endpoint target (e.g. localhost:50051) or local schema (--proto / --protoset)",
        )
    })?;
    let (authority, security) = parse_grpc_endpoint(raw_target).map_err(|err| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            sanitize_grpc_message(&err.message, Some(&scrubber)),
        )
    })?;

    let validated_metadata = normalize_and_validate_metadata(
        params
            .metadata
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
    )
    .map_err(|err| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            sanitize_grpc_message(&err.message, Some(&scrubber)),
        )
    })?;

    let dummy_target = GrpcTarget {
        authority,
        security,
        service: params
            .service
            .clone()
            .unwrap_or_else(|| "grpc.reflection.v1.ServerReflection".to_string()),
        method: "ServerReflectionInfo".to_string(),
    };

    let channel = transport
        .get_or_connect_channel(
            &dummy_target,
            deadline,
            params.timeout,
            &mut cancel_rx,
            &scrubber,
        )
        .await?;

    let (pool, _discovered) = introspect_via_reflection(
        channel,
        params.service.as_deref(),
        &validated_metadata,
        deadline,
        params.timeout,
        &mut cancel_rx,
        &scrubber,
    )
    .await?;

    build_introspect_schema(&pool, "reflection", params.service.as_deref())
}

/// Convert a `DescriptorPool` into a normalized, cycle-safe `IntrospectSchema`.
pub fn build_introspect_schema(
    pool: &DescriptorPool,
    source: &str,
    service_filter: Option<&str>,
) -> Result<IntrospectSchema, TransportError> {
    let mut services_raw: Vec<_> = pool
        .services()
        .filter(|svc| {
            let name = svc.full_name();
            if let Some(filter) = service_filter {
                name == filter
            } else {
                !matches!(
                    name,
                    "grpc.reflection.v1.ServerReflection"
                        | "grpc.reflection.v1alpha.ServerReflection"
                )
            }
        })
        .collect();
    services_raw.sort_by(|a, b| a.full_name().cmp(b.full_name()));

    if let Some(filter) = service_filter
        && services_raw.is_empty()
    {
        return Err(TransportError::new(
            TransportErrorKind::Reflection,
            format!("gRPC service '{filter}' was not found in the schema"),
        ));
    }

    let mut services = Vec::with_capacity(services_raw.len());
    let mut messages: BTreeMap<String, IntrospectMessage> = BTreeMap::new();
    let mut enums: BTreeMap<String, IntrospectEnum> = BTreeMap::new();
    let mut visited_messages: BTreeSet<String> = BTreeSet::new();

    for svc in services_raw {
        let mut methods: Vec<IntrospectMethod> = Vec::new();
        let mut raw_methods: Vec<_> = svc.methods().collect();
        raw_methods.sort_by(|a, b| a.name().cmp(b.name()));

        for m in raw_methods {
            let input = m.input();
            let output = m.output();
            collect_message_recursive(&input, &mut messages, &mut enums, &mut visited_messages);
            collect_message_recursive(&output, &mut messages, &mut enums, &mut visited_messages);
            methods.push(IntrospectMethod {
                name: m.name().to_string(),
                full_name: format!("{}/{}", svc.full_name(), m.name()),
                client_streaming: m.is_client_streaming(),
                server_streaming: m.is_server_streaming(),
                input_type: input.full_name().to_string(),
                output_type: output.full_name().to_string(),
            });
        }
        services.push(IntrospectService {
            full_name: svc.full_name().to_string(),
            methods,
        });
    }

    Ok(IntrospectSchema {
        version: INTROSPECT_SCHEMA_VERSION,
        source: source.to_string(),
        services,
        messages,
        enums,
    })
}

fn collect_message_recursive(
    msg: &MessageDescriptor,
    messages: &mut BTreeMap<String, IntrospectMessage>,
    enums: &mut BTreeMap<String, IntrospectEnum>,
    visited: &mut BTreeSet<String>,
) {
    let full_name = msg.full_name().to_string();
    if visited.len() >= MAX_INTROSPECT_MESSAGES || !visited.insert(full_name.clone()) {
        return;
    }

    let mut fields = Vec::new();
    for field in msg.fields() {
        fields.push(describe_field(&field, messages, enums, visited));
    }

    messages.insert(full_name.clone(), IntrospectMessage { full_name, fields });
}

fn collect_enum(en: &EnumDescriptor, enums: &mut BTreeMap<String, IntrospectEnum>) {
    let full_name = en.full_name().to_string();
    if enums.contains_key(&full_name) {
        return;
    }
    let values = en.values().map(|v| v.name().to_string()).collect();
    enums.insert(full_name.clone(), IntrospectEnum { full_name, values });
}

fn scalar_kind_label(kind: &Kind) -> &'static str {
    match kind {
        Kind::Double => "double",
        Kind::Float => "float",
        Kind::Int32 => "int32",
        Kind::Int64 => "int64",
        Kind::Uint32 => "uint32",
        Kind::Uint64 => "uint64",
        Kind::Sint32 => "sint32",
        Kind::Sint64 => "sint64",
        Kind::Fixed32 => "fixed32",
        Kind::Fixed64 => "fixed64",
        Kind::Sfixed32 => "sfixed32",
        Kind::Sfixed64 => "sfixed64",
        Kind::Bool => "bool",
        Kind::String => "string",
        Kind::Bytes => "bytes",
        Kind::Message(_) => "message",
        Kind::Enum(_) => "enum",
    }
}

fn well_known_type_tag(full_name: &str) -> Option<&'static str> {
    match full_name {
        "google.protobuf.Timestamp" => Some("timestamp"),
        "google.protobuf.Duration" => Some("duration"),
        "google.protobuf.FieldMask" => Some("field_mask"),
        "google.protobuf.Struct" => Some("struct"),
        "google.protobuf.Value" => Some("value"),
        "google.protobuf.ListValue" => Some("list_value"),
        "google.protobuf.Any" => Some("any"),
        "google.protobuf.Empty" => Some("empty"),
        "google.protobuf.StringValue"
        | "google.protobuf.BoolValue"
        | "google.protobuf.Int32Value"
        | "google.protobuf.Int64Value"
        | "google.protobuf.UInt32Value"
        | "google.protobuf.UInt64Value"
        | "google.protobuf.FloatValue"
        | "google.protobuf.DoubleValue"
        | "google.protobuf.BytesValue" => Some("wrapper"),
        _ => None,
    }
}

fn describe_field(
    field: &FieldDescriptor,
    messages: &mut BTreeMap<String, IntrospectMessage>,
    enums: &mut BTreeMap<String, IntrospectEnum>,
    visited: &mut BTreeSet<String>,
) -> IntrospectField {
    let oneof = field
        .containing_oneof()
        .filter(|o| !o.is_synthetic())
        .map(|o| o.name().to_string());

    if field.is_map()
        && let Kind::Message(entry_msg) = field.kind()
    {
        let key_kind = entry_msg.map_entry_key_field().kind();
        let val_field = entry_msg.map_entry_value_field();
        let val_kind = val_field.kind();
        let map_value_type = match &val_kind {
            Kind::Message(m) => {
                collect_message_recursive(m, messages, enums, visited);
                Some(m.full_name().to_string())
            }
            Kind::Enum(e) => {
                collect_enum(e, enums);
                Some(e.full_name().to_string())
            }
            _ => None,
        };
        return IntrospectField {
            name: field.name().to_string(),
            json_name: field.json_name().to_string(),
            number: field.number(),
            kind: "map".to_string(),
            repeated: false,
            is_map: true,
            type_name: None,
            map_key_kind: Some(scalar_kind_label(&key_kind).to_string()),
            map_value_kind: Some(scalar_kind_label(&val_kind).to_string()),
            map_value_type,
            oneof,
            wkt: None,
        };
    }

    let kind = field.kind();
    let (type_name, wkt) = match &kind {
        Kind::Message(m) => {
            let wkt_tag = well_known_type_tag(m.full_name()).map(str::to_string);
            if wkt_tag.is_none() {
                collect_message_recursive(m, messages, enums, visited);
            }
            (Some(m.full_name().to_string()), wkt_tag)
        }
        Kind::Enum(e) => {
            collect_enum(e, enums);
            (Some(e.full_name().to_string()), None)
        }
        _ => (None, None),
    };

    IntrospectField {
        name: field.name().to_string(),
        json_name: field.json_name().to_string(),
        number: field.number(),
        kind: scalar_kind_label(&kind).to_string(),
        repeated: field.is_list(),
        is_map: false,
        type_name,
        map_key_kind: None,
        map_value_kind: None,
        map_value_type: None,
        oneof,
        wkt,
    }
}

/// Format a human-readable summary of an `IntrospectSchema` (used when `--json` is omitted).
pub fn format_introspect_text(schema: &IntrospectSchema) -> String {
    let mut out = String::new();
    for svc in &schema.services {
        out.push_str(&format!("{}\n", svc.full_name));
        for m in &svc.methods {
            let mode = match (m.client_streaming, m.server_streaming) {
                (false, false) => "unary",
                (false, true) => "server-streaming",
                (true, false) => "client-streaming",
                (true, true) => "bidi-streaming",
            };
            out.push_str(&format!(
                "  /{}/{}  ({})  {} -> {}\n",
                svc.full_name, m.name, mode, m.input_type, m.output_type
            ));
        }
    }
    if out.is_empty() {
        out.push_str("(no gRPC services discovered)\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn builds_normalized_schema_with_nested_messages_maps_enums_oneofs_and_wkts() {
        let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("grpc");
        let fds = protox::compile(
            [
                fixture_dir.join("echo.proto"),
                fixture_dir.join("extra.proto"),
            ],
            [&fixture_dir],
        )
        .expect("compile test fixtures");
        let pool = DescriptorPool::from_file_descriptor_set(fds).expect("pool");
        let schema = build_introspect_schema(&pool, "local", None).expect("introspect");

        assert_eq!(schema.version, INTROSPECT_SCHEMA_VERSION);
        assert_eq!(schema.source, "local");
        let svc_names: Vec<&str> = schema
            .services
            .iter()
            .map(|s| s.full_name.as_str())
            .collect();
        assert!(svc_names.contains(&"nuntio.test.v1.EchoService"));
        assert!(svc_names.contains(&"nuntio.test.admin.AdminService"));

        let echo_req = schema
            .messages
            .get("nuntio.test.v1.EchoRequest")
            .expect("EchoRequest message");
        let scores = echo_req
            .fields
            .iter()
            .find(|f| f.json_name == "scores")
            .expect("scores map");
        assert!(scores.is_map);
        assert_eq!(scores.map_key_kind.as_deref(), Some("string"));

        let level = echo_req
            .fields
            .iter()
            .find(|f| f.json_name == "level")
            .expect("level enum");
        assert_eq!(level.kind, "enum");
        assert!(schema.enums.contains_key("nuntio.test.common.StatusLevel"));
        assert!(
            schema.enums["nuntio.test.common.StatusLevel"]
                .values
                .contains(&"ACTIVE".to_string())
        );

        let ts = echo_req
            .fields
            .iter()
            .find(|f| f.wkt.as_deref() == Some("timestamp"));
        assert!(ts.is_some(), "expected Timestamp WKT annotation");
    }

    #[test]
    fn parses_stdio_introspect_request_strictly() {
        let params = IntrospectParams::from_stdio_json(
            r#"{"target":"localhost:50051","metadata":[{"name":"authorization","value":"Bearer tok"}],"timeout_ms":3000}"#,
            Duration::from_secs(5),
        )
        .expect("valid stdio introspect request");
        assert_eq!(params.target.as_deref(), Some("localhost:50051"));
        assert_eq!(params.timeout, Duration::from_millis(3000));
        assert_eq!(params.metadata.len(), 1);

        let err = IntrospectParams::from_stdio_json(
            r#"{"schema":{"import_paths":["/tmp"]}}"#,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert_eq!(err.kind, TransportErrorKind::InvalidInput);
    }
}
