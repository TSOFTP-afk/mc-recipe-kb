use crate::{
    Alternative, BUNDLE_FEATURE, Error, Evidence, ImportRequest, Ingredient, Recipe, RecipeResult,
    Result, Station,
};
use serde_json::Value;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use zip::ZipArchive;

const CLIENT_SHA1: &str = "0c3ec587af28e5a785c0b4a7b8a30f9a8f78f838";
const CHINESE_SHA1: &str = "047c10e1a6ec7f7bcbb4d5c23a7d21f3b6673780";
const SOURCE_COMMIT: &str = "2dedcb96cc58788e8b0206c93ae5e61faea2ed19";
const RECIPES: &str = "data/minecraft/recipes/";
const BUNDLE_RECIPES: &str = "data/minecraft/datapacks/bundle/data/minecraft/recipes/";
const ITEM_TAGS: &str = "data/minecraft/tags/items/";
const BUNDLE_META: &str = "data/minecraft/datapacks/bundle/pack.mcmeta";
const ENGLISH_LANG: &str = "assets/minecraft/lang/en_us.json";

pub(crate) struct Prepared {
    pub digest: String,
    pub recipes: Vec<Recipe>,
    pub files: Vec<SourceFile>,
    pub aliases: Vec<Alias>,
}

pub(crate) struct SourceFile {
    pub evidence: Evidence,
    pub bytes: Vec<u8>,
}

pub(crate) struct Alias {
    pub item: String,
    pub locale: String,
    pub name: String,
}

pub(crate) fn prepare(request: &ImportRequest) -> Result<Prepared> {
    let client = fs::read(&request.client_jar)?;
    require_sha1("Java 1.20.1 client JAR", &client, CLIENT_SHA1)?;
    let chinese = fs::read(&request.zh_cn)?;
    require_sha1("mcmeta 1.20.1 zh_cn.json", &chinese, CHINESE_SHA1)?;
    let mut jar = ZipArchive::new(Cursor::new(client))?;
    let mut official_recipes = BTreeSet::new();
    for name in jar.file_names() {
        let name = name?;
        if recipe_id(&name).is_some() {
            official_recipes.insert(name.into_owned());
        }
    }

    let paths = source_files(&request.source)?;
    let exported_recipes: BTreeSet<String> = paths
        .keys()
        .filter(|name| recipe_id(name).is_some())
        .cloned()
        .collect();
    if exported_recipes != official_recipes {
        let missing: Vec<_> = official_recipes
            .difference(&exported_recipes)
            .take(5)
            .collect();
        let extra: Vec<_> = exported_recipes
            .difference(&official_recipes)
            .take(5)
            .collect();
        return invalid(format!(
            "配方路径与原版 JAR 不同，缺失示例 {missing:?}，多出示例 {extra:?}"
        ));
    }

    let mut files = BTreeMap::new();
    for (relative, path) in paths {
        if recipe_id(&relative).is_none()
            && item_tag_id(&relative).is_none()
            && relative != BUNDLE_META
        {
            return invalid(format!("导出数据目录含有意外文件 {relative}"));
        }
        let bytes = fs::read(path)?;
        if bytes != zip_bytes(&mut jar, &relative)? {
            return invalid(format!("文件内容与原版 JAR 不同 {relative}"));
        }
        let evidence = Evidence {
            edition: "java".into(),
            version: "1.20.1".into(),
            source_commit: SOURCE_COMMIT.into(),
            path: relative.clone(),
            sha256: format!("{:x}", Sha256::digest(&bytes)),
        };
        files.insert(relative, SourceFile { evidence, bytes });
    }

    let bundle_meta = files
        .get(BUNDLE_META)
        .ok_or_else(|| Error::InvalidData(format!("缺少实验包元数据 {BUNDLE_META}")))?;
    let bundle_meta: Value = serde_json::from_slice(&bundle_meta.bytes)?;
    let features = bundle_meta
        .pointer("/features/enabled")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::InvalidData("收纳袋实验包缺少 features.enabled".into()))?;
    if features.len() != 1 || features[0].as_str() != Some("minecraft:bundle") {
        return invalid("收纳袋实验包特性与预期不符");
    }

    let mut tags = Tags::new(&files);
    let mut recipes = Vec::with_capacity(exported_recipes.len());
    let mut known_items = BTreeSet::new();
    for path in &exported_recipes {
        let file = &files[path];
        let (id, experimental) = recipe_id(path).expect("selected recipe path");
        let recipe = parse_recipe(id, experimental, file, &mut tags)?;
        for ingredient in &recipe.ingredients {
            for alternative in &ingredient.alternatives {
                known_items.extend(alternative.items.iter().cloned());
            }
        }
        match &recipe.result {
            RecipeResult::Fixed { item, .. } => {
                known_items.insert(item.clone());
            }
            RecipeResult::CodeDefined => {
                known_items.insert(recipe.id.clone());
            }
        }
        recipes.push(recipe);
    }

    let tag_count = files
        .keys()
        .filter(|name| item_tag_id(name).is_some())
        .count();
    let default_count = recipes
        .iter()
        .filter(|recipe| recipe.feature.is_none())
        .count();
    if default_count != 1174
        || recipes.len() != 1175
        || tag_count != 23
        || tags.cache.len() != tag_count
    {
        return invalid(format!(
            "快照数量与核查记录不符，默认配方 {default_count}，总配方 {}，物品标签 {tag_count}，已解析标签 {}",
            recipes.len(),
            tags.cache.len()
        ));
    }

    let english = zip_bytes(&mut jar, ENGLISH_LANG)?;
    let mut aliases = read_aliases("en_us", &english, &known_items)?;
    aliases.extend(read_aliases("zh_cn", &chinese, &known_items)?);
    let mut digest = Sha256::new();
    digest.update(b"minecraft-java-1.20.1\0");
    digest.update(SOURCE_COMMIT.as_bytes());
    for (path, source) in &files {
        digest.update((path.len() as u64).to_be_bytes());
        digest.update(path.as_bytes());
        digest.update(source.evidence.sha256.as_bytes());
    }
    digest.update(Sha256::digest(english));
    digest.update(Sha256::digest(chinese));

    Ok(Prepared {
        digest: format!("{:x}", digest.finalize()),
        recipes,
        files: files.into_values().collect(),
        aliases,
    })
}

