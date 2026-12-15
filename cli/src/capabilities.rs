use serde::Serialize;

use crate::grpc::GRPC_FEATURE_ENABLED;
use crate::output::{STREAM_PROTOCOL_V2, STREAM_PROTOCOL_VERSION};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub protocols: Vec<&'static str>,
    pub stdio_versions: Vec<u32>,
    pub recognized_stdio_versions: Vec<u32>,
    pub features: FeatureCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeatureCapabilities {
    pub grpc: GrpcCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrpcCapabilities {
    pub unary: bool,
    pub server_streaming: bool,
    pub reflection: bool,
    pub proto_files: bool,
    pub protoset: bool,
    pub introspect: bool,
    pub streaming: bool,
}

/// Return compile-time binary capabilities accurately without touching the network,
/// project configuration, or history persistence.
pub fn current_capabilities() -> Capabilities {
    let protocols = if GRPC_FEATURE_ENABLED {
        vec!["http", "grpc"]
    } else {
        vec!["http"]
    };
    let stdio_versions = if GRPC_FEATURE_ENABLED {
        vec![STREAM_PROTOCOL_VERSION, STREAM_PROTOCOL_V2]
    } else {
        vec![STREAM_PROTOCOL_VERSION]
    };
    Capabilities {
        protocols,
        stdio_versions,
        recognized_stdio_versions: vec![STREAM_PROTOCOL_VERSION, STREAM_PROTOCOL_V2],
        features: FeatureCapabilities {
            grpc: GrpcCapabilities {
                unary: GRPC_FEATURE_ENABLED,
                server_streaming: GRPC_FEATURE_ENABLED,
                reflection: GRPC_FEATURE_ENABLED,
                proto_files: GRPC_FEATURE_ENABLED,
                protoset: GRPC_FEATURE_ENABLED,
                introspect: GRPC_FEATURE_ENABLED,
                streaming: false,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_reflect_compile_time_grpc_feature() {
        let caps = current_capabilities();
        assert!(caps.protocols.contains(&"http"));
        assert_eq!(caps.recognized_stdio_versions, vec![1, 2]);
        assert!(!caps.features.grpc.streaming);

        if cfg!(feature = "grpc") {
            assert_eq!(caps.protocols, vec!["http", "grpc"]);
            assert_eq!(caps.stdio_versions, vec![1, 2]);
            assert!(caps.features.grpc.unary);
            assert!(caps.features.grpc.server_streaming);
            assert!(caps.features.grpc.reflection);
            assert!(caps.features.grpc.proto_files);
            assert!(caps.features.grpc.protoset);
            assert!(caps.features.grpc.introspect);
        } else {
            assert_eq!(caps.protocols, vec!["http"]);
            assert_eq!(caps.stdio_versions, vec![1]);
            assert!(!caps.features.grpc.unary);
            assert!(!caps.features.grpc.server_streaming);
            assert!(!caps.features.grpc.reflection);
            assert!(!caps.features.grpc.proto_files);
            assert!(!caps.features.grpc.protoset);
            assert!(!caps.features.grpc.introspect);
        }

        let json: serde_json::Value = serde_json::to_value(&caps).unwrap();
        assert!(json["protocols"].is_array());
        assert!(json["stdio_versions"].is_array());
        assert!(json["features"]["grpc"].is_object());
    }
}
