//! Semantic page search: find pages you visited by meaning, not keywords.
//!
//! Pages are turned into vectors by an [`EmbeddingProvider`] (the AI crate
//! implements it; this crate has no model and makes no network calls). Vectors
//! are stored in SQLite and searched by a flat scan of dot products over unit
//! vectors. That is exact and needs no index to keep in sync; at 384
//! dimensions a scan of 50 000 pages reads about 77 MB and takes tens of
//! milliseconds. If a profile outgrows that, swap [`PageIndex::search`] for an
//! HNSW index (`hnsw_rs`) built from the same table; the stored data does not
//! change.
//!
//! Vectors from different models are never mixed: a search only looks at rows
//! written by the provider's current [`EmbeddingProvider::model_id`].

use std::sync::Arc;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::db::{Db, Result, StoreError, now};

/// Page text longer than this is cut before embedding (embedding models take
/// a few hundred tokens; the first part of a page carries its topic).
const MAX_EMBED_CHARS: usize = 4000;
const SNIPPET_CHARS: usize = 240;

/// Turns text into vectors. Implemented by the AI provider layer (a local
/// model or a provider's embedding endpoint).
pub trait EmbeddingProvider: Send + Sync {
    /// Names the model and version. Changing it makes older vectors invisible
    /// to search until the pages are indexed again.
    fn model_id(&self) -> &str;
    /// Length of every vector this provider returns.
    fn dimensions(&self) -> usize;
    /// One vector per input text, in order. May block (it runs on a worker
    /// thread, never the UI thread).
    fn embed(&self, texts: &[String]) -> std::result::Result<Vec<Vec<f32>>, String>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageHit {
    pub url: String,
    pub title: String,
    pub snippet: String,
    /// Cosine similarity, -1 to 1; higher is closer.
    pub score: f32,
}

pub struct PageIndex {
    db: Arc<Db>,
    provider: Arc<dyn EmbeddingProvider>,
}

fn normalize(vector: &mut [f32]) -> bool {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm < 1e-12 {
        return false;
    }
    for x in vector.iter_mut() {
        *x /= norm;
    }
    true
}

fn encode(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn dot_with_encoded(query: &[f32], blob: &[u8]) -> Option<f32> {
    if blob.len() != query.len() * 4 {
        return None;
    }
    Some(
        query
            .iter()
            .zip(blob.chunks_exact(4))
            .map(|(q, bytes)| q * f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .sum(),
    )
}

/// Keeps the `limit` best hits, best first.
fn keep_best(hits: &mut Vec<PageHit>, limit: usize) {
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(limit);
}

impl PageIndex {
    pub fn new(db: Arc<Db>, provider: Arc<dyn EmbeddingProvider>) -> PageIndex {
        PageIndex { db, provider }
    }

    /// Embeds and stores a page. `text` is the readable text of the page.
    /// Indexing the same address again replaces its vector.
    pub fn index_page(&self, url: &str, title: &str, text: &str) -> Result<()> {
        if url.is_empty() {
            return Err(StoreError::Invalid("empty address"));
        }
        let body: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let input: String = format!("{title}\n{body}").chars().take(MAX_EMBED_CHARS).collect();
        let mut vectors = self
            .provider
            .embed(&[input])
            .map_err(|_| StoreError::Invalid("embedding provider failed"))?;
        let mut vector = vectors.pop().ok_or(StoreError::Invalid("no vector returned"))?;
        if vector.len() != self.provider.dimensions() || !normalize(&mut vector) {
            return Err(StoreError::Invalid("embedding has the wrong length or is empty"));
        }
        let snippet: String = body.chars().take(SNIPPET_CHARS).collect();
        self.db.with(|conn| {
            conn.execute(
                "INSERT INTO page_vectors (url, title, snippet, model, dim, vector, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (url) DO UPDATE SET title = ?2, snippet = ?3, model = ?4,
                    dim = ?5, vector = ?6, indexed_at = ?7",
                params![
                    url,
                    title.trim(),
                    snippet,
                    self.provider.model_id(),
                    vector.len() as i64,
                    encode(&vector),
                    now()
                ],
            )
            .map(|_| ())
        })
    }

    /// The pages closest in meaning to `query`, best first.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<PageHit>> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut vectors = self
            .provider
            .embed(&[query.to_owned()])
            .map_err(|_| StoreError::Invalid("embedding provider failed"))?;
        let mut vector = vectors.pop().ok_or(StoreError::Invalid("no vector returned"))?;
        if vector.len() != self.provider.dimensions() || !normalize(&mut vector) {
            return Err(StoreError::Invalid("embedding has the wrong length or is empty"));
        }
        let model = self.provider.model_id().to_owned();
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT url, title, snippet, vector FROM page_vectors WHERE model = ?1 AND dim = ?2",
            )?;
            let mut rows = statement.query(params![model, vector.len() as i64])?;
            let mut hits: Vec<PageHit> = Vec::new();
            while let Some(row) = rows.next()? {
                let blob: Vec<u8> = row.get(3)?;
                let Some(score) = dot_with_encoded(&vector, &blob) else {
                    continue;
                };
                hits.push(PageHit {
                    url: row.get(0)?,
                    title: row.get(1)?,
                    snippet: row.get(2)?,
                    score,
                });
                // Trim now and then so memory stays at a few times `limit`.
                if hits.len() >= limit * 8 + 64 {
                    keep_best(&mut hits, limit);
                }
            }
            keep_best(&mut hits, limit);
            Ok(hits)
        })
    }

    pub fn remove(&self, url: &str) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM page_vectors WHERE url = ?1", [url]).map(|_| ()))
    }

    pub fn count(&self) -> Result<i64> {
        let model = self.provider.model_id().to_owned();
        self.db.with(|conn| {
            conn.query_row("SELECT count(*) FROM page_vectors WHERE model = ?1", [model], |row| row.get(0))
        })
    }

    /// Forgets pages not indexed by the current model (after a model change).
    pub fn drop_other_models(&self) -> Result<usize> {
        let model = self.provider.model_id().to_owned();
        self.db
            .with(|conn| conn.execute("DELETE FROM page_vectors WHERE model <> ?1", [model]))
    }

    pub fn clear(&self) -> Result<()> {
        self.db.with(|conn| conn.execute("DELETE FROM page_vectors", []).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts letters a-d: enough to give "aaa" and "bbb" different directions.
    struct Letters;

    impl EmbeddingProvider for Letters {
        fn model_id(&self) -> &str {
            "letters-1"
        }
        fn dimensions(&self) -> usize {
            4
        }
        fn embed(&self, texts: &[String]) -> std::result::Result<Vec<Vec<f32>>, String> {
            Ok(texts
                .iter()
                .map(|text| {
                    let mut v = vec![0.0f32; 4];
                    for c in text.chars() {
                        if let Some(i) = "abcd".find(c) {
                            v[i] += 1.0;
                        }
                    }
                    v
                })
                .collect())
        }
    }

    #[test]
    fn nearest_page_is_found_and_other_models_are_ignored() {
        let db = Db::open_in_memory().unwrap();
        let index = PageIndex::new(db.clone(), Arc::new(Letters));
        index.index_page("https://a.example/", "", "aaaa aa").unwrap();
        index.index_page("https://b.example/", "", "bbb bb").unwrap();
        let hits = index.search("aaa", 5).unwrap();
        assert_eq!(hits[0].url, "https://a.example/");
        assert!(hits[0].score > hits[1].score);
        assert_eq!(index.count().unwrap(), 2);
        db.with(|conn| conn.execute("UPDATE page_vectors SET model = 'old'", []).map(|_| ())).unwrap();
        assert!(index.search("aaa", 5).unwrap().is_empty());
        assert_eq!(index.drop_other_models().unwrap(), 2);
    }

    #[test]
    fn empty_text_is_refused_not_stored_as_a_zero_vector() {
        let index = PageIndex::new(Db::open_in_memory().unwrap(), Arc::new(Letters));
        assert!(index.index_page("https://z.example/", "", "zzz").is_err());
    }
}