fn require_sha1(label: &str, bytes: &[u8], expected: &str) -> Result<()> {
    let actual = format!("{:x}", Sha1::digest(bytes));
    if actual == expected {
        Ok(())
    } else {
        invalid(format!(
            "{label} 的 SHA-1 不符，预期 {expected}，实际 {actual}"
        ))
    }
}

fn zip_bytes(archive: &mut ZipArchive<Cursor<Vec<u8>>>, path: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    archive.by_name(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn source_files(root: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut paths = BTreeMap::new();
    let mut pending = vec![root.join("data")];
    while let Some(dir) = pending.pop() {
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return invalid(format!("需要真实数据目录 {}", dir.display()));
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let relative = path.strip_prefix(root).expect("child of source");
                let name = relative
                    .to_str()
                    .ok_or_else(|| {
                        Error::InvalidData(format!(
                            "文件路径无法作为 UTF-8 读取 {}",
                            path.display()
                        ))
                    })?
                    .replace('\\', "/");
                paths.insert(name, path);
            } else {
                return invalid(format!("导出目录包含非普通文件 {}", path.display()));
            }
        }
    }
    Ok(paths)
}

fn recipe_id(path: &str) -> Option<(&str, bool)> {
    if let Some(id) = path
        .strip_prefix(RECIPES)
        .and_then(|path| path.strip_suffix(".json"))
    {
        Some((id, false))
    } else {
        path.strip_prefix(BUNDLE_RECIPES)
            .and_then(|path| path.strip_suffix(".json"))
            .map(|id| (id, true))
    }
}

fn item_tag_id(path: &str) -> Option<&str> {
    path.strip_prefix(ITEM_TAGS)
        .and_then(|path| path.strip_suffix(".json"))
}

#[derive(Clone)]
struct ExpandedTag {
    items: BTreeSet<String>,
    evidence: BTreeMap<String, Evidence>,
}

struct Tags<'a> {
    files: &'a BTreeMap<String, SourceFile>,
    cache: BTreeMap<String, ExpandedTag>,
}

impl<'a> Tags<'a> {
    fn new(files: &'a BTreeMap<String, SourceFile>) -> Self {
        Self {
            files,
            cache: BTreeMap::new(),
        }
    }

