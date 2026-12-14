use std::collections::BTreeSet;

use bytes::{Buf, BufMut};
use prost::Message as _;
use prost_reflect::{
    DeserializeOptions, DynamicMessage, FieldDescriptor, Kind, MessageDescriptor, ReflectMessage,
    SerializeOptions, Value,
};
use tonic::Status;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};

use crate::redact::{SecretScrubber, sanitize_grpc_message};
use crate::transport::{TransportError, TransportErrorKind};

/// Tonic `Codec` backed by `prost_reflect::DynamicMessage` so Nuntio invokes arbitrary
/// reflected gRPC services without compile-time code generation.
#[derive(Debug, Clone)]
pub struct DynamicCodec {
    input_desc: MessageDescriptor,
    output_desc: MessageDescriptor,
}

impl DynamicCodec {
    pub fn new(input_desc: MessageDescriptor, output_desc: MessageDescriptor) -> Self {
        Self {
            input_desc,
            output_desc,
        }
    }

    pub fn input_descriptor(&self) -> &MessageDescriptor {
        &self.input_desc
    }

    pub fn output_descriptor(&self) -> &MessageDescriptor {
        &self.output_desc
    }
}

impl Codec for DynamicCodec {
    type Encode = DynamicMessage;
    type Decode = DynamicMessage;
    type Encoder = DynamicEncoder;
    type Decoder = DynamicDecoder;

    fn encoder(&mut self) -> Self::Encoder {
        DynamicEncoder
    }

    fn decoder(&mut self) -> Self::Decoder {
        DynamicDecoder {
            desc: self.output_desc.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DynamicEncoder;

impl Encoder for DynamicEncoder {
    type Item = DynamicMessage;
    type Error = Status;

    fn encode(&mut self, item: Self::Item, dst: &mut EncodeBuf<'_>) -> Result<(), Self::Error> {
        let len = item.encoded_len();
        dst.reserve(len);
        item.encode(dst)
            .map_err(|e| Status::internal(format!("failed to encode protobuf message: {e}")))
    }
}

#[derive(Debug, Clone)]
pub struct DynamicDecoder {
    desc: MessageDescriptor,
}

impl DynamicDecoder {
    pub fn new(desc: MessageDescriptor) -> Self {
        Self { desc }
    }

    pub fn decode_bytes(&self, bytes: &[u8]) -> Result<DynamicMessage, String> {
        DynamicMessage::decode(self.desc.clone(), bytes)
            .map_err(|e| format!("failed to decode protobuf response message: {e}"))
    }
}

impl Decoder for DynamicDecoder {
    type Item = DynamicMessage;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Self::Error> {
        let remaining = src.remaining();
        let bytes = src.copy_to_bytes(remaining);
        let msg = DynamicMessage::decode(self.desc.clone(), bytes)
            .map_err(|e| Status::internal(format!("failed to decode protobuf message: {e}")))?;
        Ok(Some(msg))
    }
}

/// Extract protobuf message type names referenced by `"@type"` fields in canonical JSON
/// (used for `google.protobuf.Any` pre-resolution).
pub fn collect_json_any_type_names(json_bytes: &[u8]) -> Vec<String> {
    let Ok(text) = std::str::from_utf8(json_bytes) else {
        return Vec::new();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    collect_any_types_from_json_value(&val, &mut out);
    out.into_iter().collect()
}

fn collect_any_types_from_json_value(val: &serde_json::Value, out: &mut BTreeSet<String>) {
    match val {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(type_url)) = map.get("@type")
                && let Some(symbol) = type_name_from_type_url(type_url)
            {
                out.insert(symbol.to_string());
            }
            for v in map.values() {
                collect_any_types_from_json_value(v, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_any_types_from_json_value(item, out);
            }
        }
        _ => {}
    }
}

/// Extract embedded `google.protobuf.Any` type names from a decoded `DynamicMessage`
/// whose descriptors are missing from the message's `DescriptorPool`.
pub fn collect_missing_any_types_from_message(msg: &DynamicMessage) -> Vec<String> {
    let mut out = BTreeSet::new();
    collect_missing_any_inner(msg, &mut out);
    out.into_iter().collect()
}

fn collect_missing_any_inner(msg: &DynamicMessage, out: &mut BTreeSet<String>) {
    let desc = msg.descriptor();
    let pool = desc.parent_pool();
    if desc.full_name() == "google.protobuf.Any" {
        if let Some(type_url_cow) = msg.get_field_by_name("type_url")
            && let Value::String(type_url) = type_url_cow.as_ref()
            && let Some(symbol) = type_name_from_type_url(type_url)
        {
            if let Some(embedded_desc) = pool.get_message_by_name(symbol) {
                if let Some(val_cow) = msg.get_field_by_name("value")
                    && let Value::Bytes(raw) = val_cow.as_ref()
                    && let Ok(inner_msg) = DynamicMessage::decode(embedded_desc, raw.as_ref())
                {
                    collect_missing_any_inner(&inner_msg, out);
                }
            } else {
                out.insert(symbol.to_string());
            }
        }
        return;
    }

    for (field, value) in msg.fields() {
        collect_missing_any_in_value(&field, value, out);
    }
}

fn collect_missing_any_in_value(
    field: &FieldDescriptor,
    value: &Value,
    out: &mut BTreeSet<String>,
) {
    match value {
        Value::Message(inner) => collect_missing_any_inner(inner, out),
        Value::List(items) => {
            if matches!(field.kind(), Kind::Message(_)) {
                for item in items {
                    if let Value::Message(inner) = item {
                        collect_missing_any_inner(inner, out);
                    }
                }
            }
        }
        Value::Map(map) => {
            for val in map.values() {
                if let Value::Message(inner) = val {
                    collect_missing_any_inner(inner, out);
                }
            }
        }
        _ => {}
    }
}

pub fn type_name_from_type_url(type_url: &str) -> Option<&str> {
    let (_, name) = type_url.rsplit_once('/')?;
    if name.is_empty() { None } else { Some(name) }
}

/// Deserialize canonical protobuf JSON into a `DynamicMessage`, rejecting unknown fields
/// and scrubbing any known secrets from error messages.
pub fn decode_request_json(
    json_bytes: &[u8],
    input_desc: &MessageDescriptor,
    scrubber: &SecretScrubber,
) -> Result<DynamicMessage, TransportError> {
    let text = std::str::from_utf8(json_bytes).map_err(|_| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            "gRPC request body must be valid UTF-8 JSON",
        )
    })?;
    let trimmed = text.trim();
    let effective = if trimmed.is_empty() { "{}" } else { trimmed };

    let mut deserializer = serde_json::Deserializer::from_str(effective);
    let options = DeserializeOptions::new().deny_unknown_fields(true);
    let msg =
        DynamicMessage::deserialize_with_options(input_desc.clone(), &mut deserializer, &options)
            .map_err(|err| {
                let raw_msg = err.to_string();
                let scrubbed = scrubber.scrub(&raw_msg);
                if raw_msg.contains("not found") && effective.contains("\"@type\"") {
                    TransportError::new(
                        TransportErrorKind::Reflection,
                        format!(
                            "unable to resolve descriptor for google.protobuf.Any in request {}: {scrubbed}",
                            input_desc.full_name()
                        ),
                    )
                } else {
                    TransportError::new(
                        TransportErrorKind::InvalidInput,
                        format!(
                            "invalid protobuf JSON for {}: {scrubbed}",
                            input_desc.full_name()
                        ),
                    )
                }
            })?;

    deserializer.end().map_err(|err| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            format!(
                "trailing data in gRPC request JSON: {}",
                scrubber.scrub(&err.to_string())
            ),
        )
    })?;

    Ok(msg)
}

