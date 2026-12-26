//! In-memory structured log, queryable through the `log.*` capabilities.
//!
//! `tracing` events are captured by a [`Layer`] into a ring buffer so agents can read
//! engine and script output over JSON-RPC without scraping a terminal.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

use bevy::{
    ecs::resource::Resource,
    log::tracing_subscriber::{
        self,
        field::Visit,
        layer::{Context, Layer, SubscriberExt},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::EngineError;

/// How many entries are kept by default.
pub const DEFAULT_CAPACITY: usize = 2000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct LogEntry {
    /// Milliseconds since the engine started.
    pub t_ms: u64,
    /// `TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR`.
    pub level: &'static str,
    /// Module path of the caller (e.g. `bevy_render::renderer`).
    pub target: String,
    pub message: String,
    /// Origin when the record was written by a script: `"lua:scripts/main.lua"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

struct Inner {
    ring: VecDeque<LogEntry>,
    /// Entries evicted by the ring since start.
    dropped: u64,
    start: Instant,
}

/// Shared handle; cheap to clone. Insert it as a resource *before* adding `LogPlugin`.
#[derive(Clone)]
pub struct LogBuffer(Arc<Mutex<Inner>>);

#[derive(Resource, Clone)]
pub struct LogBufferRes(pub LogBuffer);

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            ring: VecDeque::with_capacity(capacity),
            dropped: 0,
            start: Instant::now(),
        })))
    }

    pub fn push(&self, level: &'static str, target: &str, message: String, origin: Option<String>) {
        let Ok(mut inner) = self.0.lock() else { return };
        let t_ms = inner.start.elapsed().as_millis() as u64;
        if inner.ring.len() == inner.ring.capacity() && inner.ring.pop_front().is_some() {
            inner.dropped += 1;
        }
        inner.ring.push_back(LogEntry {
            t_ms,
            level,
            target: target.to_string(),
            message,
            origin,
        });
    }

    /// Append a line from outside `tracing` (e.g. a script's `print`).
    pub fn info_from(&self, origin: &str, message: impl Into<String>) {
        self.push("INFO", "script", message.into(), Some(origin.to_string()));
    }

    /// Push a text message with an explicit level (used by the script hosts for `engine.log.*`).
    pub fn log(&self, level: LogLevel, origin: Option<&str>, message: impl Into<String>) {
        self.push(
            level.as_str(),
            "script",
            message.into(),
            origin.map(str::to_string),
        );
    }

    /// Read up to `limit` entries at or above `min_level`, newest last.
    pub fn tail(
        &self,
        limit: usize,
        min_level: LogLevel,
        filter: Option<&str>,
    ) -> (Vec<LogEntry>, u64) {
        let Ok(inner) = self.0.lock() else {
            return (Vec::new(), 0);
        };
        let needle = filter.map(str::to_ascii_lowercase);
        let mut out: Vec<LogEntry> = inner
            .ring
            .iter()
            .filter(|e| LogLevel::parse(e.level).at_least(min_level))
            .filter(|e| {
                needle
                    .as_ref()
                    .is_none_or(|n| e.message.to_ascii_lowercase().contains(n))
            })
            .cloned()
            .collect();
        if out.len() > limit {
            out.drain(..out.len() - limit);
        }
        (out, inner.dropped)
    }

    /// Everything ever captured (for end-of-run reports), regardless of level.
    pub fn errors(&self) -> Vec<LogEntry> {
        let Ok(inner) = self.0.lock() else {
            return Vec::new();
        };
        inner
            .ring
            .iter()
            .filter(|e| matches!(e.level, "ERROR" | "WARN"))
            .cloned()
            .collect()
    }

    /// Entries currently held.
    pub fn len(&self) -> usize {
        self.0.lock().map_or(0, |inner| inner.ring.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drop every entry. Returns how many there were.
    pub fn clear(&self) -> usize {
        let Ok(mut inner) = self.0.lock() else {
            return 0;
        };
        let count = inner.ring.len();
        inner.ring.clear();
        count
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    Default,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Bevy `LogPlugin` level for this filter level.
    pub fn to_bevy_level(self) -> bevy::log::Level {
        match self {
            LogLevel::Trace => bevy::log::Level::TRACE,
            LogLevel::Debug => bevy::log::Level::DEBUG,
            LogLevel::Info => bevy::log::Level::INFO,
            LogLevel::Warn => bevy::log::Level::WARN,
            LogLevel::Error => bevy::log::Level::ERROR,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "TRACE" => Self::Trace,
            "DEBUG" => Self::Debug,
            "WARN" => Self::Warn,
            "ERROR" => Self::Error,
            _ => Self::Info,
        }
    }

    fn at_least(self, min: Self) -> bool {
        self >= min
    }
}

struct MessageVisitor(String);

impl Visit for MessageVisitor {
    fn record_debug(
        &mut self,
        field: &bevy::log::tracing::field::Field,
        value: &dyn std::fmt::Debug,
    ) {
        if field.name() == "message" {
            use std::fmt::Write;
            let _ = write!(self.0, "{value:?}");
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            use std::fmt::Write;
            let _ = write!(self.0, "{}={:?}", field.name(), value);
        }
    }
}

static ACTIVE_BUFFER: std::sync::OnceLock<Mutex<LogBuffer>> = std::sync::OnceLock::new();
static LOG_PLUGIN_INSTALLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Bind `buffer` as the process-wide tracing sink for subsequent `bevy::log` events.
pub fn set_active_buffer(buffer: LogBuffer) {
    let cell = ACTIVE_BUFFER.get_or_init(|| Mutex::new(buffer.clone()));
    if let Ok(mut guard) = cell.lock() {
        *guard = buffer;
    }
}

/// Claim one-time `LogPlugin` installation for this process (`E-08`).
/// Returns `true` only for the first `Engine::build` call so repeated in-process
/// test runs do not spam `Could not set global logger` on stderr.
pub fn claim_log_plugin_install() -> bool {
    !LOG_PLUGIN_INSTALLED.swap(true, std::sync::atomic::Ordering::AcqRel)
}

struct BufferLayer;

impl<S: SubscriberExt + for<'a> tracing_subscriber::registry::LookupSpan<'a>> Layer<S>
    for BufferLayer
{
    fn on_event(&self, event: &bevy::log::tracing::Event<'_>, _ctx: Context<'_, S>) {
        let Some(cell) = ACTIVE_BUFFER.get() else {
            return;
        };
        let buffer = match cell.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => return,
        };
        let metadata = event.metadata();
        let mut visitor = MessageVisitor(String::new());
        event.record(&mut visitor);
        let level = match *metadata.level() {
            bevy::log::tracing::Level::TRACE => "TRACE",
            bevy::log::tracing::Level::DEBUG => "DEBUG",
            bevy::log::tracing::Level::INFO => "INFO",
            bevy::log::tracing::Level::WARN => "WARN",
            bevy::log::tracing::Level::ERROR => "ERROR",
        };
        buffer.push(level, metadata.target(), visitor.0, None);
    }
}

/// `LogPlugin::custom_layer` hook: attaches the active dynamic buffer sink.
pub fn layer(app: &mut bevy::prelude::App) -> Option<bevy::log::BoxedLayer> {
    let buffer = app.world().get_resource::<LogBufferRes>()?.0.clone();
    set_active_buffer(buffer);
    Some(Box::new(BufferLayer))
}

pub fn to_value(entries: &[LogEntry], dropped: u64) -> Value {
    json!({ "entries": entries, "dropped": dropped })
}

pub fn parse_level(value: Option<Value>) -> Result<LogLevel, EngineError> {
    match value {
        None | Some(Value::Null) => Ok(LogLevel::Info),
        Some(Value::String(s)) => {
            serde_json::from_value::<LogLevel>(Value::String(s)).map_err(|_| {
                EngineError::invalid_params(
                    "unknown log level; use one of trace, debug, info, warn, error",
                )
            })
        }
        Some(v) => serde_json::from_value(v)
            .map_err(|e| EngineError::invalid_params(format!("invalid log level: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_newest_and_counts_dropped() {
        let buffer = LogBuffer::new(3);
        for i in 0..5 {
            buffer.push("INFO", "t", format!("m{i}"), None);
        }
        let (entries, dropped) = buffer.tail(10, LogLevel::Trace, None);
        assert_eq!(dropped, 2);
        assert_eq!(
            entries
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>(),
            vec!["m2", "m3", "m4"]
        );
        let (filtered, _) = buffer.tail(10, LogLevel::Error, None);
        assert!(filtered.is_empty());
    }

    #[test]
    fn tail_filters_by_text_and_limit() {
        let buffer = LogBuffer::new(10);
        buffer.push("ERROR", "a", "sprite missing".into(), None);
        buffer.push("INFO", "b", "all good".into(), None);
        let (hits, _) = buffer.tail(10, LogLevel::Trace, Some("MISSING"));
        assert_eq!(hits.len(), 1);
        let (last, _) = buffer.tail(1, LogLevel::Trace, None);
        assert_eq!(last[0].message, "all good");
    }
}
