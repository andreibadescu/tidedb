//! Structured logging. Every line carries a timestamp, level, node ID and message, as text
//! (default) or as one JSON object per line (`--log-format json`).

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

use crate::config::LogFormat;

/// Installs the global logger. `level` wins over `RUST_LOG`; the default is `info`.
pub fn init(format: LogFormat, level: Option<&str>, node_id: &str) -> anyhow::Result<()> {
    let filter = match level {
        Some(l) => EnvFilter::try_new(l)?,
        None => EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
    };
    let formatter = LineFormat {
        json: format == LogFormat::Json,
        node_id: node_id.to_string(),
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .event_format(formatter)
        .with_writer(std::io::stdout)
        .try_init()
        .map_err(|e| anyhow::anyhow!("cannot install logger: {e}"))
}

struct LineFormat {
    json: bool,
    node_id: String,
}

#[derive(Default)]
struct Fields(BTreeMap<String, Value>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), Value::from(value));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().into(), Value::from(value));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), Value::from(value));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), Value::from(value));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().into(), Value::from(value));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0
            .insert(field.name().into(), Value::from(format!("{value:?}")));
    }
}

impl<S, N> FormatEvent<S, N> for LineFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut timestamp = String::new();
        SystemTime.format_time(&mut Writer::new(&mut timestamp))?;
        let mut fields = Fields::default();
        event.record(&mut fields);
        let message = fields.0.remove("message").unwrap_or(Value::from(""));
        let meta = event.metadata();
        // Span names give context such as which request or loop produced the line.
        let spans: Vec<String> = ctx
            .event_scope()
            .map(|scope| scope.from_root().map(|s| s.name().to_string()).collect())
            .unwrap_or_default();
        if self.json {
            let mut obj = serde_json::Map::new();
            obj.insert("timestamp".into(), Value::from(timestamp));
            obj.insert("level".into(), Value::from(meta.level().as_str()));
            obj.insert("node_id".into(), Value::from(self.node_id.clone()));
            obj.insert("message".into(), message);
            obj.insert("target".into(), Value::from(meta.target()));
            if !spans.is_empty() {
                obj.insert("span".into(), Value::from(spans.join(":")));
            }
            for (k, v) in fields.0 {
                obj.entry(k).or_insert(v);
            }
            writeln!(writer, "{}", Value::Object(obj))
        } else {
            let message = message
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| message.to_string());
            write!(
                writer,
                "{timestamp} {:>5} node={} {}: {message}",
                meta.level(),
                short(&self.node_id),
                meta.target()
            )?;
            for (k, v) in fields.0 {
                match v {
                    Value::String(s) => write!(writer, " {k}={s}")?,
                    other => write!(writer, " {k}={other}")?,
                }
            }
            writeln!(writer)
        }
    }
}

/// First 8 characters of a node ID, for human-readable output.
pub fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}
