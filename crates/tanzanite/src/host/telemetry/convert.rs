//! Decode each wire format to the same generated OTLP types before projecting
//! the fields shared by the dashboard and CLI.
use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use base64::{engine::general_purpose::STANDARD, Engine};
use opentelemetry_proto::tonic::{
    collector::{
        logs::v1::ExportLogsServiceRequest, metrics::v1::ExportMetricsServiceRequest,
        trace::v1::ExportTraceServiceRequest,
    },
    common::v1::{any_value::Value as Any, AnyValue, KeyValue},
    logs::v1::LogRecord,
    metrics::v1::{
        exemplar::Value as Sample, metric::Data, number_data_point::Value as Number, Exemplar,
        Gauge, Metric, Sum,
    },
    resource::v1::Resource,
    trace::v1::{status::StatusCode as SpanStatus, Span},
};
use prost::Message;
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use super::{Record, Redactor, Signal};

const MAX_RECORDS: usize = 16_000;

fn request<T: DeserializeOwned + Message + Default>(
    binary: bool,
    bytes: &[u8],
    path: &[&str],
) -> Result<T, StatusCode> {
    if binary {
        return T::decode(bytes).map_err(|_| StatusCode::BAD_REQUEST);
    }
    // Serde also accepts positional arrays for structs. In OTLP an empty
    // array in place of a record must not become a fabricated, timestamped row.
    fn validate(value: &Value, path: &[&str]) -> Result<(), StatusCode> {
        let object = value.as_object().ok_or(StatusCode::BAD_REQUEST)?;
        if let Some((field, rest)) = path.split_first() {
            if let Some(children) = object.get(*field) {
                let children = children.as_array().ok_or(StatusCode::BAD_REQUEST)?;
                if children.len() > MAX_RECORDS {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                for child in children {
                    validate(child, rest)?;
                }
            }
        }
        Ok(())
    }
    let json = serde_json::from_slice(bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    validate(&json, path)?;
    serde_json::from_value(json).map_err(|_| StatusCode::BAD_REQUEST)
}

pub(super) fn decode(
    signal: Signal,
    binary: bool,
    bytes: &[u8],
    mask: &Redactor,
) -> Result<Vec<Record>, StatusCode> {
    let batch = match signal {
        Signal::Logs => Batch::Logs(request(
            binary,
            bytes,
            &["resourceLogs", "scopeLogs", "logRecords"],
        )?),
        Signal::Traces => Batch::Traces(request(
            binary,
            bytes,
            &["resourceSpans", "scopeSpans", "spans"],
        )?),
        Signal::Metrics => Batch::Metrics(request(
            binary,
            bytes,
            &["resourceMetrics", "scopeMetrics", "metrics"],
        )?),
    };
    project(batch, mask)
}

pub(super) enum Batch {
    Logs(ExportLogsServiceRequest),
    Traces(ExportTraceServiceRequest),
    Metrics(ExportMetricsServiceRequest),
}

pub(super) fn project(batch: Batch, mask: &Redactor) -> Result<Vec<Record>, StatusCode> {
    let mut out = Vec::new();
    match batch {
        Batch::Logs(batch) => {
            for group in batch.resource_logs {
                let service = service_name(group.resource, mask);
                for row in group.scope_logs.into_iter().flat_map(|s| s.log_records) {
                    push(&mut out, log(&service, row, mask))?;
                }
            }
        }
        Batch::Traces(batch) => {
            for group in batch.resource_spans {
                let service = service_name(group.resource, mask);
                for row in group.scope_spans.into_iter().flat_map(|s| s.spans) {
                    push(&mut out, span(&service, row, mask)?)?;
                }
            }
        }
        Batch::Metrics(batch) => {
            let mut remaining_buckets = super::BUCKET_CAPACITY;
            for group in batch.resource_metrics {
                let service = service_name(group.resource, mask);
                for row in group.scope_metrics.into_iter().flat_map(|s| s.metrics) {
                    metrics(&service, row, &mut out, mask, &mut remaining_buckets)?;
                }
            }
        }
    }
    Ok(out)
}

fn push(out: &mut Vec<Record>, record: Record) -> Result<(), StatusCode> {
    if out.len() >= MAX_RECORDS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    out.push(record);
    Ok(())
}

fn text(value: &str, limit: usize) -> &str {
    let mut end = limit.min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

// Mask before escaping, encoding or truncating. A cut-off value could
// otherwise leave a prefix of the secret in the retained dashboard history.
fn unpack(value: Option<&AnyValue>, depth: usize, mask: &Redactor) -> Value {
    if depth > 12 {
        return Value::Null;
    }
    match value.and_then(|v| v.value.as_ref()) {
        Some(Any::StringValue(s)) => Value::String(mask.redact(s)),
        Some(Any::BoolValue(b)) => json!(b),
        Some(Any::DoubleValue(n)) => json!(n),
        Some(Any::IntValue(n)) => json!(n),
        Some(Any::BytesValue(bytes)) => Value::String(STANDARD.encode(mask.redact_bytes(bytes))),
        Some(Any::ArrayValue(a)) => a
            .values
            .iter()
            .map(|v| unpack(Some(v), depth + 1, mask))
            .collect(),
        Some(Any::KvlistValue(kv)) => Value::Object(
            kv.values
                .iter()
                .map(|a| {
                    (
                        mask.redact(&a.key),
                        unpack(a.value.as_ref(), depth + 1, mask),
                    )
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

fn display(value: Option<&AnyValue>, mask: &Redactor) -> String {
    match unpack(value, 0, mask) {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => mask.redact(&other.to_string()),
    }
}

fn service_name(resource: Option<Resource>, mask: &Redactor) -> String {
    let name = resource
        .and_then(|r| r.attributes.into_iter().find(|a| a.key == "service.name"))
        .and_then(|a| a.value);
    let name = display(name.as_ref(), mask);
    if name.is_empty() {
        "unknown_service".into()
    } else {
        text(&name, 256).into()
    }
}

fn attributes(items: &[KeyValue], mask: &Redactor) -> Map<String, Value> {
    let mut attrs = Map::new();
    let mut remaining = 4096usize;
    for item in items.iter().take(64) {
        let key = mask.redact(&item.key);
        let key = text(&key, 256);
        if key.len() >= remaining {
            break;
        }
        let value = display(item.value.as_ref(), mask);
        let value = text(&value, remaining - key.len());
        attrs.insert(key.into(), json!(value));
        remaining -= key.len() + value.len();
    }
    attrs
}

fn id(bytes: &[u8], size: usize) -> Option<String> {
    if bytes.len() != size || bytes.iter().all(|&b| b == 0) {
        return None;
    }
    let mut hex = String::with_capacity(size * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}").unwrap();
    }
    Some(hex)
}

fn milliseconds(nanos: u64) -> f64 {
    if nanos == 0 {
        return SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as f64;
    }
    nanos as f64 / 1e6
}

fn log(service: &str, row: LogRecord, mask: &Redactor) -> Record {
    let time = milliseconds(if row.time_unix_nano == 0 {
        row.observed_time_unix_nano
    } else {
        row.time_unix_nano
    });
    let label = text(&mask.redact(&row.severity_text), 32).to_ascii_uppercase();
    let severity = match row.severity_number {
        1..=4 => "TRACE",
        5..=8 => "DEBUG",
        9..=12 => "INFO",
        13..=16 => "WARN",
        17..=20 => "ERROR",
        21..=24 => "FATAL",
        _ => match label.as_str() {
            "WARNING" => "WARN",
            "INFORMATION" | "" => "INFO",
            "CRITICAL" => "FATAL",
            other => other,
        },
    };
    let body = display(row.body.as_ref(), mask);
    let message = if body.is_empty() {
        text(&mask.redact(&row.event_name), 256).to_owned()
    } else {
        text(&body, 8192).to_owned()
    };
    let mut value = json!({
        "service": service, "time": time, "severity": severity,
        "message": message, "attributes": attributes(&row.attributes, mask)
    });
    if let Some(trace) = id(&row.trace_id, 16) {
        value["traceId"] = trace.into();
    }
    if let Some(span) = id(&row.span_id, 8) {
        value["spanId"] = span.into();
    }
    Record { time, value }
}

// Row limits alone don't bound repeated nested details. Also cap each
// projected array and include local omissions in the sender's drop count.
fn bounded_details<T, const MAX_ITEMS: usize, const MAX_BYTES: usize>(
    record: &mut Value,
    key: &str,
    dropped_key: &str,
    items: Vec<T>,
    dropped: u32,
    project: impl Fn(T) -> Option<Value>,
) {
    let total = items.len() as u64 + u64::from(dropped);
    let mut details = Vec::new();
    let mut bytes = 2; // brackets
    for item in items.into_iter().filter_map(project).take(MAX_ITEMS) {
        bytes += item.to_string().len() + usize::from(!details.is_empty());
        if bytes > MAX_BYTES {
            break;
        }
        details.push(item);
    }
    if total > details.len() as u64 {
        record[dropped_key] = (total - details.len() as u64).into();
    }
    if !details.is_empty() {
        record[key] = Value::Array(details);
    }
}

fn detail_attributes(detail: &mut Value, items: &[KeyValue], dropped: u32, mask: &Redactor) {
    let attrs = attributes(items, mask);
    let dropped = u64::from(dropped) + (items.len() - attrs.len()) as u64;
    if dropped > 0 {
        detail["droppedAttributesCount"] = dropped.into();
    }
    detail["attributes"] = Value::Object(attrs);
}

fn span(service: &str, row: Span, mask: &Redactor) -> Result<Record, StatusCode> {
    let trace = id(&row.trace_id, 16).ok_or(StatusCode::BAD_REQUEST)?;
    let span = id(&row.span_id, 8).ok_or(StatusCode::BAD_REQUEST)?;
    let time = milliseconds(row.start_time_unix_nano);
    // Subtract before converting to a float to preserve sub-microsecond spans.
    let duration = if row.start_time_unix_nano == 0 {
        0
    } else {
        row.end_time_unix_nano
            .saturating_sub(row.start_time_unix_nano)
    };
    let status = row.status.unwrap_or_default();
    let mut attrs = attributes(&row.attributes, mask);
    if !status.message.is_empty() {
        attrs.insert(
            "otel.status_description".into(),
            text(&mask.redact(&status.message), 1024).into(),
        );
    }
    let name = mask.redact(&row.name);
    let mut value = json!({
        "service": service, "traceId": trace, "spanId": span, "start": time,
        "name": if name.is_empty() { "Unnamed span" } else { text(&name, 512) },
        "duration": duration as f64 / 1e6, "error": status.code() == SpanStatus::Error,
        "attributes": attrs
    });
    if let Some(parent) = id(&row.parent_span_id, 8) {
        value["parentSpanId"] = parent.into();
    }
    bounded_details::<_, 64, 16384>(
        &mut value,
        "events",
        "droppedEventsCount",
        row.events,
        row.dropped_events_count,
        |event| {
            if event.name.is_empty() {
                return None;
            }
            let timestamp = if event.time_unix_nano == 0 {
                time
            } else {
                milliseconds(event.time_unix_nano)
            };
            let mut detail = json!({
                "time": timestamp, "name": text(&mask.redact(&event.name), 512)
            });
            detail_attributes(
                &mut detail,
                &event.attributes,
                event.dropped_attributes_count,
                mask,
            );
            Some(detail)
        },
    );
    bounded_details::<_, 64, 16384>(
        &mut value,
        "links",
        "droppedLinksCount",
        row.links,
        row.dropped_links_count,
        |link| {
            // A malformed reference should not discard the rest of the span.
            let trace = id(&link.trace_id, 16)?;
            let span = id(&link.span_id, 8)?;
            let mut detail = json!({"traceId": trace, "spanId": span});
            if !link.trace_state.is_empty() {
                detail["traceState"] = text(&mask.redact(&link.trace_state), 512).into();
            }
            if link.flags != 0 {
                detail["flags"] = link.flags.into();
            }
            detail_attributes(
                &mut detail,
                &link.attributes,
                link.dropped_attributes_count,
                mask,
            );
            Some(detail)
        },
    );
    Ok(Record { time, value })
}

fn exemplar(sample: Exemplar, time: f64, unit: &str, mask: &Redactor) -> Option<Value> {
    let value = match sample.value? {
        Sample::AsDouble(n) if n.is_finite() => json!(n),
        Sample::AsInt(n) => json!(n),
        _ => return None,
    };
    let time = if sample.time_unix_nano == 0 {
        time
    } else {
        milliseconds(sample.time_unix_nano)
    };
    let mut detail = json!({"time":time, "value":value, "unit":unit});
    detail_attributes(&mut detail, &sample.filtered_attributes, 0, mask);
    if let Some(trace) = id(&sample.trace_id, 16) {
        detail["traceId"] = trace.into();
    }
    if let Some(span) = id(&sample.span_id, 8) {
        detail["spanId"] = span.into();
    }
    Some(detail)
}

fn metrics(
    service: &str,
    metric: Metric,
    out: &mut Vec<Record>,
    mask: &Redactor,
    remaining_buckets: &mut usize,
) -> Result<(), StatusCode> {
    let name = mask.redact(&metric.name);
    let name = text(&name, 256);
    let unit = mask.redact(&metric.unit);
    let unit = text(&unit, 64);
    let mut point = |time: f64,
                     attrs: &[KeyValue],
                     name: &str,
                     series_unit: &str,
                     value: f64,
                     buckets: Option<Value>,
                     exemplars: Vec<Exemplar>| {
        if !value.is_finite() {
            return Ok(());
        }
        let mut value = json!({
            "service": service, "time": time, "name": name, "unit": series_unit,
            "value": value, "attributes": attributes(attrs, mask)
        });
        if let Some(buckets) = buckets {
            value["distribution"] = buckets;
        }
        // Histogram samples keep the original instrument's unit and live on
        // the count point next to the buckets, never on the derived mean.
        bounded_details::<_, 16, 8192>(
            &mut value,
            "exemplars",
            "droppedExemplarsCount",
            exemplars,
            0,
            |sample| exemplar(sample, time, unit, mask),
        );
        push(out, Record { time, value })
    };
    let mut distribution = |ts,
                            attrs: &[KeyValue],
                            flags: u32,
                            count: u64,
                            sum: Option<f64>,
                            buckets: Vec<Value>,
                            exemplars| {
        if flags & 1 != 0 {
            return Ok(());
        }
        *remaining_buckets = remaining_buckets
            .checked_sub(buckets.len())
            .ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
        let time = milliseconds(ts);
        let data = (!buckets.is_empty()).then(|| json!({"unit":unit,"buckets":buckets}));
        point(
            time,
            attrs,
            &format!("{name}.count"),
            "1",
            count as f64,
            data,
            exemplars,
        )?;
        if let Some(sum) = sum.filter(|_| count != 0) {
            point(
                time,
                attrs,
                &format!("{name}.mean"),
                unit,
                sum / count as f64,
                None,
                Vec::new(),
            )?;
        }
        Ok::<_, StatusCode>(())
    };
    match metric.data {
        Some(Data::Gauge(Gauge { data_points }) | Data::Sum(Sum { data_points, .. })) => {
            for p in data_points {
                if p.flags & 1 != 0 {
                    // NO_RECORDED_VALUE
                    continue;
                }
                let value = match p.value {
                    Some(Number::AsDouble(n)) => n,
                    Some(Number::AsInt(n)) => n as f64,
                    None => continue,
                };
                point(
                    milliseconds(p.time_unix_nano),
                    &p.attributes,
                    name,
                    unit,
                    value,
                    None,
                    p.exemplars,
                )?;
            }
        }
        Some(Data::Histogram(series)) => {
            for p in series.data_points {
                let buckets = explicit_buckets(&p.explicit_bounds, &p.bucket_counts, p.count)?;
                distribution(
                    p.time_unix_nano,
                    &p.attributes,
                    p.flags,
                    p.count,
                    p.sum,
                    buckets,
                    p.exemplars,
                )?;
            }
        }
        Some(Data::ExponentialHistogram(series)) => {
            for p in series.data_points {
                let buckets = exponential_buckets(&p)?;
                distribution(
                    p.time_unix_nano,
                    &p.attributes,
                    p.flags,
                    p.count,
                    p.sum,
                    buckets,
                    p.exemplars,
                )?;
            }
        }
        Some(Data::Summary(series)) => {
            for p in series.data_points {
                distribution(
                    p.time_unix_nano,
                    &p.attributes,
                    p.flags,
                    p.count,
                    Some(p.sum),
                    Vec::new(),
                    Vec::new(),
                )?;
            }
        }
        None => {}
    }
    Ok(())
}

// Keep one distribution on the count data point, preserving the existing
// count/mean series and their timestamps. None denotes an open-ended bound.
const MAX_BUCKETS: usize = 512;

fn explicit_buckets(bounds: &[f64], counts: &[u64], total: u64) -> Result<Vec<Value>, StatusCode> {
    if counts.is_empty() && bounds.is_empty() {
        return Ok(Vec::new());
    }
    if counts.len() > MAX_BUCKETS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if counts.len() != bounds.len() + 1
        || bounds.iter().any(|v| !v.is_finite())
        || bounds.windows(2).any(|w| w[0] >= w[1])
        || counts.iter().try_fold(0u64, |a, b| a.checked_add(*b)) != Some(total)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(counts
        .iter()
        .enumerate()
        .map(|(i, count)| {
            let lower = i.checked_sub(1).and_then(|index| bounds.get(index));
            json!({"lower":lower,"upper":bounds.get(i),"count":count})
        })
        .collect())
}

fn exponential_buckets(
    p: &opentelemetry_proto::tonic::metrics::v1::ExponentialHistogramDataPoint,
) -> Result<Vec<Value>, StatusCode> {
    if p.positive.is_none() && p.negative.is_none() && p.zero_count == 0 {
        return Ok(Vec::new());
    }
    let size = [&p.negative, &p.positive]
        .into_iter()
        .flatten()
        .map(|b| b.bucket_counts.len())
        .sum::<usize>();
    if size + 1 > MAX_BUCKETS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if !(-10..=20).contains(&p.scale) || p.zero_threshold < 0.0 || !p.zero_threshold.is_finite() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut result = Vec::new();
    let mut total = p.zero_count;
    let step = 2f64.powi(-p.scale);
    for (side, negative) in [(&p.negative, true), (&p.positive, false)] {
        if !negative {
            result.push(
                json!({"lower":-p.zero_threshold,"upper":p.zero_threshold,"count":p.zero_count}),
            );
        }
        if let Some(side) = side {
            for (i, count) in side.bucket_counts.iter().enumerate() {
                let index = f64::from(side.offset) + i as f64;
                let lo = (index * step).exp2().max(p.zero_threshold);
                let hi = ((index + 1.0) * step).exp2();
                let (lower, upper) = if negative { (-hi, -lo) } else { (lo, hi) };
                result.push(json!({"lower":lower,"upper":upper,"count":count}));
                total = total.checked_add(*count).ok_or(StatusCode::BAD_REQUEST)?;
            }
        }
        if negative {
            result.reverse();
        }
    }
    if total != p.count {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(result)
}

#[cfg(test)]
mod exemplar_tests {
    use super::*;

    #[test]
    fn metric_samples_keep_their_own_units_and_trace_context_in_both_formats() {
        let mut metrics = Vec::new();
        for kind in ["sum", "gauge", "histogram", "exponentialHistogram"] {
            let mut point = if matches!(kind, "sum" | "gauge") {
                json!({"asDouble": 12.5})
            } else {
                json!({"count": "2", "sum": 25})
            };
            point["timeUnixNano"] = "9000000".into();
            point["exemplars"] = json!([
                {"asDouble": 15.5, "timeUnixNano":"8000000",
                 "traceId":"1234567890ABCDEF1234567890ABCDEF", "spanId":"1234567890ABCDEF",
                 "filteredAttributes":[{"key":"private-key","value":{"stringValue":"private-value"}}]},
                {"asInt":"9", "traceId":"00000000000000000000000000000000", "spanId":"1234"}
            ]);
            metrics.push(json!({"name":kind,"unit":"ms",(kind):{"dataPoints":[point]}}));
        }
        let batch = json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":metrics}]}]});
        let json = serde_json::to_vec(&batch).unwrap();
        let proto = serde_json::from_value::<ExportMetricsServiceRequest>(batch)
            .unwrap()
            .encode_to_vec();
        let mask = Redactor::new(["private".to_owned()]);
        for (binary, body) in [(false, json), (true, proto)] {
            let records = decode(Signal::Metrics, binary, &body, &mask).unwrap();
            assert_eq!(records.len(), 6);
            for index in [0, 1, 2, 4] {
                let point = &records[index].value;
                assert_eq!(point["unit"], if index < 2 { "ms" } else { "1" });
                assert_eq!(
                    point["exemplars"],
                    json!([
                        {"value":15.5, "time":8.0, "unit":"ms",
                         "traceId":"1234567890abcdef1234567890abcdef", "spanId":"1234567890abcdef",
                         "attributes":{"***-key":"***-value"}},
                        {"value":9, "time":9.0, "unit":"ms", "attributes":{}}
                    ])
                );
            }
            for index in [3, 5] {
                assert!(records[index].value.get("exemplars").is_none());
            }
        }
    }

    #[test]
    fn invalid_or_excess_samples_do_not_drop_the_metric() {
        use opentelemetry_proto::tonic::metrics::v1::NumberDataPoint;
        let mut exemplars = vec![
            Exemplar::default(),
            Exemplar {
                value: Some(Sample::AsDouble(f64::NAN)),
                ..Default::default()
            },
        ];
        exemplars.extend((0..17).map(|n| Exemplar {
            value: Some(Sample::AsInt(n)),
            ..Default::default()
        }));
        let gauge = Gauge {
            data_points: vec![NumberDataPoint {
                value: Some(Number::AsInt(1)),
                exemplars,
                ..Default::default()
            }],
        };
        let metric = Metric {
            data: Some(Data::Gauge(gauge)),
            ..Default::default()
        };
        let mut rows = Vec::new();
        let mut budget = 0;
        metrics("api", metric, &mut rows, &Redactor::default(), &mut budget).unwrap();
        assert_eq!(rows[0].value["value"], 1.0);
        assert_eq!(rows[0].value["exemplars"].as_array().unwrap().len(), 16);
        assert_eq!(rows[0].value["droppedExemplarsCount"], 3);
    }
}
