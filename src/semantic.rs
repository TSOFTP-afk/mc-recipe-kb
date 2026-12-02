use std::{
    collections::{HashMap, HashSet},
    fs,
    net::IpAddr,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::http::Uri;

use crate::{Error, Recipe, Result};

const MODEL: &str = "Qwen3-Embedding-4B-Q4_K_M.gguf";
const DIMENSIONS: usize = 2560;
const INSTRUCTION: &str = concat!(
    "Instruct: Given a Minecraft player question, retrieve the recipes that match ",
    "the requested output, ingredients, and crafting station.\nQuery: "
);
const MAX_MANIFEST: u64 = 8 * 1024 * 1024;
const MAX_MATRIX: u64 = 256 * 1024 * 1024;
const MAX_EMBEDDING_RESPONSE: u64 = 256 * 1024;

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    model: String,
    dimensions: usize,
    rows: usize,
    corpus_sha256: String,
    matrix_file: PathBuf,
    matrix_sha256: String,
    entries: Vec<IndexEntry>,
}

#[derive(Deserialize)]
struct IndexEntry {
    id: String,
    sha256: String,
    row: usize,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    model: String,
    data: Vec<Embedding>,
}

#[derive(Deserialize)]
struct Embedding {
    index: usize,
    embedding: Vec<f32>,
}

/// Local query embeddings and a verified index of immutable recipe definitions.
pub struct SemanticRuntime {
    client: ureq::Agent,
    endpoint: Uri,
    vectors: Vec<f32>,
    rows: HashMap<String, HashMap<String, usize>>,
}

