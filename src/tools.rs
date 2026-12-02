use std::path::Path;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    Error, FindRequest, GAME_VERSION, GetRequest, MatchedFilters, RecipeDiagram, RecipeStore,
    Retrieval, Scope, SearchRequest, SemanticRuntime, Station,
};

const DEFAULT_MIN_SCORE: f32 = 0.682;

#[derive(Debug, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    pub code: &'static str,
    pub message: String,
}

impl ToolError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }
}

impl From<Error> for ToolError {
    fn from(error: Error) -> Self {
        let code = match &error {
            Error::InvalidData(_) => "invalid_request",
            Error::SnapshotMissing(_) | Error::UnsupportedVersion(_) => "unknown_version",
            Error::UnknownEvidence => "source_not_found",
            _ => "internal_error",
        };
        Self::new(code, error.to_string())
    }
}

type ToolResult<T> = std::result::Result<T, ToolError>;

/// Read-only dispatch shared by HTTP, MCP, and callers embedding this library.
pub struct ToolService {
    store: RecipeStore,
    semantic: Option<SemanticRuntime>,
}

#[derive(Deserialize)]
struct Scoped<T> {
    version: String,
    #[serde(default)]
    bundle: bool,
    #[serde(default)]
    packs: Vec<String>,
    #[serde(flatten)]
    query: T,
}

#[derive(Deserialize)]
struct ById {
    id: String,
}

#[derive(Deserialize)]
struct DiagramQuery {
    id: String,
    #[serde(default = "default_include_image")]
    include_image: bool,
}

fn default_include_image() -> bool {
    true
}

#[derive(Deserialize)]
struct Find {
    output: Option<String>,
    ingredient: Option<String>,
    station: Option<Station>,
    #[serde(default = "find_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

fn find_limit() -> usize {
    20
}
fn search_limit() -> usize {
    10
}

#[derive(Deserialize)]
struct Search {
    text: String,
    #[serde(default = "search_limit")]
    top_k: usize,
    #[serde(default)]
    mode: Mode,
    min_score: Option<f32>,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Auto,
    Rules,
    Semantic,
}

/// Separate an inline Java version from query text without splitting recipe namespaces.
pub fn split_version_prefix(input: &str) -> (Option<&str>, &str) {
    if let Some((prefix, query)) = input.trim_start().split_once([':', '：']) {
        let prefix = prefix.trim_end();
        if prefix.contains('.')
            && prefix
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return (Some(prefix), query.trim_start());
        }
    }
    (None, input)
}

fn check_text<'a>(value: &'a str, version: &str, max: usize) -> ToolResult<&'a str> {
    let (prefix, text) = split_version_prefix(value);
    if let Some(prefix) = prefix
        && prefix != version
    {
        return Err(ToolError::new(
            "version_conflict",
            format!("版本前缀 {prefix} 与请求版本 {version} 冲突"),
        ));
    }
    let text = text.trim();
    if text.is_empty() || text.len() > max {
        return Err(ToolError::invalid(format!("查询输入须为 1 至 {max} 字节")));
    }
    Ok(text)
}

fn scoped<T: DeserializeOwned>(args: Value, fields: &[&str]) -> ToolResult<(Scope, T)> {
    let object = args
        .as_object()
        .ok_or_else(|| ToolError::invalid("参数须为 JSON 对象"))?;
    if object.get("version").is_none_or(Value::is_null) {
        return Err(ToolError::new(
            "version_required",
            "请显式指定 Java 版本，例如 1.20.2",
        ));
    }
    if let Some(key) = object.keys().find(|key| {
        !["version", "bundle", "packs"].contains(&key.as_str()) && !fields.contains(&key.as_str())
    }) {
        return Err(ToolError::invalid(format!("未知参数 {key}")));
    }
    let args: Scoped<T> =
        serde_json::from_value(args).map_err(|error| ToolError::invalid(error.to_string()))?;
    if args.version.trim().is_empty() {
        return Err(ToolError::new(
            "version_required",
            "请显式指定 Java 版本，例如 1.20.2",
        ));
    }
    Ok((
        Scope {
            version: args.version,
            bundle: args.bundle,
            packs: args.packs,
        },
        args.query,
    ))
}