/// Encode a `DynamicMessage` as a single uncompressed gRPC Length-Prefixed-Message frame.
pub fn encode_grpc_frame(msg: &DynamicMessage) -> Result<Vec<u8>, TransportError> {
    let payload_len = msg.encoded_len();
    let payload_len_u32 = u32::try_from(payload_len).map_err(|_| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            "encoded gRPC request message exceeds 4 GiB framing limit",
        )
    })?;

    let mut framed = Vec::with_capacity(5 + payload_len);
    framed.put_u8(0); // uncompressed flag
    framed.put_u32(payload_len_u32);
    msg.encode(&mut framed).map_err(|e| {
        TransportError::new(
            TransportErrorKind::Protocol,
            format!("failed to serialize protobuf request message: {e}"),
        )
    })?;
    Ok(framed)
}

/// Serialize a decoded `DynamicMessage` using canonical Proto3 JSON mapping.
pub fn encode_response_json(
    msg: &DynamicMessage,
    scrubber: &SecretScrubber,
) -> Result<Vec<u8>, TransportError> {
    let mut serializer = serde_json::Serializer::new(Vec::new());
    let options = SerializeOptions::new();
    msg.serialize_with_options(&mut serializer, &options)
        .map_err(|err| {
            let text = err.to_string();
            let safe_text = sanitize_grpc_message(&text, Some(scrubber));
            if text.contains("not found") {
                TransportError::new(
                    TransportErrorKind::Reflection,
                    format!(
                        "unable to resolve descriptor for google.protobuf.Any in response {}: {safe_text}",
                        msg.descriptor().full_name()
                    ),
                )
            } else {
                TransportError::new(
                    TransportErrorKind::Protocol,
                    format!(
                        "failed to serialize protobuf response {} to canonical JSON: {safe_text}",
                        msg.descriptor().full_name()
                    ),
                )
            }
        })?;
    Ok(serializer.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost_reflect::DescriptorPool;

    fn test_pool() -> DescriptorPool {
        let proto = r#"
syntax = "proto3";
package test.codec;

import "google/protobuf/any.proto";
import "google/protobuf/timestamp.proto";
import "google/protobuf/duration.proto";

enum Status {
  STATUS_UNSPECIFIED = 0;
  ACTIVE = 1;
}

message SubItem {
  string label = 1;
}

message Complex {
  int64 big_num = 1;
  uint64 big_unsigned = 2;
  Status status = 3;
  bytes raw_data = 4;
  repeated string tags = 5;
  map<string, int32> scores = 6;
  SubItem nested = 7;
  oneof choice {
    string text_choice = 8;
    int32 num_choice = 9;
  }
  google.protobuf.Timestamp created_at = 10;
  google.protobuf.Duration ttl = 11;
  google.protobuf.Any extra = 12;
}
"#;
        let tmp = tempfile::TempDir::new().unwrap();
        let file_path = tmp.path().join("complex.proto");
        std::fs::write(&file_path, proto).unwrap();
        let fds = protox::compile([&file_path], [tmp.path()]).unwrap();
        DescriptorPool::from_file_descriptor_set(fds).unwrap()
    }

    #[test]
    fn canonical_json_round_trip_preserves_64bit_enums_bytes_maps_oneofs_wkt_and_any() {
        let pool = test_pool();
        let desc = pool.get_message_by_name("test.codec.Complex").unwrap();
        let scrubber = SecretScrubber::new();

        let input = r#"{
            "bigNum": "9007199254740993",
            "bigUnsigned": "18446744073709551615",
            "status": "ACTIVE",
            "rawData": "AQID",
            "tags": ["a", "b"],
            "scores": {"k": 7},
            "nested": {"label": "child"},
            "textChoice": "picked",
            "createdAt": "2026-01-02T03:04:05Z",
            "ttl": "12.5s",
            "extra": {
                "@type": "type.googleapis.com/test.codec.SubItem",
                "label": "inside-any"
            }
        }"#;

        let msg = decode_request_json(input.as_bytes(), &desc, &scrubber).unwrap();
        let encoded = encode_grpc_frame(&msg).unwrap();
        assert_eq!(encoded[0], 0);
        let decoded = DynamicDecoder::new(desc)
            .decode_bytes(&encoded[5..])
            .unwrap();
        let out_bytes = encode_response_json(&decoded, &scrubber).unwrap();
        let out: serde_json::Value = serde_json::from_slice(&out_bytes).unwrap();

        assert_eq!(out["bigNum"], "9007199254740993");
        assert_eq!(out["bigUnsigned"], "18446744073709551615");
        assert_eq!(out["status"], "ACTIVE");
        assert_eq!(out["rawData"], "AQID");
        assert_eq!(out["tags"], serde_json::json!(["a", "b"]));
        assert_eq!(out["scores"]["k"], 7);
        assert_eq!(out["nested"]["label"], "child");
        assert_eq!(out["textChoice"], "picked");
        assert_eq!(out["createdAt"], "2026-01-02T03:04:05Z");
        assert_eq!(out["ttl"], "12.500s");
        assert_eq!(
            out["extra"]["@type"],
            "type.googleapis.com/test.codec.SubItem"
        );
        assert_eq!(out["extra"]["label"], "inside-any");
    }

    #[test]
    fn rejects_unknown_fields_and_missing_any_descriptors_and_scrubs_secrets() {
        let pool = test_pool();
        let desc = pool.get_message_by_name("test.codec.Complex").unwrap();
        let scrubber = SecretScrubber::from_secrets(["sentinel-body-secret-99"]);

        // Unknown field rejected
        let err = decode_request_json(br#"{"unknownField": 123}"#, &desc, &scrubber).unwrap_err();
        assert_eq!(err.kind, TransportErrorKind::InvalidInput);
        assert!(err.message.contains("unknown"));

        // Invalid field type rejected without echoing sentinel secret
        let bad_type = r#"{"scores": {"k": "sentinel-body-secret-99"}}"#;
        let err = decode_request_json(bad_type.as_bytes(), &desc, &scrubber).unwrap_err();
        assert_eq!(err.kind, TransportErrorKind::InvalidInput);
        assert!(!err.message.contains("sentinel-body-secret-99"));

        // Missing Any descriptor rejected clearly
        let missing_any = r#"{"extra": {"@type": "type.googleapis.com/nonexistent.Type"}}"#;
        let err = decode_request_json(missing_any.as_bytes(), &desc, &scrubber).unwrap_err();
        assert_eq!(err.kind, TransportErrorKind::Reflection);
        assert!(err.message.contains("google.protobuf.Any"));
    }
}