    fn expand(&mut self, id: &str, active: &mut BTreeSet<String>) -> Result<ExpandedTag> {
        if let Some(resolution) = self.cache.get(id) {
            return Ok(resolution.clone());
        }
        if !active.insert(id.to_owned()) {
            return invalid(format!("物品标签形成循环 #{id}"));
        }
        let relative = id
            .strip_prefix("minecraft:")
            .ok_or_else(|| Error::InvalidData(format!("原版标签快照无法解析 #{id}")))?;
        let path = format!("{ITEM_TAGS}{relative}.json");
        let source = self
            .files
            .get(&path)
            .ok_or_else(|| Error::InvalidData(format!("缺少物品标签文件 {path}")))?;
        let definition: Value = serde_json::from_slice(&source.bytes)?;
        let values = required(&definition, "values")?
            .as_array()
            .ok_or_else(|| Error::InvalidData(format!("{path} 的 values 必须为数组")))?;
        let mut resolution = ExpandedTag {
            items: BTreeSet::new(),
            evidence: BTreeMap::from([(path, source.evidence.clone())]),
        };
        for entry in values {
            let value = match entry {
                Value::String(value) => value,
                Value::Object(_) => text(entry, "id")?,
                _ => return invalid(format!("#{id} 含无效标签成员")),
            };
            if let Some(tag) = value.strip_prefix('#') {
                let nested = self.expand(&resource_id(tag)?, active)?;
                resolution.items.extend(nested.items);
                resolution.evidence.extend(nested.evidence);
            } else {
                resolution.items.insert(resource_id(value)?);
            }
        }
        active.remove(id);
        self.cache.insert(id.to_owned(), resolution.clone());
        Ok(resolution)
    }
}

fn parse_recipe(
    id: &str,
    experimental: bool,
    file: &SourceFile,
    tags: &mut Tags<'_>,
) -> Result<Recipe> {
    parse_version_recipe(
        id,
        experimental.then_some(BUNDLE_FEATURE),
        &file.bytes,
        &file.evidence,
        &mut |id| {
            let expanded = tags.expand(id, &mut BTreeSet::new())?;
            Ok((
                expanded.items.into_iter().collect(),
                expanded.evidence.into_values().collect(),
            ))
        },
    )
}

type ExpandTag<'a> = dyn FnMut(&str) -> Result<(Vec<String>, Vec<Evidence>)> + 'a;

pub(crate) fn parse_version_recipe(
    id: &str,
    pack: Option<&str>,
    raw: &[u8],
    evidence: &Evidence,
    expand: &mut ExpandTag<'_>,
) -> Result<Recipe> {
    let json: Value = serde_json::from_slice(raw)?;
    decode_recipe(id, pack, &json, evidence, expand)
        .map_err(|error| Error::InvalidData(format!("{} {error}", evidence.path)))
}

