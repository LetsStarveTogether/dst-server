#![allow(dead_code)]

use dst_server::runtime::telemetry::LogEvent;
use opentelemetry_proto::tonic::{
    common::v1::{KeyValue, any_value::Value as AnyValue},
    resource::v1::Resource,
};
use serde_json::Value;

pub(crate) fn attribute<'a>(values: &'a [KeyValue], name: &str) -> Option<&'a AnyValue> {
    values
        .iter()
        .find(|value| value.key == name)
        .and_then(|value| value.value.as_ref())
        .and_then(|value| value.value.as_ref())
}

pub(crate) fn resource_attr<'a>(
    resource: Option<&'a Resource>,
    name: &str,
) -> Option<&'a AnyValue> {
    attribute(&resource?.attributes, name)
}

pub(crate) fn log_event(
    event_name: impl Into<String>,
    body: Value,
    observed_timestamp_ns: u64,
) -> LogEvent {
    LogEvent {
        trace: None,
        event_name: event_name.into(),
        body,
        observed_timestamp_ns,
        severity_text: "INFO".into(),
        attributes: Default::default(),
    }
}
