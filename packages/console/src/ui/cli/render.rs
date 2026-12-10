//! The one place the CLI prints. Every command hands its result to
//! `Render`; nothing else calls `println!`/`eprintln!`.
//!
//! - **stdout is data**: pretty JSON under `--json`, otherwise a human
//!   view (tables, aligned fields, long hashes shortened unless `--full`).
//! - **stderr is narration**: progress, confirmations, errors.
//!
//! The human view is generic over `serde_json::Value`, so a new command
//! needs no formatting code: serialize it and call `out`. Use `out_as`
//! when the human view should be a projection of the full value.

use std::io::IsTerminal;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::Error;

pub struct Render {
    json: bool,
    full: bool,
    color: bool,
}

impl Render {
    pub fn new(json: bool, full: bool) -> Self {
        let color = !json
            && std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal()
            && std::env::var_os("NO_COLOR").is_none();
        Self { json, full, color }
    }

    pub fn out(&self, value: &impl Serialize) -> Result<(), Error> {
        self.out_as(value, value)
    }

    pub fn out_as(&self, full: &impl Serialize, human: &impl Serialize) -> Result<(), Error> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(full)?);
        } else {
            print!("{}", self.text(&serde_json::to_value(human)?));
        }
        Ok(())
    }

    /// Rows by group, then what hides channels when there are none. JSON is
    /// the whole `ChannelList`.
    pub fn channel_list(&self, list: &crate::ChannelList) -> Result<(), Error> {
        if self.json {
            return self.document(list);
        }
        let mut out = String::new();
        for g in list.groups.iter().filter(|g| g.count > 0) {
            let name = format!("{} ({})", g.kind.label(), g.count);
            out.push_str(&self.paint("1", &name));
            out.push('\n');
            let rows: Vec<Value> = g
                .rows
                .iter()
                .map(|r| {
                    let note = match (&r.need, &r.in_flight, &r.elapse_from) {
                        (Some(n), _, _) => match &n.by {
                            Some(by) => format!("{} before {by}", n.action),
                            None => n.action.to_string(),
                        },
                        (_, Some(f), _) => match &f.tx {
                            Some(tx) => format!("tx {tx}"),
                            None => "queued".to_string(),
                        },
                        (_, _, Some(at)) => format!("elapse {at}"),
                        _ => String::new(),
                    };
                    serde_json::json!({
                        "consumer": r.row.consumer, "provider": r.row.provider,
                        "tag": r.row.tag_text, "state": r.row.state,
                        "finality": r.row.finality, "note": note,
                    })
                })
                .collect();
            out.push_str(&self.text(&Value::Array(rows)));
        }
        if out.is_empty() {
            out.push_str(&self.none());
            let h = &list.hidden;
            for (n, what) in [
                (h.by_search, "excluded by the search"),
                (h.in_known, "more with --scope known"),
                (h.in_all, "more with --scope all"),
            ] {
                if n > 0 {
                    out.push_str(&format!("{n} {what}\n"));
                }
            }
        }
        print!("{out}");
        Ok(())
    }

    /// Always JSON: for commands whose output is a document (`export`).
    pub fn document(&self, value: &impl Serialize) -> Result<(), Error> {
        println!("{}", serde_json::to_string_pretty(value)?);
        Ok(())
    }

    /// Bare on stdout so it pipes cleanly; `{"<what>": ...}` under `--json`.
    pub fn secret(&self, what: &str, value: &str) -> Result<(), Error> {
        if self.json {
            println!("{}", serde_json::json!({ what: value }));
        } else {
            println!("{value}");
        }
        Ok(())
    }

    /// Stderr.
    pub fn note(&self, msg: impl std::fmt::Display) {
        eprintln!("{} {msg}", self.paint("2", "·"));
    }

    pub fn warn(&self, msg: impl std::fmt::Display) {
        eprintln!("{} {msg}", self.paint("33", "!"));
    }

    pub fn error(&self, e: &Error) {
        if self.json {
            eprintln!("{}", serde_json::json!({ "error": e.to_string() }));
        } else {
            eprintln!("{} {e}", self.paint("31;1", "error:"));
        }
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    pub(crate) fn text(&self, v: &Value) -> String {
        match v {
            Value::Array(a) if a.is_empty() => self.none(),
            Value::Array(a) if a.iter().all(Value::is_object) => self.table(a),
            Value::Array(a) => a.iter().map(|x| self.cell(x) + "\n").collect(),
            Value::Object(m) if m.is_empty() => self.none(),
            Value::Object(m) => self.fields(m, 0),
            Value::Null => self.none(),
            scalar => self.cell(scalar) + "\n",
        }
    }

    fn none(&self) -> String {
        self.paint("2", "(none)") + "\n"
    }

    /// Columns are the union of keys, first-seen order.
    fn table(&self, rows: &[Value]) -> String {
        let mut cols: Vec<&String> = Vec::new();
        for row in rows.iter().filter_map(Value::as_object) {
            for k in row.keys() {
                if !cols.contains(&k) {
                    cols.push(k);
                }
            }
        }
        let cells: Vec<Vec<String>> = rows
            .iter()
            .map(|r| {
                cols.iter()
                    .map(|c| self.cell(r.get(*c).unwrap_or(&Value::Null)))
                    .collect()
            })
            .collect();
        let widths: Vec<usize> = cols
            .iter()
            .enumerate()
            .map(|(i, c)| {
                cells
                    .iter()
                    .map(|r| r[i].chars().count())
                    .chain([c.chars().count()])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let line = |cells: Vec<String>, paint: Option<&str>| {
            let mut out = String::new();
            for (i, c) in cells.iter().enumerate() {
                let last = i + 1 == cells.len();
                let pad = if last {
                    0
                } else {
                    widths[i] - c.chars().count() + 2
                };
                out += &match paint {
                    Some(code) => self.paint(code, c),
                    None => c.clone(),
                };
                out += &" ".repeat(pad);
            }
            out + "\n"
        };
        let mut out = line(
            cols.iter()
                .map(|c| c.to_uppercase().replace('_', " "))
                .collect(),
            Some("2"),
        );
        for r in cells {
            out += &line(r, None);
        }
        out
    }

    /// Nested values indented beneath their key.
    fn fields(&self, m: &Map<String, Value>, depth: usize) -> String {
        let pad = "  ".repeat(depth);
        let width = m.keys().map(|k| k.chars().count()).max().unwrap_or(0);
        let mut out = String::new();
        for (k, v) in m {
            let key = self.paint("2", &format!("{k:<width$}"));
            match v {
                Value::Object(inner) if !inner.is_empty() => {
                    out += &format!(
                        "{pad}{}\n{}",
                        self.paint("2", k),
                        self.fields(inner, depth + 1)
                    );
                }
                Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_object) => {
                    out += &format!("{pad}{}\n", self.paint("2", k));
                    out += &self
                        .table(a)
                        .lines()
                        .map(|l| format!("{pad}  {l}\n"))
                        .collect::<String>();
                }
                _ => out += &format!("{pad}{key}  {}\n", self.cell(v)),
            }
        }
        out
    }

    fn cell(&self, v: &Value) -> String {
        match v {
            Value::Null => "-".into(),
            Value::Bool(b) => if *b { "yes" } else { "no" }.into(),
            Value::Number(n) => n.to_string(),
            Value::String(s) => self.short(s),
            Value::Array(a) if a.is_empty() => "-".into(),
            Value::Array(a) => a
                .iter()
                .map(|x| self.cell(x))
                .collect::<Vec<_>>()
                .join(", "),
            Value::Object(m) if m.is_empty() => "-".into(),
            Value::Object(_) => v.to_string(),
        }
    }

    fn short(&self, s: &str) -> String {
        if self.full {
            s.to_string()
        } else {
            crate::fmt::short(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(full: bool) -> Render {
        Render {
            json: false,
            full,
            color: false,
        }
    }

    #[test]
    fn rows_become_an_aligned_table() {
        let v = json!([{"label": "alice", "vkh": "ab".repeat(14)}, {"label": "bo", "vkh": "cd".repeat(14)}]);
        let out = r(false).text(&v);
        let mut lines = out.lines();
        assert_eq!(lines.next().unwrap(), "LABEL  VKH");
        assert_eq!(lines.next().unwrap(), "alice  abababab…ababab");
        assert!(lines.next().unwrap().starts_with("bo     cdcdcdcd…"));
    }

    #[test]
    fn full_keeps_whole_hashes() {
        let h = "ab".repeat(14);
        assert!(r(true).text(&json!([{"vkh": h.clone()}])).contains(&h));
    }

    #[test]
    fn objects_align_and_nest() {
        let out = r(false)
            .text(&json!({"floe_url": "https://x.io", "provider_mode": false, "net": {"a": 1}}));
        assert!(out.contains("floe_url       https://x.io"));
        assert!(out.contains("provider_mode  no"));
        assert!(out.contains("net\n  a  1"));
    }

    #[test]
    fn empty_and_scalars() {
        assert_eq!(r(false).text(&json!([])), "(none)\n");
        assert_eq!(r(false).text(&json!(true)), "yes\n");
        assert_eq!(r(false).text(&json!(["a", "b"])), "a\nb\n");
    }
}
