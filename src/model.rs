use std::{path::PathBuf, str::FromStr};

use serde::{Deserialize, Serialize};

pub const GAME_VERSION: &str = "1.20.1";
pub const EDITION: &str = "java";
pub const BUNDLE_FEATURE: &str = "minecraft:bundle";
pub const RESPONSE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    InvalidData(String),
    #[error("unsupported game version {0}")]
    UnsupportedVersion(String),
    #[error("no imported recipes for Java {0}")]
    SnapshotMissing(String),
    #[error("unsupported database schema {0}")]
    DatabaseSchema(i64),
    #[error("source evidence does not identify a stored file")]
    UnknownEvidence,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRequest {
    pub source: PathBuf,
    pub client_jar: PathBuf,
    pub zh_cn: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportReport {
    pub version: String,
    pub digest: String,
    pub recipes: usize,
    pub default_recipes: usize,
    pub experimental_recipes: usize,
    pub source_files: usize,
    pub already_imported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveRequest {
    pub archive: PathBuf,
    pub source_git: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveReport {
    pub baseline: String,
    pub versions: usize,
    pub operations: usize,
    pub digest: String,
    pub already_imported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub version: String,
    pub parent: Option<String>,
    pub source_commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub version: String,
    #[serde(default)]
    pub bundle: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<String>,
}

impl Scope {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            bundle: false,
            packs: Vec::new(),
        }
    }

    pub(crate) fn active_packs(&self) -> impl Iterator<Item = &str> {
        self.bundle
            .then_some(BUNDLE_FEATURE)
            .into_iter()
            .chain(self.packs.iter().map(String::as_str))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Station {
    Crafting,
    Smelting,
    Blasting,
    Smoking,
    Campfire,
    Stonecutting,
    Smithing,
    Brewing,
}

impl Station {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Crafting => "crafting",
            Self::Smelting => "smelting",
            Self::Blasting => "blasting",
            Self::Smoking => "smoking",
            Self::Campfire => "campfire",
            Self::Stonecutting => "stonecutting",
            Self::Smithing => "smithing",
            Self::Brewing => "brewing",
        }
    }
}

impl FromStr for Station {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "crafting" => Ok(Self::Crafting),
            "smelting" => Ok(Self::Smelting),
            "blasting" => Ok(Self::Blasting),
            "smoking" => Ok(Self::Smoking),
            "campfire" => Ok(Self::Campfire),
            "stonecutting" => Ok(Self::Stonecutting),
            "smithing" => Ok(Self::Smithing),
            "brewing" => Ok(Self::Brewing),
            _ => Err(Error::InvalidData(format!("unknown station {value}"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub edition: String,
    pub version: String,
    pub source_commit: String,
    pub path: String,
    pub sha256: String,
}

/// Ingredient count applies to this role. Alternatives satisfy the same role.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ingredient {
    pub role: String,
    pub count: u32,
    pub alternatives: Vec<Alternative>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alternative {
    pub item: Option<String>,
    pub tag: Option<String>,
    pub items: Vec<String>,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecipeResult {
    Fixed { item: String, count: u32 },
    CodeDefined,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recipe {
    pub id: String,
    pub station: Station,
    pub serializer: String,
    #[serde(default)]
    pub group: Option<String>,
    pub feature: Option<String>,
    pub pattern: Option<Vec<String>>,
    pub ingredients: Vec<Ingredient>,
    pub result: RecipeResult,
    pub cooking_ticks: Option<u32>,
    pub experience: Option<f64>,
    pub evidence: Evidence,
    /// Complete source definition, including fields that the common view does not model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetRequest {
    pub scope: Scope,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindRequest {
    pub scope: Scope,
    pub output: Option<String>,
    pub ingredient: Option<String>,
    pub station: Option<Station>,
}

fn default_top_k() -> usize {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub scope: Scope,
    pub text: String,
    #[serde(default = "default_top_k")]
    pub top_k: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MatchedFilters {
    pub id: Option<String>,
    pub output: Option<String>,
    pub ingredient: Option<String>,
    pub station: Option<Station>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Matches,
    NotFound,
    Ambiguous,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub query: String,
    pub item_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Retrieval {
    pub schema_version: u32,
    pub status: Status,
    pub scope: Scope,
    pub filters: MatchedFilters,
    pub total_matches: usize,
    pub recipes: Vec<Recipe>,
    pub candidates: Vec<Candidate>,
}

impl Retrieval {
    pub(crate) fn new(
        scope: &Scope,
        filters: MatchedFilters,
        recipes: Vec<Recipe>,
        candidates: Vec<Candidate>,
        limit: Option<usize>,
    ) -> Self {
        let total_matches = recipes.len();
        let status = if !candidates.is_empty() {
            Status::Ambiguous
        } else if total_matches == 0 {
            Status::NotFound
        } else {
            Status::Matches
        };
        let recipes = recipes
            .into_iter()
            .take(limit.unwrap_or(total_matches))
            .collect();
        Self {
            schema_version: RESPONSE_SCHEMA_VERSION,
            status,
            scope: scope.clone(),
            filters,
            total_matches,
            recipes,
            candidates,
        }
    }
}