fn decode_recipe(
    id: &str,
    pack: Option<&str>,
    json: &Value,
    evidence: &Evidence,
    expand: &mut ExpandTag<'_>,
) -> Result<Recipe> {
    let serializer = resource_id(text(json, "type")?)?;
    let kind = serializer.strip_prefix("minecraft:").unwrap_or(&serializer);
    let mut ingredients = Vec::new();
    let mut pattern = None;
    let mut cooking_ticks = None;
    let mut experience = None;
    let station = match kind {
        "crafting_shaped" => {
            let rows = required(json, "pattern")?
                .as_array()
                .ok_or_else(|| Error::InvalidData("pattern 必须为数组".into()))?;
            let mut layout = Vec::with_capacity(rows.len());
            let mut amounts: Vec<(char, u32)> = Vec::new();
            for row in rows {
                let row = row
                    .as_str()
                    .ok_or_else(|| Error::InvalidData("图案每行必须为字符串".into()))?;
                layout.push(row.to_owned());
                for symbol in row.chars().filter(|symbol| *symbol != ' ') {
                    if let Some((_, count)) = amounts.iter_mut().find(|(key, _)| *key == symbol) {
                        *count += 1;
                    } else {
                        amounts.push((symbol, 1));
                    }
                }
            }
            let key = required(json, "key")?;
            for (symbol, count) in amounts {
                let role = symbol.to_string();
                ingredients.push(decode_ingredient(
                    &role,
                    count,
                    required(key, &role)?,
                    expand,
                )?);
            }
            pattern = Some(layout);
            Station::Crafting
        }
        "crafting_shapeless" => {
            let slots = required(json, "ingredients")?
                .as_array()
                .ok_or_else(|| Error::InvalidData("ingredients 必须为数组".into()))?;
            for (slot, spec) in slots.iter().enumerate() {
                ingredients.push(decode_ingredient(
                    &format!("slot_{}", slot + 1),
                    1,
                    spec,
                    expand,
                )?);
            }
            Station::Crafting
        }
        "smelting" | "blasting" | "smoking" | "campfire_cooking" | "stonecutting" => {
            ingredients.push(decode_ingredient(
                "ingredient",
                1,
                required(json, "ingredient")?,
                expand,
            )?);
            match kind {
                "stonecutting" => Station::Stonecutting,
                _ => {
                    cooking_ticks = json
                        .get("cookingtime")
                        .map(|value| positive_integer(value, "cookingtime"))
                        .transpose()?;
                    experience = Some(
                        required(json, "experience")?
                            .as_f64()
                            .filter(|value| *value >= 0.0)
                            .ok_or_else(|| {
                                Error::InvalidData("experience 必须为非负数字".into())
                            })?,
                    );
                    match kind {
                        "smelting" => Station::Smelting,
                        "blasting" => Station::Blasting,
                        "smoking" => Station::Smoking,
                        _ => Station::Campfire,
                    }
                }
            }
        }
        "smithing" | "smithing_transform" | "smithing_trim" => {
            let roles: &[_] = if kind == "smithing" {
                &["base", "addition"]
            } else {
                &["template", "base", "addition"]
            };
            ingredients = decode_roles(json, roles, expand)?;
            Station::Smithing
        }
        "brewing" => {
            ingredients = decode_roles(json, &["input", "reagent"], expand)?;
            Station::Brewing
        }
        "crafting_dye" => {
            ingredients = decode_roles(json, &["target", "dye"], expand)?;
            Station::Crafting
        }
        "crafting_imbue" => {
            ingredients = decode_roles(json, &["material", "source"], expand)?;
            Station::Crafting
        }
        "crafting_transmute" => {
            ingredients = decode_roles(json, &["input", "material"], expand)?;
            Station::Crafting
        }
        "crafting_decorated_pot" if json.get("result").is_some() => {
            ingredients = decode_roles(json, &["front", "back", "left", "right"], expand)?;
            Station::Crafting
        }
        kind if kind.starts_with("crafting_special_") || kind == "crafting_decorated_pot" => {
            Station::Crafting
        }
        _ => return invalid(format!("暂不支持配方序列化器 {serializer}")),
    };
    let result = if kind.starts_with("crafting_special_")
        || kind == "crafting_decorated_pot" && json.get("result").is_none()
        || kind == "smithing_trim"
        || json
            .get("add_material_count_to_result")
            .and_then(Value::as_bool)
            == Some(true)
    {
        RecipeResult::CodeDefined
    } else {
        let result = required(
            json,
            if kind == "brewing" {
                "output"
            } else {
                "result"
            },
        )?;
        let (item, count) = match result {
            Value::String(value) if kind == "stonecutting" => (
                resource_id(value)?,
                positive_integer(required(json, "count")?, "count")?,
            ),
            Value::String(value) => (resource_id(value)?, 1),
            Value::Object(_) => {
                let item_field = if result.get("id").is_some() {
                    "id"
                } else {
                    "item"
                };
                (
                    resource_id(text(result, item_field)?)?,
                    result
                        .get("count")
                        .map_or(Ok(1), |value| positive_integer(value, "result.count"))?,
                )
            }
            _ => return invalid("缺少有效的配方产物"),
        };
        RecipeResult::Fixed { item, count }
    };

    Ok(Recipe {
        id: resource_id(id)?,
        station,
        serializer,
        group: json.get("group").and_then(Value::as_str).map(str::to_owned),
        definition: None,
        feature: pack.map(str::to_owned),
        pattern,
        ingredients,
        result,
        cooking_ticks,
        experience,
        evidence: evidence.clone(),
    })
}

fn decode_roles(
    json: &Value,
    roles: &[&str],
    expand: &mut ExpandTag<'_>,
) -> Result<Vec<Ingredient>> {
    roles
        .iter()
        .map(|role| decode_ingredient(role, 1, required(json, role)?, expand))
        .collect()
}

