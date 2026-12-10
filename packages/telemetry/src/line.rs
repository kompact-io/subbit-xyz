//! The one log line format: one JSON object per event,
//! `{"timestamp","level","target","type","fields","spans"}` (`type` is the message).
//! Rendered for people: `<UTC date-time> <LEVEL> <component> <type> {fields.., "spans"}`.
//! Bridged `log` records carry their own target and level, without `log.*` fields.
//!
//! Field values stay JSON: numbers and bools as such, and a `%` value whose text is a JSON
//! object or array (`%serde_json::json!(..)`) inlined rather than quoted. Anything else is a
//! string. Log values with `%` (Display), never `?` (Debug).

use std::fmt::{self, Write as _};

use serde_json::{Map, Value};
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_log::NormalizeEvent;
use tracing_subscriber::{
    field::RecordFields,
    fmt::{
        FmtContext, FormatEvent, FormatFields, FormattedFields,
        format::Writer,
        time::{FormatTime, SystemTime},
    },
    registry::LookupSpan,
};

/// Formats span fields as a JSON object, so [`Line`] can read them back.
pub struct Fields;

impl<'w> FormatFields<'w> for Fields {
    fn format_fields<R: RecordFields>(&self, mut writer: Writer<'w>, fields: R) -> fmt::Result {
        let mut map = Map::new();
        fields.record(&mut Collect(&mut map));
        write!(writer, "{}", Value::Object(map))
    }

    fn add_fields(
        &self,
        current: &'w mut FormattedFields<Self>,
        fields: &tracing::span::Record<'_>,
    ) -> fmt::Result {
        let mut map = parse_object(&current.fields);
        fields.record(&mut Collect(&mut map));
        current.fields = Value::Object(map).to_string();
        Ok(())
    }
}

pub struct Line {
    pub json: bool,
    pub ansi: bool,
    pub component: Option<String>,
}

impl<S, N> FormatEvent<S, N> for Line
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
        let mut stamp = String::new();
        SystemTime.format_time(&mut Writer::new(&mut stamp))?;

        // A bridged `log` record: its real target and level, not `log`, and
        // none of the `log.*` bookkeeping fields.
        let normalized = event.normalized_metadata();
        let meta = normalized.as_ref().unwrap_or_else(|| event.metadata());
        let mut fields = Map::new();
        event.record(&mut Collect(&mut fields));
        if normalized.is_some() {
            fields.retain(|k, _| !k.starts_with("log."));
        }
        let kind = match fields.remove("message") {
            Some(Value::String(message)) => message,
            Some(other) => other.to_string(),
            None => meta.target().to_owned(),
        };

        let spans: Vec<Value> = ctx
            .event_scope()
            .into_iter()
            .flat_map(|scope| scope.from_root())
            .map(|span| {
                let mut entry = Map::new();
                entry.insert("name".into(), span.name().into());
                if let Some(f) = span.extensions().get::<FormattedFields<N>>() {
                    entry.extend(parse_object(&f.fields));
                }
                Value::Object(entry)
            })
            .collect();

        let level = meta.level();
        let mut out = String::new();
        if self.json {
            let mut entries = vec![
                ("timestamp", Value::from(stamp)),
                ("level", level.as_str().into()),
                ("target", meta.target().into()),
                ("type", kind.into()),
                ("fields", Value::Object(fields)),
            ];
            if !spans.is_empty() {
                entries.push(("spans", spans.into()));
            }
            write_entries(&mut out, entries.iter(), false)?;
            return writeln!(writer, "{out}");
        }

        let mut body = fields;
        if !spans.is_empty() {
            body.insert("spans".into(), spans.into());
        }
        if !body.is_empty() {
            out.push(' ');
            write_value(&mut out, &Value::Object(body), self.ansi)?;
        }
        let level = level.as_str();
        // RFC 3339 to the second: `2026-12-09T11:25:49Z`.
        let time = stamp.get(..19).map_or(stamp.clone(), |s| format!("{s}Z"));
        let component = self.component.as_deref().unwrap_or(meta.target());
        if self.ansi {
            writeln!(
                writer,
                "{DIM}{time}{RESET} {}{level:<5}{RESET} {KEY}{component}{RESET} {BOLD}{kind}{RESET}{out}",
                level_colour(meta.level()),
            )
        } else {
            writeln!(writer, "{time} {level:<5} {component} {kind}{out}")
        }
    }
}

/// `entries` as one JSON object, in the order given.
fn write_entries<'a>(
    out: &mut String,
    entries: impl Iterator<Item = &'a (&'a str, Value)>,
    ansi: bool,
) -> fmt::Result {
    out.push('{');
    for (i, (k, v)) in entries.enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_key(out, k, ansi)?;
        write_value(out, v, ansi)?;
    }
    out.push('}');
    Ok(())
}

fn write_key(out: &mut String, key: &str, ansi: bool) -> fmt::Result {
    let key = Value::from(key);
    if ansi {
        write!(out, "{KEY}{key}{RESET}:")
    } else {
        write!(out, "{key}:")
    }
}

