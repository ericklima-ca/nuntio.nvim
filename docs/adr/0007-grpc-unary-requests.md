# ADR 0007: First-Class Unary gRPC Requests (Beta)

## Status
Accepted

## Context
Nuntio was originally built around HTTP requests (`Method URL HTTP/x.y`), HTTP numeric status codes (`100..=599`), and `curl`/Reqwest transports. Adding gRPC by disguising calls as HTTP requests, delegating to an external `grpcurl` binary, or building an isolated sidecar engine would fragment `.http` workflows, break cross-protocol chaining, fabricate misleading HTTP status codes, and add external runtime dependencies.

At the same time, introducing full streaming RPCs, local `.proto` import graphs, mutual TLS, and custom TUI views in a single iteration would add substantial surface area before validating the protocol-aware core architecture.

## Decision

### 1. First-Class Protocol Architecture
- Introduce explicit protocol discriminators (`Protocol::{Http, Grpc}`), structured resolved gRPC targets (`GrpcTarget` with normalized authority, `GrpcSecurity::{Plaintext, Tls}`, protobuf service, and method), and protocol-aware `ResponseStatus::{Http(u16), Grpc(GrpcCode)}`.
- Keep core protocol and status types independent of optional Tonic dependencies so HTTP-only builds compile cleanly.
- Enforce distinct protocol semantics without synthetic status codes:
  - HTTP preserves its existing `400..=599` status-error and dependency policies.
  - gRPC treats `OK (0)` as success and any non-OK canonical code (`1..=16`) as a completed RPC response (failing dependency gates when unasserted, and exiting with code `4` under `--fail-on-http-error`).
  - Underlying HTTP transport status and HTTP/2 version are stored separately when available rather than replacing application-level gRPC status.

### 2. Unary Scope: Server Reflection and Local `.proto` / Protoset Schemas
- Support unary plaintext (`host:port/Service/Method`, `grpc://...`) and TLS (`grpcs://...`) RPCs over HTTP/2.
- Support two schema sources sharing the same `prost-reflect` `DescriptorPool` and dynamic codec:
  1. **Local `.proto` and binary protoset (`FileDescriptorSet`) files** via repeatable `# @proto`, `# @proto-import`, and `# @protoset` directives (per-request or `### Shared`), CLI `--proto` / `--proto-import` / `--protoset`, and optional stdio v2 `schema` fields. `.proto` files are compiled in pure Rust using `protox` (zero external `protoc` dependency), cached in memory with file-stat invalidation (including transitive imports), and validated before opening any network connection. When local schemas are configured, server reflection is bypassed completely (no silent fallback).
  2. **Server reflection** (default when no local schema is configured): `grpc.reflection.v1`, falling back to `grpc.reflection.v1alpha` strictly on `UNIMPLEMENTED`, never on authentication, TLS, connection, or timeout failures.
- Inspect the resolved `MethodDescriptor` before invoking the RPC and reject client-streaming, server-streaming, and bidirectional-streaming methods with exit code `2` (`"Streaming gRPC methods are not supported yet."`).
- Defer streaming RPCs to later iterations.

### 3. Dynamic Protobuf Serialization (`prost-reflect`)
- Use `prost_reflect::DescriptorPool` and `prost_reflect::DynamicMessage` to serialize request JSON and deserialize protobuf responses dynamically without code generation or system `protoc`.
- Enforce strict canonical protobuf JSON mapping (`deny_unknown_fields(true)` on deserialization) supporting 64-bit integer strings, enums, bytes, nested messages, repeated fields, maps, oneofs, and well-known types.
- For `google.protobuf.Any`, resolve embedded `@type` descriptors on demand via reflection when absent from the pool, and return a clear descriptor-resolution error when unavailable.

