# ADR 0008: First-Class Server-Streaming gRPC (Beta)

- **Status**: Accepted
- **Date**: 2026-12-14
- **Supersedes / Extends**: Extends [ADR 0007](0007-grpc-unary-requests.md)

## Context

ADR 0007 introduced first-class unary gRPC support using direct HTTP/2 channel execution, dynamic protobuf reflection and local `.proto`/protoset schemas, canonical protobuf JSON serialization, separated initial metadata and trailers, and stdio protocol v2. At that stage, all streaming RPCs (server-streaming, client-streaming, and bidirectional-streaming) were explicitly rejected prior to network invocation.

Server-streaming RPCs (`rpc Watch(Req) returns (stream Reply)`) are widely used in production gRPC services for paginated feeds, event watches, log tails, and progress updates. Unlike client-streaming and bidirectional-streaming RPCs, a server-streaming RPC still takes **one** request message — fitting naturally into Nuntio's declarative `.http` / `.rest` request block syntax without introducing new document syntax.

## Decision

### 1. Declarative syntax and method classification

Server-streaming RPCs use the exact same `GRPC` request syntax as unary RPCs. The RPC shape is discovered from the resolved protobuf `MethodDescriptor` (via server reflection or local `# @proto` / `# @protoset` schemas):

- Unary (`!is_client_streaming() && !is_server_streaming()`): keeps strict unary cardinality (exactly 1 message on `OK`, 0 messages on non-OK).
- Server-streaming (`!is_client_streaming() && is_server_streaming()`): executes via `ResponseStream::GrpcStream(Box<GrpcServerResponseStream>)`.
- Client-streaming and bidirectional-streaming (`is_client_streaming()`): continue to be rejected before opening the application RPC with `TransportErrorKind::UnsupportedFeature` (CLI exit code `2`) and message:
  `Client-streaming and bidirectional-streaming gRPC methods are not supported yet.`

### 2. Incremental HTTP/2 framing and canonical NDJSON emission

`GrpcServerResponseStream` drives the Tonic HTTP/2 response body incrementally on every `next_chunk().await` call:

1. Response headers are validated immediately (`HTTP 200`, `application/grpc[+proto]`, `grpc-encoding: identity` if present) and surfaced in `ResponseHead::grpc_server_stream_open(...)` **before** waiting for body frames or trailers.
2. HTTP/2 `DATA` frames are appended into a bounded frame buffer and decoded incrementally via `try_pop_grpc_frame` (5-byte gRPC length-prefixed framing; compressed flag `!= 0` rejected cleanly).
3. Each complete protobuf message is decoded dynamically using `prost_reflect::DynamicMessage` (with on-demand `google.protobuf.Any` descriptor discovery when reflection is active), encoded as canonical single-line protobuf JSON terminated with `\n` (NDJSON), and yielded immediately to the caller.
4. `head.grpc.stream_messages` is incremented as each message is decoded so live counters, cancellation records, and interruption records always report the exact number of delivered messages.
5. When HTTP/2 signals EOF, `GrpcServerResponseStream` rejects truncated trailing frame bytes, requires a valid `grpc-status` trailer (or Trailers-Only initial headers), separates initial metadata from trailers, and finalizes `ResponseHead` (`finalize_grpc_server_stream`).

Valid server-streaming edge cases are preserved faithfully:
- **Zero-message `OK` streams**: valid (`0` chunks, `status = OK`, `messages = 0`).
- **Partial messages followed by non-OK trailer status**: already-emitted messages are preserved, and the terminal non-OK status, sanitized `grpc-message`, and trailers are recorded on the finalized `ResponseHead` (completed response: exit `0`, or exit `4` with `--fail-on-http-error`).
- **Trailers-Only responses**: handled without fabricating empty body chunks.

### 3. Unified deadline and mid-stream cancellation

A single absolute `Instant` deadline bounds the entire lifecycle (channel establishment, TLS, schema resolution, request encoding, HTTP/2 response headers, and every subsequent streamed message until trailers arrive). Local cancellation (`CancelHandle` / `SIGINT` / `SIGTERM` / Neovim `:Nuntio cancel`) drops the HTTP/2 response stream immediately (`RST_STREAM`), sets `CompletionState::Cancelled`, and terminates without orphaned tasks or hangs.

### 4. Backward-compatible CLI output, stdio v2, and capabilities

To preserve byte-for-byte compatibility with HTTP v1 and unary gRPC v2 golden outputs, server-streaming metadata uses strictly optional additive fields omitted on unary RPCs:

- `--output body`: streams NDJSON lines directly to stdout as messages arrive.
- `--output json` (schema v2): adds `"streaming": true` and `"messages": [...]` (parsed JSON array of decoded messages) while keeping the raw NDJSON in `response.body`.
- `--output jsonl` and `nuntio transport --stdio` (protocol v2):
  - `headers` record includes `"streaming": true` when server-streaming (omitted on unary).
  - `chunk` records flush immediately as each NDJSON line arrives (base64-encoded).
  - `end` record includes `"messages": N` (omitted on unary) alongside terminal `grpc_status`, `grpc_status_name`, `grpc_message`, and `trailers`.
- `nuntio capabilities --json`: adds `features.grpc.server_streaming: true` when built with the `grpc` feature (`false` under `--no-default-features`), while keeping `features.grpc.streaming: false` until client and bidirectional streaming are also implemented.

### 5. Assertions, chaining, and Neovim live UX

- Both Rust (`jsonpath::parse_json_or_ndjson`) and Lua (`nuntio.parser.jsonpath.decode_json_or_ndjson`) keep single JSON documents unchanged and parse multi-line NDJSON (2+ JSON lines) as a zero-indexed JSON array so `# @assert body $[0].field == ...` and `{{stream_req.response.body.$[1].field}}` work identically across CLI and Neovim.
- `lua/nuntio/transport/native.lua` detects `streaming == true` on v2 `headers`, emits throttled `on_stream` updates with `stream = { state = "open", kind = "grpc", bytes, messages }`, renders live NDJSON with JSON syntax highlighting and `gRPC STREAMING` status in Neovim's response buffer, and preserves already-received messages when cancelled or interrupted mid-stream.

## Consequences

### Positive

- First-class server-streaming gRPC works in `.http` / `.rest` documents with zero new syntax, across reflection (`v1`/`v1alpha`) and local `# @proto` / `# @protoset` schemas, over both plaintext HTTP/2 and TLS.
- True incremental streaming end-to-end (server → Tonic HTTP/2 → Rust `ResponseStream` → stdio v2 JSONL → Neovim live buffer) with prompt mid-stream cancellation and unified deadlines.
- Zero breaking changes to HTTP v1, unary gRPC v2, or `--no-default-features` HTTP-only builds.

### Negative / Trade-offs

- Client-streaming and bidirectional-streaming RPCs remain unsupported and require multi-message request input design in a future iteration.
- Single-message server streams parse as a single JSON object under `parse_json_or_ndjson` rather than a 1-element array (matching single-object JSON semantics); callers that need guaranteed array wrapping in automation can consume `--output json`'s `response.messages` field.
- Bounded in-memory frame buffers prevent unbounded memory growth per message (`MAX_GRPC_RESPONSE_BYTES`) and Neovim's streaming ring cap (`ui.response.max_size`) bounds live buffer growth for infinite streams.