fn decode_ingredient(
    role: &str,
    count: u32,
    spec: &Value,
    expand: &mut ExpandTag<'_>,
) -> Result<Ingredient> {
    let alternatives = match spec {
        Value::Array(alternatives) if !alternatives.is_empty() => alternatives.as_slice(),
        Value::Object(_) | Value::String(_) => std::slice::from_ref(spec),
        _ => return invalid(format!("{role} 需要材料或非空替代材料数组")),
    };
    let alternatives = alternatives
        .iter()
        .map(|spec| {
            let (value, tagged) = match spec {
                Value::String(value) => value
                    .strip_prefix('#')
                    .map_or((value.as_str(), false), |tag| (tag, true)),
                _ => match (spec.get("item"), spec.get("tag")) {
                    (Some(Value::String(item)), None) => (item.as_str(), false),
                    (None, Some(Value::String(tag))) => (tag.as_str(), true),
                    _ => return invalid(format!("{role} 的替代材料需表示 item 或 tag")),
                },
            };
            let id = resource_id(value)?;
            if tagged {
                let (items, evidence) = expand(&id)?;
                Ok(Alternative {
                    item: None,
                    tag: Some(id),
                    items,
                    evidence,
                })
            } else {
                Ok(Alternative {
                    item: Some(id.clone()),
                    tag: None,
                    items: vec![id],
                    evidence: Vec::new(),
                })
            }
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(Ingredient {
        role: role.into(),
        count,
        alternatives,
    })
}

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    value
        .get(key)
        .ok_or_else(|| Error::InvalidData(format!("缺少字段 {key}")))
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    required(value, key)?
        .as_str()
        .ok_or_else(|| Error::InvalidData(format!("{key} 必须为字符串")))
}

fn positive_integer(value: &Value, field: &str) -> Result<u32> {
    value
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| Error::InvalidData(format!("{field} 必须为正整数")))
}

fn resource_id(raw: &str) -> Result<String> {
    let (namespace, path) = raw.split_once(':').unwrap_or(("minecraft", raw));
    let valid =
        |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte);
    if namespace.is_empty()
        || !namespace.bytes().all(valid)
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || !part.bytes().all(valid))
    {
        return invalid(format!("无效资源 ID {raw}"));
    }
    Ok(format!("{namespace}:{path}"))
}

fn read_aliases(locale: &str, bytes: &[u8], known_items: &BTreeSet<String>) -> Result<Vec<Alias>> {
    let translations: BTreeMap<String, String> = serde_json::from_slice(bytes)?;
    let mut aliases = Vec::new();
    let mut seen = BTreeSet::new();
    for (key, name) in translations {
        let Some(key) = key
            .strip_prefix("item.")
            .or_else(|| key.strip_prefix("block."))
        else {
            continue;
        };
        let Some((namespace, path)) = key.split_once('.') else {
            continue;
        };
        let item = format!("{namespace}:{path}");
        if !name.trim().is_empty()
            && known_items.contains(&item)
            && seen.insert((item.clone(), name.clone()))
        {
            aliases.push(Alias {
                item,
                locale: locale.into(),
                name,
            });
        }
    }
    Ok(aliases)
}

fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::InvalidData(message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tagged(path: &str, values: Value) -> SourceFile {
        let bytes = serde_json::to_vec(&json!({ "values": values })).unwrap();
        SourceFile {
            evidence: Evidence {
                edition: "java".into(),
                version: "1.20.1".into(),
                source_commit: SOURCE_COMMIT.into(),
                path: path.into(),
                sha256: format!("{:x}", Sha256::digest(&bytes)),
            },
            bytes,
        }
    }

    #[test]
    fn shaped_slot_count_keeps_each_alternative_and_nested_tag_evidence() {
        let root = "data/minecraft/tags/items/wood.json";
        let child = "data/minecraft/tags/items/oak.json";
        let files = BTreeMap::from([
            (
                root.into(),
                tagged(root, json!(["#minecraft:oak", "minecraft:spruce_log"])),
            ),
            (child.into(), tagged(child, json!(["minecraft:oak_log"]))),
        ]);
        let mut tags = Tags::new(&files);
        let source = SourceFile {
            bytes: serde_json::to_vec(&json!({
                "type": "minecraft:crafting_shaped",
                "pattern": ["AA", " A"],
                "key": { "A": [{"tag": "minecraft:wood"}, {"item": "minecraft:stick"}] },
                "result": { "item": "minecraft:torch" }
            }))
            .unwrap(),
            evidence: files[root].evidence.clone(),
        };
        let recipe = parse_recipe("example", false, &source, &mut tags).unwrap();

        assert_eq!(recipe.pattern.unwrap(), ["AA", " A"]);
        assert_eq!(recipe.ingredients.len(), 1);
        let group = &recipe.ingredients[0];
        assert_eq!(group.role, "A");
        assert_eq!(group.count, 3);
        assert_eq!(group.alternatives.len(), 2);
        let expanded = &group.alternatives[0];
        assert_eq!(expanded.tag.as_deref(), Some("minecraft:wood"));
        assert_eq!(
            expanded.items,
            ["minecraft:oak_log", "minecraft:spruce_log"]
        );
        assert_eq!(
            expanded
                .evidence
                .iter()
                .map(|item| item.path.as_str())
                .collect::<Vec<_>>(),
            [child, root]
        );
        assert!(matches!(
            recipe.result,
            RecipeResult::Fixed { count: 1, .. }
        ));
    }

    #[test]
    fn recursive_tags_reject_cycles() {
        let a = "data/minecraft/tags/items/a.json";
        let b = "data/minecraft/tags/items/b.json";
        let files = BTreeMap::from([
            (a.into(), tagged(a, json!(["#minecraft:b"]))),
            (b.into(), tagged(b, json!(["#minecraft:a"]))),
        ]);
        let error = Tags::new(&files)
            .expand("minecraft:a", &mut BTreeSet::new())
            .err()
            .unwrap();
        assert!(matches!(error, Error::InvalidData(message) if message.contains("循环")));
    }

    #[test]
    fn decodes_modern_item_and_tag_strings_and_leaves_unspecified_cooking_time_open() {
        let source = tagged("data/minecraft/recipe/tin_from_blasting.json", json!([]));
        let recipe = parse_version_recipe(
            "minecraft:tin_from_blasting",
            Some("minecraft:example"),
            br##"{
                "type":"minecraft:blasting", "experience":0.7, "group":"tin",
                "ingredient":["minecraft:raw_tin", "#minecraft:tin_ores"],
                "result":{"id":"minecraft:tin_ingot", "count":2}
            }"##,
            &source.evidence,
            &mut |tag| {
                assert_eq!(tag, "minecraft:tin_ores");
                Ok((vec!["minecraft:tin_ore".into()], vec![]))
            },
        )
        .unwrap();
        assert_eq!(recipe.group.as_deref(), Some("tin"));
        assert_eq!(recipe.feature.as_deref(), Some("minecraft:example"));
        assert_eq!(recipe.cooking_ticks, None);
        assert_eq!(
            recipe.ingredients[0].alternatives[1].items,
            ["minecraft:tin_ore"]
        );
        assert_eq!(
            recipe.result,
            RecipeResult::Fixed {
                item: "minecraft:tin_ingot".into(),
                count: 2
            }
        );
    }

    #[test]
    fn decodes_brewing_and_legacy_smithing_roles() {
        let source = tagged("data/minecraft/recipe/test.json", json!([]));
        let brewing = parse_version_recipe(
            "minecraft:brewing/potion_swiftness_sugar",
            None,
            br#"{
                "type":"minecraft:brewing",
                "input":{"item":"minecraft:potion", "potion_contents":{"potions":"minecraft:awkward"}},
                "reagent":{"item":"minecraft:sugar"},
                "output":{"id":"minecraft:potion", "components":{"minecraft:potion_contents":{"potion":"minecraft:swiftness"}}}
            }"#,
            &source.evidence,
            &mut |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(brewing.station, Station::Brewing);
        assert_eq!(brewing.ingredients[0].role, "input");
        assert_eq!(brewing.ingredients[1].role, "reagent");
        assert_eq!(
            brewing.result,
            RecipeResult::Fixed {
                item: "minecraft:potion".into(),
                count: 1
            }
        );

        let smithing = parse_version_recipe(
            "minecraft:netherite_sword_smithing",
            None,
            br#"{
                "type":"minecraft:smithing",
                "base":{"item":"minecraft:diamond_sword"},
                "addition":{"item":"minecraft:netherite_ingot"},
                "result":{"item":"minecraft:netherite_sword"}
            }"#,
            &source.evidence,
            &mut |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(smithing.station, Station::Smithing);
        assert_eq!(smithing.ingredients.len(), 2);
        assert_eq!(smithing.ingredients[0].role, "base");
        assert_eq!(smithing.ingredients[1].role, "addition");
    }
}