fn as_json(value: impl Serialize) -> ToolResult<Value> {
    serde_json::to_value(value).map_err(|error| ToolError::new("internal_error", error.to_string()))
}

#[derive(Serialize)]
struct ScoredRecipe<'a> {
    id: &'a str,
    score: f32,
}

#[derive(Serialize)]
struct SearchResponse<'a> {
    #[serde(flatten)]
    retrieval: &'a Retrieval,
    method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    scores: Vec<ScoredRecipe<'a>>,
}

impl ToolService {
    pub fn open(path: impl AsRef<Path>, semantic: Option<SemanticRuntime>) -> crate::Result<Self> {
        Ok(Self {
            store: RecipeStore::open_existing(path)?,
            semantic,
        })
    }

    pub fn diagram(&self, arguments: Value) -> ToolResult<RecipeDiagram> {
        self.diagram_with_options(arguments)
            .map(|(diagram, _)| diagram)
    }

    /// Resolve a diagram and whether its presentation should include a PNG.
    pub fn diagram_with_options(&self, arguments: Value) -> ToolResult<(RecipeDiagram, bool)> {
        let (scope, input): (_, DiagramQuery) = scoped(arguments, &["id", "include_image"])?;
        let id = check_text(&input.id, &scope.version, 512)?.to_owned();
        let diagram = self
            .store
            .get_recipe_diagram(&GetRequest { scope, id })?
            .ok_or_else(|| {
                ToolError::new("recipe_not_found", "指定版本和数据包范围内未找到该配方")
            })?;
        Ok((diagram, input.include_image))
    }

    pub fn call(&self, name: &str, arguments: Value) -> ToolResult<Value> {
        match name {
            "recipe_versions" => {
                if arguments
                    .as_object()
                    .is_none_or(|fields| !fields.is_empty())
                {
                    return Err(ToolError::invalid("recipe_versions 无需参数"));
                }
                Ok(
                    json!({ "edition": "java", "baseline": GAME_VERSION, "versions": self.store.versions()?,
                    "semantic_index_loaded": self.semantic.is_some() }),
                )
            }
            "recipe_get" | "recipe_source" => {
                let (scope, input): (_, ById) = scoped(arguments, &["id"])?;
                let id = check_text(&input.id, &scope.version, 512)?.to_owned();
                let result = self.store.get_recipe(&GetRequest { scope, id })?;
                if name == "recipe_get" {
                    return as_json(result);
                }
                let recipe = result.recipes.first().ok_or_else(|| {
                    ToolError::new("recipe_not_found", "指定版本和数据包范围内未找到该配方")
                })?;
                let bytes = self.store.source_bytes(&recipe.evidence)?;
                let raw_json = String::from_utf8(bytes)
                    .map_err(|error| ToolError::new("internal_error", error.to_string()))?;
                Ok(
                    json!({ "scope": result.scope, "id": recipe.id, "evidence": recipe.evidence, "raw_json": raw_json }),
                )
            }
            "recipe_diagram" => as_json(self.diagram(arguments)?),
            "recipe_find" => {
                let (scope, input): (_, Find) = scoped(
                    arguments,
                    &["output", "ingredient", "station", "limit", "offset"],
                )?;
                if !(1..=100).contains(&input.limit) {
                    return Err(ToolError::invalid("limit 须在 1 至 100 之间"));
                }
                let checked = |text: Option<String>| -> ToolResult<Option<String>> {
                    text.map(|text| check_text(&text, &scope.version, 512).map(str::to_owned))
                        .transpose()
                };
                let output = checked(input.output)?;
                let ingredient = checked(input.ingredient)?;
                let mut result = self.store.find_recipes(&FindRequest {
                    scope,
                    output,
                    ingredient,
                    station: input.station,
                })?;
                result.recipes = result
                    .recipes
                    .into_iter()
                    .skip(input.offset)
                    .take(input.limit)
                    .collect();
                #[derive(Serialize)]
                struct Page {
                    #[serde(flatten)]
                    retrieval: Retrieval,
                    limit: usize,
                    offset: usize,
                }
                as_json(Page {
                    retrieval: result,
                    limit: input.limit,
                    offset: input.offset,
                })
            }
            "recipe_search" => {
                let (scope, input): (_, Search) =
                    scoped(arguments, &["text", "top_k", "mode", "min_score"])?;
                self.search(scope, input)
            }
            _ => Err(ToolError::new("unknown_tool", format!("未知工具 {name}"))),
        }
    }