### 4. Trailer-Preserving Direct `Channel` Execution
- Rather than calling Tonic's high-level `Grpc::unary()` (which merges trailers into initial metadata, collapses transport errors into `tonic::Status`, discards underlying HTTP status/version, and does not enforce unary cardinality > 1), execute unary RPCs directly over `tonic::transport::Channel` using `tower_service::Service` and `http_body_util::BodyExt::frame()`.
- Enforce strict gRPC-over-HTTP/2 response validation before accepting a completed response:
  - Require HTTP status `200` and a single `content-type` of `application/grpc` or `application/grpc+proto` (with optional media-type parameters).
  - Validate `grpc-encoding` (rejecting duplicates, non-ASCII values, or unsupported encodings).
  - Reject duplicate or non-digit `grpc-status` headers, Trailers-Only responses carrying DATA or trailing HEADERS frames, and unary cardinality violations (`0` or `>1` messages on `OK`, while accepting valid empty 0-byte protobuf messages `{}`).
- Preserve initial metadata and trailing metadata as separate ordered lists (including repeated keys and `-bin` binary entries), split proxy-coalesced comma-separated `-bin` metadata values per RFC 7540 / gRPC over HTTP/2 into individual binary entries, capture actual HTTP status/version when present, and return empty bodies for non-OK responses.

### 5. Transport Error vs. Completed RPC Classification
- Classify outcomes using execution phase, locally controlled deadlines/cancellation, transport error sources, and the presence of a server-emitted `grpc-status` trailer/header:
  - Valid server-provided non-OK statuses (including server-returned `CANCELLED`, `DEADLINE_EXCEEDED`, and `UNAVAILABLE`) are completed RPC responses (`exit 0`, or `exit 4` with `--fail-on-http-error`).
  - Connection errors, TLS verification errors, reflection failures, HTTP/2 protocol failures, incomplete transfers, and locally expired deadlines are transport failures (`exit 3`).
  - Local user cancellation produces `TransportErrorKind::Cancelled` (`exit 130`).
- **Documented boundary trade-offs**:
  - Intermediary proxies/load balancers that synthesize a valid `grpc-status: 14 (UNAVAILABLE)` trailer cannot be distinguished on the wire from an origin server returning `UNAVAILABLE`; both are treated as completed server responses.
  - Because Tonic servers also enforce incoming `grpc-timeout`, Nuntio rounds the propagated `grpc-timeout` wire header slightly above the remaining local budget so locally expired deadlines fire deterministically as `TransportErrorKind::Timeout` rather than racing with server-emitted `DEADLINE_EXCEEDED`, while an origin server explicitly returning `DEADLINE_EXCEEDED` before Nuntio's deadline still surfaces as a completed RPC response.

### 6. In-Memory Reflection Caching
- Cache discovered `DescriptorPool` state in memory per `GrpcTransport` instance, keyed by `(normalized_authority, GrpcSecurity, AuthContextId)`.
- Drive reflection metadata forwarding and `AuthContextId` computation from the exact same metadata subset (`reflection_context_metadata`), hashing all forwarded non-ephemeral metadata (including arbitrary custom authentication or tenant-scoping headers and binary identity metadata) with a 32-byte random process-local salt so raw credentials are never stored in cache keys or printed in debug output, and custom auth headers can never cause cross-context descriptor reuse.
- Exclude only well-known ephemeral per-request tracing/correlation keys (`x-request-id`, `x-correlation-id`, `traceparent`, B3 headers, etc.) unless their values look like credentials or match a tracked secret.
- Use per-key async mutexes so the global cache map lock is never held across network I/O, enabling incremental multi-service discovery on the same endpoint without duplicating reflection calls.
- Never persist descriptors or auth context identifiers to disk. Under Neovim's one-request-per-process stdio model, caching naturally scopes to a single subprocess invocation rather than introducing a background daemon.

### 7. Unified Deadlines and Cancellation
- Compute a single absolute deadline from the resolved request timeout covering channel connection, TLS handshake, server reflection, recursive dependency resolution, dynamic codec work, RPC execution, and response serialization.
- Propagate remaining budget via `grpc-timeout` and share `CancelHandle` / `watch::Receiver<bool>` across all phases.

