#[cfg(feature = "grpc")]
pub mod call;
#[cfg(feature = "grpc")]
pub mod codec;
#[cfg(feature = "grpc")]
pub mod introspect;
pub mod metadata;
#[cfg(feature = "grpc")]
pub mod reflection;
#[cfg(feature = "grpc")]
pub mod schema;
pub mod status;
pub mod target;

#[cfg(feature = "grpc")]
pub use call::GrpcTransport;
pub use metadata::{
    GrpcMetadataEntry, normalize_and_validate_metadata, validate_metadata_entry,
    validate_metadata_key,
};
pub use status::{GrpcStatusParseError, parse_grpc_status_assertion_literal};
pub use target::{
    GrpcTargetError, parse_grpc_endpoint, parse_grpc_target, validate_grpc_target_template,
};

/// Whether unary gRPC execution support was compiled into this binary.
pub const GRPC_FEATURE_ENABLED: bool = cfg!(feature = "grpc");

pub const GRPC_FEATURE_DISABLED_MESSAGE: &str = "gRPC support is not compiled into this nuntio binary (rebuild with the 'grpc' feature enabled).";

/// Stub gRPC transport used when the crate is compiled with `--no-default-features`
/// (HTTP-only build). Returns a clear `FeatureUnavailable` error (CLI exit code 2).
#[cfg(not(feature = "grpc"))]
#[derive(Debug, Clone, Default)]
pub struct GrpcTransport;

#[cfg(not(feature = "grpc"))]
impl GrpcTransport {
    pub fn new() -> Self {
        Self
    }

    pub async fn send(
        &self,
        _request: &crate::resolver::ResolvedRequest,
        _options: crate::executor::ExecuteOptions,
        _cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<crate::executor::UnaryResponseStream, crate::transport::TransportError> {
        Err(crate::transport::TransportError::new(
            crate::transport::TransportErrorKind::FeatureUnavailable,
            GRPC_FEATURE_DISABLED_MESSAGE,
        ))
    }
}

#[cfg(all(test, not(feature = "grpc")))]
mod disabled_tests {
    use crate::error::exit_code;
    use crate::executor::{CancelHandle, ExecuteOptions, Executor};
    use crate::protocol::{GrpcSecurity, GrpcTarget};
    use crate::resolver::ResolvedRequest;
    use crate::transport::TransportErrorKind;

    #[tokio::test]
    async fn disabled_grpc_feature_returns_feature_unavailable_and_exit_code_2() {
        let exec = Executor::new().unwrap();
        let req = ResolvedRequest::grpc(
            Some("hello".into()),
            GrpcTarget {
                authority: "localhost:50051".into(),
                security: GrpcSecurity::Plaintext,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            },
            Vec::new(),
            b"{}".to_vec(),
        );
        let (_c, rx) = CancelHandle::new();
        let err = exec
            .execute(&req, ExecuteOptions::default(), rx)
            .await
            .err()
            .expect("expected feature unavailable error");
        assert_eq!(err.kind, TransportErrorKind::FeatureUnavailable);
        assert_eq!(
            crate::error::NuntioError::from(err).exit_code(),
            exit_code::INVALID_INPUT
        );
    }
}