impl SemanticRuntime {
    /// Open the multi-version 4B index and configure a local llama.cpp endpoint.
    /// The endpoint can be a server origin or its `/v1/embeddings` URL.
    pub fn open(index: &Path, endpoint: &str) -> Result<Self> {
        let endpoint = embeddings_endpoint(endpoint)?;
        let index = index.canonicalize()?;
        let directory = index
            .parent()
            .ok_or_else(|| invalid("missing index directory"))?;
        let manifest: Manifest = serde_json::from_slice(&read_bounded(&index, MAX_MANIFEST)?)?;
        if manifest.schema_version != 1
            || manifest.model != MODEL
            || manifest.dimensions != DIMENSIONS
            || manifest.rows == 0
            || !is_hash(&manifest.corpus_sha256)
            || !is_hash(&manifest.matrix_sha256)
        {
            return Err(invalid("invalid 4B recipe index manifest"));
        }
        if !manifest
            .matrix_file
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(invalid(
                "semantic matrix path must be relative to the manifest",
            ));
        }
        let matrix = directory.join(&manifest.matrix_file).canonicalize()?;
        if !matrix.starts_with(directory) {
            return Err(invalid(
                "semantic matrix must be inside the index directory",
            ));
        }
        let raw = read_bounded(&matrix, MAX_MATRIX)?;
        if format!("{:x}", Sha256::digest(&raw)) != manifest.matrix_sha256 {
            return Err(invalid("semantic matrix SHA-256 mismatch"));
        }
        let vectors = decode_matrix(&raw, manifest.rows, manifest.dimensions)?;
        let mut rows: HashMap<String, HashMap<String, usize>> = HashMap::new();
        let mut covered = HashSet::new();
        for entry in manifest.entries {
            if entry.id.is_empty() || !is_hash(&entry.sha256) || entry.row >= manifest.rows {
                return Err(invalid("invalid recipe-to-vector mapping"));
            }
            let prior = rows
                .entry(entry.id)
                .or_default()
                .insert(entry.sha256, entry.row);
            if prior.is_some() {
                return Err(invalid("duplicate recipe-to-vector mapping"));
            }
            covered.insert(entry.row);
        }
        if covered.len() != manifest.rows {
            return Err(invalid("semantic matrix contains unmapped rows"));
        }
        let client = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .into();
        Ok(Self {
            client,
            endpoint,
            vectors,
            rows,
        })
    }

    pub fn model(&self) -> &str {
        MODEL
    }

    pub(crate) fn rank(
        &self,
        text: &str,
        recipes: &[Recipe],
        limit: usize,
    ) -> Result<Vec<(usize, f32)>> {
        let candidates: Vec<_> = recipes
            .iter()
            .enumerate()
            .filter_map(|(index, recipe)| {
                self.rows
                    .get(&recipe.id)?
                    .get(&recipe.evidence.sha256)
                    .map(|row| (index, *row))
            })
            .collect();
        if limit == 0 || candidates.is_empty() {
            return Ok(Vec::new());
        }
        let query = self.embed(text)?;
        let mut scores: Vec<_> = candidates
            .into_iter()
            .map(|(index, row)| {
                let start = row * DIMENSIONS;
                let cosine: f32 = self.vectors[start..start + DIMENSIONS]
                    .iter()
                    .zip(&query)
                    .map(|(left, right)| left * right)
                    .sum();
                (index, cosine.clamp(-1.0, 1.0))
            })
            .collect();
        scores.sort_unstable_by(|(left_id, left), (right_id, right)| {
            right.total_cmp(left).then(left_id.cmp(right_id))
        });
        scores.truncate(limit);
        Ok(scores)
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let body =
            serde_json::to_vec(&serde_json::json!({"input": [format!("{INSTRUCTION}{text}")]}))?;
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .header("Content-Type", "application/json")
            .send(body.as_slice())
            .map_err(|error| invalid(format!("4B embedding endpoint unavailable: {error}")))?;
        if !response.status().is_success() {
            return Err(invalid(format!(
                "4B embedding endpoint returned {}",
                response.status()
            )));
        }
        let payload = response
            .body_mut()
            .with_config()
            .limit(MAX_EMBEDDING_RESPONSE)
            .read_to_vec()
            .map_err(|error| invalid(format!("invalid embedding response body: {error}")))?;
        let response: EmbeddingResponse = serde_json::from_slice(&payload)?;
        let served_model = response
            .model
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        if served_model.strip_suffix(".gguf").unwrap_or(served_model)
            != MODEL.trim_end_matches(".gguf")
        {
            return Err(invalid(format!(
                "embedding model {served_model} does not match {MODEL}"
            )));
        }
        let [embedding] = response.data.as_slice() else {
            return Err(invalid("expected exactly one embedding"));
        };
        if embedding.index != 0 || embedding.embedding.len() != DIMENSIONS {
            return Err(invalid("invalid 4B query embedding dimensions"));
        }
        let norm = norm(&embedding.embedding);
        if !norm.is_finite() || norm == 0.0 {
            return Err(invalid("invalid 4B query embedding magnitude"));
        }
        Ok(embedding
            .embedding
            .iter()
            .map(|value| (f64::from(*value) / norm) as f32)
            .collect())
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidData(message.into())
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_bounded(path: &Path, maximum: u64) -> Result<Vec<u8>> {
    use std::io::Read;

    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(invalid(format!(
            "semantic index file exceeds limit: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn embeddings_endpoint(value: &str) -> Result<Uri> {
    let uri = value
        .parse::<Uri>()
        .map_err(|_| invalid("invalid embedding endpoint URL"))?;
    let authority = uri
        .authority()
        .ok_or_else(|| invalid("missing embedding server address"))?;
    if uri.scheme_str() != Some("http")
        || uri.query().is_some()
        || !matches!(uri.path(), "/" | "/v1/embeddings")
        || authority.as_str().contains('@')
        || value.contains('#')
    {
        return Err(invalid(
            "embedding endpoint must be a local HTTP origin or /v1/embeddings URL",
        ));
    }
    let host = authority.host();
    let host = if host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if !bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
            return Err(invalid("embedding endpoint must use a loopback address"));
        }
        host
    };
    let port = authority.port_u16().unwrap_or(80);
    format!("http://{host}:{port}/v1/embeddings")
        .parse()
        .map_err(|_| invalid("invalid embedding server address"))
}

fn norm(values: &[f32]) -> f64 {
    values
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt()
}

fn decode_matrix(raw: &[u8], rows: usize, dimensions: usize) -> Result<Vec<f32>> {
    const PREFIX: &[u8] = b"\x93NUMPY\x01\x00";
    let payload_size = rows
        .checked_mul(dimensions)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| invalid("invalid semantic matrix shape"))?;
    if !raw.starts_with(PREFIX) || raw.len() < 10 {
        return Err(invalid("semantic matrix must be NumPy v1.0"));
    }
    let payload_offset = 10 + usize::from(u16::from_le_bytes([raw[8], raw[9]]));
    if payload_offset > raw.len() || raw.len() - payload_offset != payload_size {
        return Err(invalid(
            "semantic matrix data length does not match its declared shape",
        ));
    }
    let expected =
        format!("{{'descr': '<f4', 'fortran_order': False, 'shape': ({rows}, {dimensions}), }}");
    let header = std::str::from_utf8(&raw[10..payload_offset]).unwrap_or_default();
    if !header.ends_with('\n') || header.trim_end() != expected {
        return Err(invalid(
            "semantic matrix must be a row-major little-endian array of float32 values",
        ));
    }
    let vectors: Vec<f32> = raw[payload_offset..]
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect();
    if vectors.chunks_exact(dimensions).any(|row| {
        let norm = norm(row);
        !norm.is_finite() || (norm - 1.0).abs() > 0.001
    }) {
        return Err(invalid(
            "semantic matrix contains an invalid or unnormalized vector",
        ));
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeddings_are_loopback_only() {
        let origin = embeddings_endpoint("http://localhost:8276").unwrap();
        assert_eq!(origin.to_string(), "http://127.0.0.1:8276/v1/embeddings");
        let ipv6 = embeddings_endpoint("http://[::1]:8276/v1/embeddings").unwrap();
        assert_eq!(ipv6.to_string(), "http://[::1]:8276/v1/embeddings");
        for candidate in [
            "https://localhost",
            "http://0.0.0.0",
            "http://localhost.evil.example",
            "http://user@localhost",
            "http://localhost/path",
            "http://localhost/?proxy=true",
        ] {
            assert!(embeddings_endpoint(candidate).is_err(), "{candidate}");
        }
    }

    #[test]
    fn matrix_checks_layout_and_norm() {
        let header = b"{'descr': '<f4', 'fortran_order': False, 'shape': (1, 2), } \n";
        let mut raw = b"\x93NUMPY\x01\x00".to_vec();
        raw.extend((header.len() as u16).to_le_bytes());
        raw.extend(header);
        raw.extend(1_f32.to_le_bytes());
        raw.extend(0_f32.to_le_bytes());
        assert_eq!(decode_matrix(&raw, 1, 2).unwrap(), [1.0, 0.0]);
        assert!(decode_matrix(&raw, 2, 1).is_err());
        let end = raw.len();
        raw[end - 4..].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode_matrix(&raw, 1, 2).is_err());
    }
}
