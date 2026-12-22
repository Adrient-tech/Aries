// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Usage accounting: requests, tokens and an estimated cost per provider and
//! model. Providers differ in whether they report token counts in a stream,
//! so Aries counts about four characters per token and marks the numbers as
//! estimates. Local servers (Ollama, llama.cpp, LM Studio) cost nothing.

use std::collections::BTreeMap;
use std::path::PathBuf;

use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::files::{read_json, write_json};

#[derive(Debug, Clone, Default)]
struct Row {
    requests: u64,
    input_tokens: u64,
    output_tokens: u64,
    usd: f64,
}

/// Persistent usage totals.
pub struct UsageStore {
    path: PathBuf,
    rows: Mutex<BTreeMap<String, Row>>,
}

/// Rough list price in US dollars per million tokens (input, output).
/// Unknown models count as zero rather than guessing.
fn price(provider: &str, model: &str) -> (f64, f64) {
    if matches!(provider, "ollama" | "lmstudio" | "llamacpp" | "compatible") {
        return (0.0, 0.0);
    }
    let model = model.to_ascii_lowercase();
    let table: [(&str, (f64, f64)); 9] = [
        ("gpt-4o-mini", (0.15, 0.60)),
        ("gpt-4o", (2.50, 10.0)),
        ("claude-haiku", (1.0, 5.0)),
        ("claude-sonnet", (3.0, 15.0)),
        ("claude-opus", (15.0, 75.0)),
        ("deepseek", (0.27, 1.10)),
        ("mistral-small", (0.20, 0.60)),
        ("gemini-2.5-flash", (0.30, 2.50)),
        ("gemini", (1.25, 10.0)),
    ];
    table
        .iter()
        .find(|(prefix, _)| model.contains(prefix))
        .map_or((0.0, 0.0), |(_, p)| *p)
}

fn tokens(chars: usize) -> u64 {
    (chars as u64).div_ceil(4)
}

impl UsageStore {
    /// Loads totals from `path`.
    pub fn new(path: PathBuf) -> Self {
        let mut rows = BTreeMap::new();
        if let Some(Value::Array(list)) = read_json(&path).and_then(|v| v.get("rows").cloned()) {
            for item in list {
                let (Some(provider), Some(model)) = (
                    item.get("provider").and_then(Value::as_str),
                    item.get("model").and_then(Value::as_str),
                ) else {
                    continue;
                };
                let number = |key: &str| item.get(key).and_then(Value::as_u64).unwrap_or(0);
                rows.insert(
                    format!("{provider}/{model}"),
                    Row {
                        requests: number("requests"),
                        input_tokens: number("input_tokens"),
                        output_tokens: number("output_tokens"),
                        usd: item.get("usd").and_then(Value::as_f64).unwrap_or(0.0),
                    },
                );
            }
        }
        Self { path, rows: Mutex::new(rows) }
    }

    /// Counts one model request. Returns the estimated cost in USD of this request.
    pub fn record(&self, provider: &str, model: &str, input_chars: usize, output_chars: usize) -> f64 {
        let input = tokens(input_chars);
        let output = tokens(output_chars);
        let (in_price, out_price) = price(provider, model);
        let usd = (input as f64 * in_price + output as f64 * out_price) / 1_000_000.0;
        {
            let mut rows = self.rows.lock();
            let row = rows.entry(format!("{provider}/{model}")).or_default();
            row.requests += 1;
            row.input_tokens += input;
            row.output_tokens += output;
            row.usd += usd;
        }
        self.save();
        usd
    }

    /// Totals and one row per provider/model, for Settings.
    pub fn snapshot(&self) -> Value {
        let rows = self.rows.lock();
        let mut total = Row::default();
        let list: Vec<Value> = rows
            .iter()
            .map(|(key, row)| {
                total.requests += row.requests;
                total.input_tokens += row.input_tokens;
                total.output_tokens += row.output_tokens;
                total.usd += row.usd;
                let (provider, model) = key.split_once('/').unwrap_or((key.as_str(), ""));
                json!({"provider": provider, "model": model, "requests": row.requests,
                    "input_tokens": row.input_tokens, "output_tokens": row.output_tokens,
                    "usd": row.usd, "estimated": true})
            })
            .collect();
        json!({"rows": list, "total": {"requests": total.requests,
            "input_tokens": total.input_tokens, "output_tokens": total.output_tokens,
            "usd": total.usd, "estimated": true}})
    }

    /// Forgets all totals.
    pub fn reset(&self) {
        self.rows.lock().clear();
        self.save();
    }

    fn save(&self) {
        let value = {
            let rows = self.rows.lock();
            let list: Vec<Value> = rows
                .iter()
                .map(|(key, row)| {
                    let (provider, model) = key.split_once('/').unwrap_or((key.as_str(), ""));
                    json!({"provider": provider, "model": model, "requests": row.requests,
                        "input_tokens": row.input_tokens, "output_tokens": row.output_tokens, "usd": row.usd})
                })
                .collect();
            json!({"rows": list})
        };
        let _ = write_json(&self.path, &value);
    }
}