### 8. Stdio Protocol v1/v2 Compatibility & Capability Discovery
- Freeze HTTP stdio protocol v1 byte-for-byte.
- Introduce strict stdio protocol v2 (`"version": 2, "protocol": "grpc"`) with `headers` (initial metadata, no speculative terminal status), `chunk` (canonical JSON bytes), and `end` (terminal `grpc_status`, `grpc_status_name`, sanitized `grpc_message`, `trailers`, timing, or error state).
- Teach Neovim's native transport to narrowly recognize a legacy v1 `end` error with `code = "unsupported_protocol_version"` when sending a v2 request and report `"Update the nuntio binary to use gRPC."`, while rejecting all other version mismatches strictly.
- Add `nuntio capabilities --json` (zero network, config, or history initialization) reporting compile-time protocols, stdio versions, and gRPC feature flags, consumed by `:checkhealth nuntio`.

### 9. SQLite History Schema Migration v3
- Add transactional migration v3 to `executions`:
  - `protocol TEXT NOT NULL DEFAULT 'http'`
  - `grpc_status INTEGER`
- Existing rows migrate to `protocol = 'http'` and `grpc_status = NULL`.
- Never store gRPC status codes inside the HTTP `status` column; scope HTTP `--status` queries strictly to `protocol = 'http'`.
- Never persist arbitrary server `grpc-message` values by default, and redact sensitive request/response metadata even when `store_headers = true`.

### 10. Security, Redaction, and Raw-vs-Display Separation
- Reuse and extend `cli/src/redact.rs` and `lua/nuntio/sensitive.lua` with request-scoped `SecretScrubber` tracking known secrets (including non-JWT values and both encoded and decoded forms of `-bin` metadata, including comma-coalesced segments).
- Sanitize `grpc-message` and all server-provided header/reflection diagnostic strings against ANSI CSI/OSC escape sequences, control characters, JWTs, and tracked secrets before emitting errors or human-readable output.
- Keep raw in-memory metadata/body intact for request chaining and explicitly requested raw `--output body`, while redacting sensitive metadata in public structured outputs (`--output json`, `--output jsonl`), assertion failure diagnostics, UI metadata views, and persisted history.
- Never disable TLS certificate verification in production or downgrade `grpcs://` to plaintext.

### 11. Feature Flags and TUI Integration
- Gate runtime gRPC dependencies behind Cargo feature `grpc` (enabled by default). `--no-default-features` compiles an HTTP-only binary with zero Tonic/Prost/Prost-Reflect/Protox runtime dependencies that recognizes GRPC syntax and v2 envelopes cleanly and reports `feature_unavailable` (exit `2`).
- Support unary gRPC execution natively in `nuntio tui` (native transport) with protocol-aware status badges (`gRPC OK (0)` / `gRPC NOT_FOUND (5)`), sanitized gRPC message banners, separated Initial Metadata and Trailers in the `Metadata` tab, `# @assert` evaluation, explicit-confirm cross-protocol chaining (`ResponseStatus::is_dependency_failure()`), in-flight cancellation, SQLite history & diffs, and clear pre-send rejection of curl transport, copy-as-curl, and load testing.

## Consequences
- Unary gRPC requests share Nuntio's `.http` document model, environment layering, assertions, cross-protocol chaining, history, TUI, and Neovim UX with zero external `grpcurl` or `protoc` dependencies.
- Existing HTTP workflows, HTTP v1 stdio contracts, and HTTP-only builds remain backward-compatible.
- Known limitations in this Beta iteration:
  - Unary RPCs only (streaming RPCs are rejected before RPC invocation).
  - Neovim and the standalone TUI require `transport = "native"`; `curl` transport, copy-as-curl, and load testing are not supported for gRPC.
  - Reflection and local-schema cache lifetimes in Neovim are bounded to each one-shot `nuntio transport --stdio` invocation.
- Deferred capabilities for future iterations: server/client/bidirectional streaming, gRPC load testing, schema/reflection-driven LSP completion, mutual TLS / client certificates, custom compression, and gRPC-Web.