    fn search(&self, scope: Scope, input: Search) -> ToolResult<Value> {
        let text = check_text(&input.text, &scope.version, 2048)?;
        let threshold = input.min_score.unwrap_or(DEFAULT_MIN_SCORE);
        if !(1..=50).contains(&input.top_k) || !(-1.0..=1.0).contains(&threshold) {
            return Err(ToolError::invalid(
                "top_k 须在 1 至 50 之间，min_score 须在 -1 至 1 之间",
            ));
        }
        let request = SearchRequest {
            scope: scope.clone(),
            text: text.into(),
            top_k: input.top_k,
        };
        let rules = if input.mode == Mode::Semantic {
            None
        } else {
            Some(self.store.rule_search(&request)?)
        };
        let rules_response = |retrieval: &Retrieval, fallback_reason| {
            as_json(SearchResponse {
                retrieval,
                method: "rules",
                fallback_reason,
                scores: Vec::new(),
            })
        };
        if let Some((ref result, strong)) = rules
            && (input.mode == Mode::Rules || strong)
        {
            return rules_response(result, None);
        }
        if self.semantic.is_none()
            && let Some((result, _)) = &rules
        {
            return rules_response(result, Some("semantic_unavailable"));
        }

        // Resolve the effective recipes before passing any candidate to the vector index.
        let candidates = self.store.find_recipes(&FindRequest {
            scope,
            output: None,
            ingredient: None,
            station: None,
        })?;
        let ranked = match &self.semantic {
            Some(engine) => engine.rank(text, &candidates.recipes, candidates.recipes.len()),
            None => Err(Error::InvalidData("未加载语义索引".into())),
        };
        let unavailable = || match &rules {
            Some((result, _)) => rules_response(result, Some("semantic_unavailable")),
            None => Err(ToolError::new(
                "semantic_unavailable",
                "语义索引或本地 4B 推理服务当前不可用",
            )),
        };
        let Ok(ranked) = ranked else {
            return unavailable();
        };
        if ranked.is_empty() && !candidates.recipes.is_empty() {
            return unavailable();
        }
        let hits: Vec<_> = ranked
            .into_iter()
            .filter(|(_, score)| *score >= threshold)
            .collect();
        if hits.is_empty()
            && let Some((result, _)) = &rules
        {
            return rules_response(result, Some("below_threshold"));
        }
        let results = hits
            .iter()
            .take(input.top_k)
            .map(|(index, _)| candidates.recipes[*index].clone())
            .collect();
        let mut retrieval = Retrieval::new(
            &request.scope,
            MatchedFilters {
                text: Some(request.text),
                ..Default::default()
            },
            results,
            Vec::new(),
            None,
        );
        retrieval.total_matches = hits.len();
        let scores = retrieval
            .recipes
            .iter()
            .zip(&hits)
            .map(|(recipe, (_, score))| ScoredRecipe {
                id: &recipe.id,
                score: *score,
            })
            .collect();
        as_json(SearchResponse {
            retrieval: &retrieval,
            method: "semantic",
            fallback_reason: None,
            scores,
        })
    }
}

