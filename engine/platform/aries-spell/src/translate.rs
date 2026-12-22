//! Optional offline translation through translateLocally (Bergamot models).
//!
//! Aries ships no translation models. When the `translateLocally` program is
//! not installed, or has no model for the language pair, [`Translator::detect`]
//! says so and the page keeps showing the original text. Nothing is sent to a
//! server.

use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// Name passed to `-m`, for example `en-de-tiny`.
    pub id: String,
    pub from: String,
    pub to: String,
}

pub struct Translator {
    program: String,
    models: Vec<Model>,
}

impl Translator {
    /// Looks for translateLocally and its installed models.
    /// `Err` carries the plain reason translation is unavailable.
    pub fn detect() -> Result<Self, String> {
        let program = "translateLocally".to_owned();
        let output = Command::new(&program)
            .arg("-l")
            .output()
            .map_err(|_| "translateLocally is not installed".to_owned())?;
        if !output.status.success() {
            return Err("translateLocally could not list its models".to_owned());
        }
        let models = parse_models(&String::from_utf8_lossy(&output.stdout));
        if models.is_empty() {
            return Err("translateLocally has no models installed".to_owned());
        }
        Ok(Self { program, models })
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    pub fn supports(&self, from: &str, to: &str) -> bool {
        self.model_for(from, to).is_some()
    }

    fn model_for(&self, from: &str, to: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.from == from && m.to == to)
    }

    /// Translates `text`; the text goes to the local process's stdin only.
    pub fn translate(&self, from: &str, to: &str, text: &str) -> Result<String, String> {
        let model = self
            .model_for(from, to)
            .ok_or_else(|| format!("no offline model for {from} to {to}"))?;
        let mut child = Command::new(&self.program)
            .args(["-m", &model.id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start translateLocally: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let input = text.to_owned();
        // Write from a thread so a large page cannot fill both pipes and stall.
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let output = child.wait_with_output().map_err(|e| e.to_string())?;
        let _ = writer.join();
        if !output.status.success() {
            return Err("translateLocally failed".to_owned());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
    }
}

/// Reads `translateLocally -l` lines. Model ids look like `en-de-tiny`;
/// lines that do not carry such an id are skipped.
fn parse_models(listing: &str) -> Vec<Model> {
    listing
        .split_whitespace()
        .filter_map(|token| {
            let mut parts = token.split('-');
            let (from, to) = (parts.next()?, parts.next()?);
            let ok = |s: &str| (2..=3).contains(&s.len()) && s.chars().all(|c| c.is_ascii_lowercase());
            (ok(from) && ok(to) && parts.next().is_some()).then(|| Model {
                id: token.to_owned(),
                from: from.to_owned(),
                to: to.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ids() {
        let models = parse_models("en-de-tiny\nde-en-base\nnot a model");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].to, "de");
    }
}
