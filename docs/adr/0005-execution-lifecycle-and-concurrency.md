# ADR 0005: Execution Lifecycle and Concurrency

## Status
Accepted

## Context
API exploration requires explicit execution, responsive cancellation of long-running requests or SSE streams, safe concurrent execution without silently cancelling in-flight requests when switching focus, and clear separation between HTTP error statuses (e.g. `404`) and transport failures (e.g. TLS or connection failure).

## Decision
1. **Shared `ExecutionService` over Core `Executor`**:
   - Wraps core `Executor`, `ResponseStream`, and `CancelHandle` directly without invoking `nuntio run` as a subprocess.
   - Captures an immutable `ExecutionSnapshot` and `ResolvedRequest` before spawning so subsequent UI navigation, selection changes, or file refreshes never mutate an in-flight execution.
2. **Explicit Lifecycle Phases**:
   - `Preparing -> Connecting -> Receiving | Streaming -> Completed | Cancelled | Error`.
   - HTTP 4xx/5xx responses reach `ExecutionPhase::Completed` with their status code; network, TLS, timeout, and incomplete transfer failures reach `ExecutionPhase::Error(message)` with stable `TransportErrorKind` codes.
3. **Per-Execution Concurrency & Independent Inspection**:
   - `TuiApp` stores active and completed session executions in `executions: BTreeMap<String, LiveExecution>` and cancellation handles in `cancel_handles: BTreeMap<String, CancelHandle>`.
   - Changing the selected request never cancels an active request, and background updates for execution `A` never overwrite the response panel if the user is inspecting execution `B` or a historical record.
   - Quitting while executions are active displays an explicit confirmation overlay (`ConfirmQuitActive`) so network tasks are never abandoned silently.
4. **Bounded Memory & Incremental SSE Parsing**:
   - Response body retention is capped at `streaming.max_capture_size` with UTF-8-safe truncation while tracking exact total `received_bytes` separately.
   - Live SSE streams are parsed incrementally by `sse_parser::SseParser` into a bounded `VecDeque<SseEvent>` (`streaming.max_events`), separating display pause (`Space`) from network cancellation (`c`).

## Consequences
- Predictable memory usage on large responses and long-running SSE streams.
- Clean concurrency semantics ready for future multi-request workflow views without rewriting state management.
