# Observability (OpenTelemetry, W3C Trace Context): specifications

Retrieved 2026-12-17. Used by: GitHub issue #9 (metrics and tracing export), PLAN §4 "Observability"
bullet ("OpenTelemetry export is optional"); crates `fsfast-engine` (`src/stats.rs`), `fsfast-py`
(`src/filesystem.rs` `stats()`), every HTTP backend via `fsfast-http-transport`, `fsfast-s3` (`src/sigv4.rs`).

Versions: opentelemetry-specification v1.63.0, semantic-conventions v1.46.0, opentelemetry-proto v1.12.0
(all latest release tags on 2026-12-17); Rust crates at the current crates.io releases.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| otel-spec-overview.md | OTel architecture: signals, API vs SDK, context, resources | https://github.com/open-telemetry/opentelemetry-specification/blob/v1.63.0/specification/overview.md | Apache-2.0 |
| otel-spec-trace-api.md | Tracing API: Tracer, Span, SpanContext, SpanKind, status, links | .../v1.63.0/specification/trace/api.md | Apache-2.0 |
| otel-spec-trace-sdk.md | Tracing SDK: samplers, span processors (batch), exporters, limits | .../v1.63.0/specification/trace/sdk.md | Apache-2.0 |
| otel-spec-metrics-api.md | Metrics API: Meter, Counter, Histogram, UpDownCounter, observable instruments | .../v1.63.0/specification/metrics/api.md | Apache-2.0 |
| otel-spec-metrics-data-model.md | Metrics data model: Sum/Gauge/Histogram/ExponentialHistogram, temporality | .../v1.63.0/specification/metrics/data-model.md | Apache-2.0 |
| otel-spec-metrics-sdk.md | Metrics SDK: views, aggregation, readers, exemplars, cardinality limits | .../v1.63.0/specification/metrics/sdk.md | Apache-2.0 |
| otel-spec-protocol-exporter.md | OTLP exporter configuration (`OTEL_EXPORTER_OTLP_*`, endpoints, protocols, retry) | .../v1.63.0/specification/protocol/exporter.md | Apache-2.0 |
| otel-spec-configuration-sdk-environment-variables.md | All `OTEL_*` SDK environment variables (`OTEL_SDK_DISABLED`, samplers, BSP, metrics export interval) | .../v1.63.0/specification/configuration/sdk-environment-variables.md | Apache-2.0 |
| otel-spec-context-api-propagators.md | Propagators API (TextMapPropagator, `OTEL_PROPAGATORS`, W3C defaults) | .../v1.63.0/specification/context/api-propagators.md | Apache-2.0 |
| otel-spec-baggage-api.md | Baggage API | .../v1.63.0/specification/baggage/api.md | Apache-2.0 |
| otel-spec-resource-sdk.md | Resource SDK (`service.name`, `OTEL_RESOURCE_ATTRIBUTES`, detectors) | .../v1.63.0/specification/resource/sdk.md | Apache-2.0 |
| otel-spec-common-attributes.md | Attribute types and limits (`common/README.md`) | .../v1.63.0/specification/common/README.md | Apache-2.0 |
| otlp-specification.md | OTLP protocol: gRPC and HTTP/protobuf/JSON transports, retries, throttling, partial success (moved out of the spec repo into opentelemetry-proto `docs/specification.md`) | https://github.com/open-telemetry/opentelemetry-proto/blob/v1.12.0/docs/specification.md | Apache-2.0 |
| otlp-proto-README.md | opentelemetry-proto overview and maturity of each message | https://github.com/open-telemetry/opentelemetry-proto/blob/v1.12.0/README.md | Apache-2.0 |
| proto/opentelemetry/proto/{common,resource,trace,metrics}/v1/*.proto, proto/opentelemetry/proto/collector/{trace,metrics}/v1/*_service.proto | Machine-readable OTLP messages and services (traces + metrics; logs/profiles omitted) | https://github.com/open-telemetry/opentelemetry-proto/tree/v1.12.0/opentelemetry/proto | Apache-2.0 |
| semconv/docs/http/{README,http-spans,http-metrics}.md | HTTP client span and metric conventions (Stable): `http.client.request.duration`, `http.request.method`, `http.response.status_code`, `http.request.resend_count`, `server.address`, `url.full` | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/http | Apache-2.0 |
| semconv/docs/rpc/{README,rpc-spans,rpc-metrics}.md | RPC span/metric conventions | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/rpc | Apache-2.0 |
| semconv/docs/object-stores/{README,s3}.md | Object-store conventions; only AWS S3 is defined (`aws.s3.bucket`, `aws.s3.key`, `aws.s3.upload_id`, `aws.s3.part_number`, ...), status Development | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/object-stores | Apache-2.0 |
| semconv/docs/cloud-providers/{README,aws-sdk}.md | AWS SDK client span conventions (`aws-api` RPC system, `aws.request_id`) | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/cloud-providers | Apache-2.0 |
| semconv/docs/general/{trace,metrics,naming,recording-errors,attribute-requirement-level}.md | General rules: naming, units, `error.type`, span status, requirement levels | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/general | Apache-2.0 |
| semconv/docs/resource/{service,cloud}.md | Resource attributes `service.*`, `cloud.*` | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/resource | Apache-2.0 |
| semconv/docs/registry/attributes/{http,url,server,error,network,rpc,aws,gcp,cloud,file,nfs}.md | Attribute registry entries for the namespaces fsfast would emit | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/docs/registry/attributes | Apache-2.0 |
| semconv/model/{http,rpc,aws,gcp,url,server,error,network,nfs,file}/*.yaml | Machine-readable semconv model (weaver YAML) for the same namespaces | https://github.com/open-telemetry/semantic-conventions/tree/v1.46.0/model | Apache-2.0 |
| w3c-trace-context-l1.md | W3C Trace Context (Recommendation, 23 Nov 2021): `traceparent`/`tracestate` headers | https://www.w3.org/TR/trace-context/ | W3C Software and Document License (notice kept; converted with pandoc) |
| w3c-trace-context-l2.md | W3C Trace Context Level 2 (Candidate Recommendation Draft, 28 Mar 2024): adds the `random` trace-flag | https://www.w3.org/TR/trace-context-2/ | W3C Software and Document License |
| w3c-baggage.md | W3C Baggage (Candidate Recommendation Snapshot, 30 May 2024): `baggage` header | https://www.w3.org/TR/baggage/ | W3C Software and Document License |
| rust-opentelemetry-0.33.1-README.md | `opentelemetry` crate (API) README | https://crates.io/crates/opentelemetry/0.33.1 (README from the published .crate) | Apache-2.0 |
| rust-opentelemetry_sdk-0.33.1-README.md | `opentelemetry_sdk` crate README | https://crates.io/crates/opentelemetry_sdk/0.33.1 | Apache-2.0 |
| rust-opentelemetry-otlp-0.33.1-README.md | `opentelemetry-otlp` exporter crate README | https://crates.io/crates/opentelemetry-otlp/0.33.1 | Apache-2.0 |
| rust-tracing-opentelemetry-0.34.0-README.md | `tracing-opentelemetry` bridge (tracing spans -> OTel) README | https://crates.io/crates/tracing-opentelemetry/0.34.0 | MIT |

`...` above abbreviates `https://github.com/open-telemetry/opentelemetry-specification/blob`.
The OTel, semconv and proto repositories are Apache-2.0 (LICENSE checked at each tag). The W3C documents are
under the W3C Software and Document License (the "permissive document license" linked from each
document's copyright line), which allows copying and modification with the notice; each file starts
with a comment naming its source and licence.

## Not committed (fetch with scripts/fetch-specs.sh)
None: everything in this group is redistributable.

## Notes for implementers
- What exists: `crates/fsfast-engine/src/stats.rs` (`Stats`, `LatencyHistogram`, `RequestRecord`,
  `HistogramSnapshot`) feeds `fs.stats()` (`crates/fsfast-py/src/filesystem.rs`). An OTel export
  would map those counters onto the stable HTTP client metrics (`http.client.request.duration` in
  seconds, histogram; `http.client.request.body.size`/`response.body.size`; `http.client.active_requests`)
  and add fsfast-specific metrics under a custom namespace, following semconv/docs/general/naming.md and metrics.md.
  **Check:** `LatencyHistogram` buckets must be convertible to explicit-bucket or exponential histograms
  (otel-spec-metrics-data-model.md), and request counts should stay low-cardinality (no paths as attributes).
- Spans: HTTP client spans (`http-spans.md`, Stable) name the attributes for each request; retries map to
  `http.request.resend_count`, and S3 operations can add the Development-status `aws.s3.*` attributes
  (`object-stores/s3.md`). There are **no GCS or Azure Blob object-store conventions** in v1.46.0; only
  `gcp.client.service` in the gcp registry. SMB/SFTP have no conventions; `rpc-spans.md` is the closest fit.
- Propagation: W3C `traceparent`/`tracestate`/`baggage` headers. `crates/fsfast-s3/src/sigv4.rs` already
  leaves `traceparent`, `tracestate`, `baggage` and `x-amzn-trace-id` out of SigV4 signing (matches
  botocore), so injecting them after signing is safe for S3. **Check** the same for GCS/Azure signing paths.
- Export: `opentelemetry-otlp` (HTTP/protobuf or gRPC) honours the `OTEL_EXPORTER_OTLP_*` variables
  (otel-spec-protocol-exporter.md); `OTEL_SDK_DISABLED` and `OTEL_PROPAGATORS` are in the env-var spec.
  `tracing-opentelemetry` 0.34 bridges the existing `tracing` spans, so instrumentation stays on `tracing` and
  the OTel crates can sit behind an optional Cargo feature (PLAN: "OpenTelemetry export is optional").
  Keep the export thread off the tokio I/O runtime's hot path and make it fork-safe (PLAN §10 risks: fork and threading pitfalls).
- Python side: when `opentelemetry-api` is installed in Python, users expect fsfast spans to join the
  caller's current context; that needs reading the Python context's `traceparent` at the PyO3 boundary.
  Reference: the `opentelemetry-instrumentation-botocore` and `-aiohttp-client` packages (s3fs/gcsfs stacks).