const RESET: &str = "\x1b[0m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const KEY: &str = "\x1b[36m";
const STRING: &str = "\x1b[32m";

fn level_colour(level: &Level) -> &'static str {
    match *level {
        Level::ERROR => "\x1b[1;31m",
        Level::WARN => "\x1b[1;33m",
        Level::INFO => "\x1b[1;34m",
        Level::DEBUG => "\x1b[1;35m",
        Level::TRACE => "\x1b[1;2m",
    }
}

/// `value` as compact JSON, keys and strings coloured when `ansi`.
fn write_value(out: &mut String, value: &Value, ansi: bool) -> fmt::Result {
    match value {
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_key(out, k, ansi)?;
                write_value(out, v, ansi)?;
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(out, v, ansi)?;
            }
            out.push(']');
        }
        Value::String(_) if ansi => write!(out, "{STRING}{value}{RESET}")?,
        other => write!(out, "{other}")?,
    }
    Ok(())
}

fn parse_object(text: &str) -> Map<String, Value> {
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

struct Collect<'a>(&'a mut Map<String, Value>);

impl Collect<'_> {
    fn put(&mut self, field: &Field, value: Value) {
        self.0.insert(field.name().to_owned(), value);
    }
}

impl Visit for Collect<'_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field, value.into());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, value.into());
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        let value = i64::try_from(value).map_or_else(|_| value.to_string().into(), Value::from);
        self.put(field, value);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        let value = u64::try_from(value).map_or_else(|_| value.to_string().into(), Value::from);
        self.put(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, value.into());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, value.into());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.put(field, value.to_string().into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let text = format!("{value:?}");
        let value = if text.starts_with(['{', '[']) {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        } else {
            Value::String(text)
        };
        self.put(field, value);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buf {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture(json: bool, f: impl FnOnce()) -> String {
        capture_as(json, Some("echo-test"), f)
    }

    fn capture_as(json: bool, component: Option<&str>, f: impl FnOnce()) -> String {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .fmt_fields(Fields)
            .event_format(Line {
                json,
                ansi: false,
                component: component.map(Into::into),
            })
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
    }

    fn emit() {
        let event = serde_json::json!({ "kind": "dead", "inputs": ["ab#0"] });
        let span = tracing::info_span!("submit", round = 3);
        let _guard = span.enter();
        tracing::warn!(event = %event, n = 5, name = %"x", "tx");
    }

    #[test]
    fn text_is_time_level_component_message_fields() {
        let out = capture(false, emit);
        let (time, rest) = out.split_once(' ').unwrap();
        assert_time(time);
        let body = rest.strip_prefix("WARN  echo-test tx ").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            serde_json::json!({
                "event": { "kind": "dead", "inputs": ["ab#0"] },
                "n": 5,
                "name": "x",
                "spans": [{ "name": "submit", "round": 3 }],
            })
        );
    }

    #[test]
    fn json_inlines_json_values() {
        let out = capture(true, emit);
        assert!(out.starts_with(r#"{"timestamp":"#), "{out}");
        let line: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(line["type"], "tx");
        assert_eq!(line["level"], "WARN");
        assert_eq!(line["target"], module_path!());
        assert_eq!(line["fields"]["event"]["inputs"][0], "ab#0");
        assert_eq!(line["fields"]["n"], 5);
        assert_eq!(line["spans"][0]["round"], 3);
    }

    /// `2026-12-09T11:25:49Z`.
    fn assert_time(time: &str) {
        let b = time.as_bytes();
        assert_eq!(b.len(), 20, "{time}");
        for (i, c) in b.iter().enumerate() {
            match i {
                4 | 7 => assert_eq!(*c, b'-', "{time}"),
                10 => assert_eq!(*c, b'T', "{time}"),
                13 | 16 => assert_eq!(*c, b':', "{time}"),
                19 => assert_eq!(*c, b'Z', "{time}"),
                _ => assert!(c.is_ascii_digit(), "{time}"),
            }
        }
    }

    /// What `LogTracer` does with a record from a `log` user such as pingora.
    fn emit_log() {
        let record = tracing_log::log::Record::builder()
            .target("pingora_core::server")
            .level(tracing_log::log::Level::Info)
            .module_path(Some("pingora_core::server"))
            .file(Some("src/server/mod.rs"))
            .line(Some(42))
            .args(format_args!("Bootstrap starting"))
            .build();
        tracing_log::format_trace(&record).unwrap();
    }

    #[test]
    fn text_bridged_log_has_real_target_and_no_log_fields() {
        let out = capture_as(false, None, emit_log);
        let (time, rest) = out.split_once(' ').unwrap();
        assert_time(time);
        assert_eq!(rest, "INFO  pingora_core::server Bootstrap starting\n");
    }

    #[test]
    fn json_bridged_log_has_real_target_and_no_log_fields() {
        let out = capture_as(true, None, emit_log);
        let line: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(line["target"], "pingora_core::server");
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["type"], "Bootstrap starting");
        assert_eq!(line["fields"], serde_json::json!({}));
    }
}