/// Describe the same tools exposed over MCP and HTTP.
pub fn tool_definitions() -> Value {
    fn tool(
        name: &str,
        description: &str,
        fields: Value,
        required: &[&str],
        scoped: bool,
    ) -> Value {
        let mut properties = fields.as_object().cloned().unwrap_or_default();
        let mut required = required.to_vec();
        if scoped {
            properties.insert(
                "version".into(),
                json!({"type":"string","description":"Explicit Java game version, e.g. 1.20.2"}),
            );
            properties.insert("bundle".into(), json!({"type":"boolean"}));
            properties.insert(
                "packs".into(),
                json!({"type":"array","items":{"type":"string"}}),
            );
            required.insert(0, "version");
        }
        json!({"name":name,"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}})
    }

    json!([
        tool(
            "recipe_versions",
            "List imported Minecraft Java versions and their inheritance links.",
            json!({}),
            &[],
            false
        ),
        tool(
            "recipe_get",
            "Get an exact recipe ID from the effective data of a specified Java version.",
            json!({"id":{"type":"string"}}),
            &["id"],
            true
        ),
        tool(
            "recipe_diagram",
            "Show the crafting grid or workstation process with its inputs and outputs for one exact recipe ID in a specified Java version.",
            json!({"id":{"type":"string"},"include_image":{"type":"boolean","default":true,
                "description":"Include a PNG illustration when available. Set false for text and structured data only."}}),
            &["id"],
            true
        ),
        tool(
            "recipe_find",
            "Find all exact combinations of output, ingredient and station in one Java version. Results are paginated.",
            json!({"output":{"type":"string"},"ingredient":{"type":"string"},
                "station":{"enum":["crafting","smelting","blasting","smoking","campfire","stonecutting","smithing","brewing"]},
                "limit":{"type":"integer","minimum":1,"maximum":100,"default":20},"offset":{"type":"integer","minimum":0,"default":0}}),
            &[],
            true
        ),
        tool(
            "recipe_search",
            "Search one Java version. Auto keeps exact rules and uses local 4B semantic retrieval for fuzzy text when available.",
            json!({"text":{"type":"string"},"top_k":{"type":"integer","minimum":1,"maximum":50,"default":10},
                "mode":{"enum":["auto","rules","semantic"],"default":"auto"},"min_score":{"type":"number","minimum":-1,"maximum":1,"default":DEFAULT_MIN_SCORE}}),
            &["text"],
            true
        ),
        tool(
            "recipe_source",
            "Read the exact original JSON and source checksum for a recipe in the specified effective version.",
            json!({"id":{"type":"string"}}),
            &["id"],
            true
        )
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_tools_require_explicit_nonconflicting_versions() {
        let service = ToolService {
            store: RecipeStore::open(":memory:").unwrap(),
            semantic: None,
        };
        for (name, args) in [
            ("recipe_get", json!({"id":"1.20.2:minecraft:bamboo_fence"})),
            (
                "recipe_diagram",
                json!({"id":"1.20.2:minecraft:bamboo_fence"}),
            ),
            ("recipe_find", json!({"ingredient":"minecraft:stick"})),
            ("recipe_search", json!({"text":"1.20.2: 竹栅栏"})),
            ("recipe_source", json!({"id":"minecraft:bamboo_fence"})),
        ] {
            assert_eq!(
                service.call(name, args).unwrap_err().code,
                "version_required"
            );
        }
        for (name, args) in [
            (
                "recipe_search",
                json!({"version":"1.20.1","text":"1.20.2: 竹栅栏"}),
            ),
            (
                "recipe_diagram",
                json!({"version":"1.20.1","id":"1.20.2:minecraft:bamboo_fence"}),
            ),
        ] {
            assert_eq!(
                service.call(name, args).unwrap_err().code,
                "version_conflict"
            );
        }
        assert_eq!(
            service.call("recipe_versions", json!({})).unwrap()["versions"],
            json!([])
        );
    }
}
