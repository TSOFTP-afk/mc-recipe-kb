use std::collections::{BTreeMap, BTreeSet};

use crate::model::*;

pub(crate) type Names = BTreeMap<String, BTreeSet<String>>;

// Common query forms alongside the unchanged versioned language tables.
pub(crate) const SEARCH_ALIASES: &[(&str, &str)] = &[("切制铜", "minecraft:cut_copper")];

pub(crate) fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(crate) fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-./_:".contains(&b))
        && text.matches(':').count() <= 1
}

pub(crate) fn recipe_id(text: &str) -> String {
    let text = normalize(text);
    if text.contains(':') {
        text
    } else {
        format!("minecraft:{text}")
    }
}

pub(crate) struct Intent {
    pub filters: MatchedFilters,
    pub candidates: Vec<Candidate>,
    pub serializer: Option<&'static str>,
    pub named_dynamic: Option<String>,
    pub lexical: bool,
    pub can_match: bool,
    pub blocked_name: bool,
}

impl Intent {
    fn blocked(filters: MatchedFilters) -> Self {
        Self {
            filters,
            candidates: vec![],
            serializer: None,
            named_dynamic: None,
            lexical: false,
            can_match: false,
            blocked_name: true,
        }
    }
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '/' || c == '.'
}

fn bounded(text: &str, name: &str, start: usize) -> bool {
    let end = start + name.len();
    let left = text[..start].chars().next_back();
    let right = text[end..].chars().next();
    !(name.starts_with(word_char) && left.is_some_and(word_char)
        || name.ends_with(word_char) && right.is_some_and(word_char))
}

struct Mentions {
    ids: Vec<String>,
    spans: BTreeMap<usize, usize>,
}

fn mentions(text: &str, names: &Names, historical_names: &BTreeSet<String>) -> Option<Mentions> {
    let historical = historical_names
        .iter()
        .filter(|name| !names.contains_key(*name))
        .map(|name| (name, None));
    let mut spans = Vec::new();
    for (name, ids) in names
        .iter()
        .map(|(name, ids)| (name, Some(ids)))
        .chain(historical)
    {
        if name.is_empty() {
            continue;
        }
        for (start, _) in text
            .match_indices(name)
            .filter(|(i, _)| bounded(text, name, *i))
        {
            spans.push((start, start + name.len(), ids));
        }
    }
    if historical_names.is_empty() {
        spans.sort_by_key(|&(start, end, _)| (start, std::cmp::Reverse(end)));
    } else {
        spans.sort_by_key(|&(start, end, _)| (std::cmp::Reverse(end - start), start));
    }
    let mut matched = BTreeMap::new();
    let mut found = BTreeSet::new();
    for (start, end, ids) in spans {
        if matched
            .range(..end)
            .next_back()
            .is_some_and(|(_, previous_end)| start < *previous_end)
        {
            continue;
        }
        // A recognized name with no active ID disallows a fallback to its shorter fragments.
        found.extend(ids?.iter().cloned());
        matched.insert(start, end);
    }
    Some(Mentions {
        ids: found.into_iter().collect(),
        spans: matched,
    })
}

fn one_name(ids: Vec<String>, text: &str, candidates: &mut Vec<Candidate>) -> Option<String> {
    if ids.len() > 1 {
        candidates.push(Candidate {
            query: text.into(),
            item_ids: ids,
        });
        None
    } else {
        ids.into_iter().next()
    }
}

fn merge_station(left: Option<Station>, right: Option<Station>) -> Result<Option<Station>> {
    if let (Some(left), Some(right)) = (left, right)
        && left != right
    {
        return Err(Error::InvalidData(
            "search mentions multiple crafting stations; use one station per query".into(),
        ));
    }
    Ok(left.or(right))
}

// A workstation can also be the item under discussion. Treat it as context
// when it accompanies another item or the clause explicitly asks about stations.
struct Clause {
    items: Vec<String>,
    station: Option<Station>,
}

fn clause(
    text: &str,
    names: &Names,
    historical_names: &BTreeSet<String>,
) -> Result<Option<Clause>> {
    const ALIASES: &[(Station, &str, &[&str])] = &[
        (
            Station::Crafting,
            "minecraft:crafting_table",
            &["工作台", "crafting table", "crafting"],
        ),
        (
            Station::Smelting,
            "minecraft:furnace",
            &["熔炉", "furnace", "smelting"],
        ),
        (
            Station::Blasting,
            "minecraft:blast_furnace",
            &["高炉", "blast furnace", "blasting"],
        ),
        (
            Station::Smoking,
            "minecraft:smoker",
            &["烟熏炉", "smoker", "smoking"],
        ),
        (
            Station::Campfire,
            "minecraft:campfire",
            &["营火", "campfire"],
        ),
        (
            Station::Stonecutting,
            "minecraft:stonecutter",
            &["切石机", "stonecutter", "stonecutting"],
        ),
        (
            Station::Smithing,
            "minecraft:smithing_table",
            &["锻造台", "smithing table", "smithing"],
        ),
        (
            Station::Brewing,
            "minecraft:brewing_stand",
            &["酿造台", "brewing stand", "brewing"],
        ),
    ];
    let Some(Mentions {
        mut ids,
        spans: item_spans,
    }) = mentions(text, names, historical_names)
    else {
        return Ok(None);
    };
    let mut spans = Vec::new();
    for &(station, item, aliases) in ALIASES {
        for alias in aliases {
            for (start, _) in text
                .match_indices(alias)
                .filter(|(i, _)| bounded(text, alias, *i))
            {
                spans.push((start, start + alias.len(), station, item, *alias));
            }
        }
    }
    spans.sort_by_key(|&(start, end, _, _, _)| (start, std::cmp::Reverse(end)));
    let mut end_of_previous = 0;
    let mut matched = None;
    let has_other_items = ids.len() > 1;
    for (start, end, station, item, alias) in spans {
        if start < end_of_previous {
            continue;
        }
        if !historical_names.is_empty()
            && item_spans
                .range(..=start)
                .next_back()
                .is_some_and(|(&item_start, &item_end)| {
                    item_end >= end && (item_start < start || item_end > end)
                })
        {
            continue;
        }
        end_of_previous = end;
        let exact_item = names.get(alias).is_some_and(|ids| ids.contains(item));
        let explicit = text[..start].trim_end().ends_with('在')
            || text[..start].ends_with("at ")
            || text.contains("有哪些配方");
        if exact_item && !has_other_items && !explicit {
            continue;
        }
        matched = merge_station(matched, Some(station))?;
        if exact_item {
            ids.retain(|id| id != item);
        }
    }
    Ok(Some(Clause {
        items: ids,
        station: matched,
    }))
}

fn ingredient_query(text: &str) -> bool {
    ["what can i make with", "做什么", "合成什么", "有什么用途"]
        .iter()
        .any(|cue| text.contains(cue))
}

fn both_roles(text: &str) -> Option<(&str, &str)> {
    if let Some(after_use) = text
        .strip_prefix('用')
        .or_else(|| text.strip_prefix("使用"))
    {
        for verb in ["合成", "制作", "做"] {
            if let Some((input, output)) = after_use.split_once(verb)
                && !output.starts_with("什么")
            {
                return Some((input, output));
            }
        }
    }
    let without_reverse_prefix = !text.starts_with("what can i make with");
    text.split_once(" with ").and_then(|(output, input)| {
        (without_reverse_prefix && output.contains("make ")).then_some((input, output))
    })
}

pub(crate) fn interpret(
    text: &str,
    original: &str,
    names: &Names,
    recipe_ids: &BTreeSet<String>,
    historical_names: &BTreeSet<String>,
) -> Result<Intent> {
    let mut filters = MatchedFilters {
        text: Some(original.into()),
        ..Default::default()
    };
    let mut candidates = Vec::new();
    let serializer = ["盔甲纹饰", "armor trim", "smithing_trim"]
        .iter()
        .any(|kind| text.contains(kind))
        .then_some("minecraft:smithing_trim");
    let can_match;
    if let Some((input, output)) = both_roles(text) {
        let Some(input_clause) = clause(input, names, historical_names)? else {
            return Ok(Intent::blocked(filters));
        };
        let Some(output_clause) = clause(output, names, historical_names)? else {
            return Ok(Intent::blocked(filters));
        };
        filters.station = merge_station(input_clause.station, output_clause.station)?;
        filters.ingredient = one_name(input_clause.items, input, &mut candidates);
        filters.output = one_name(output_clause.items, output, &mut candidates);
        can_match = filters.ingredient.is_some() && filters.output.is_some();
    } else {
        let Some(Clause {
            items: ids,
            station,
        }) = clause(text, names, historical_names)?
        else {
            return Ok(Intent::blocked(filters));
        };
        filters.station = station;
        if ingredient_query(text) {
            filters.ingredient = one_name(ids, text, &mut candidates);
            can_match = filters.ingredient.is_some();
        } else {
            let explicit_recipe = text.split_whitespace().find(|token| {
                token.contains(':')
                    && is_id(token)
                    && recipe_ids.contains(*token)
                    && !names.contains_key(*token)
            });
            if let Some(id) = explicit_recipe {
                filters.id = Some(id.into());
            } else {
                filters.output = one_name(ids, text, &mut candidates);
            }
            can_match = true;
        }
    }
    let named_dynamic = filters
        .output
        .as_ref()
        .filter(|id| recipe_ids.contains(*id))
        .cloned();
    let lexical = filters.id.is_none()
        && filters.output.is_none()
        && filters.ingredient.is_none()
        && filters.station.is_none()
        && serializer.is_none();
    Ok(Intent {
        filters,
        candidates,
        serializer,
        named_dynamic,
        lexical,
        can_match,
        blocked_name: false,
    })
}

pub(crate) fn rank(text: &str, names: &Names, recipes: &mut Vec<Recipe>) {
    let tokens: Vec<_> = text.split_whitespace().collect();
    let mut label_by_item = BTreeMap::<&str, Vec<&str>>::new();
    for (label, items) in names {
        for item in items {
            label_by_item.entry(item).or_default().push(label);
        }
    }
    let mut scored = Vec::new();
    for recipe in recipes.drain(..) {
        let path = recipe.id.replace('_', " ");
        let mut labels = vec![
            recipe.id.as_str(),
            path.as_str(),
            recipe.serializer.as_str(),
        ];
        if let RecipeResult::Fixed { item, .. } = &recipe.result
            && let Some(aliases) = label_by_item.get(item.as_str())
        {
            labels.extend(aliases);
        }
        let score = labels
            .iter()
            .map(|label| {
                if label.contains(text) {
                    tokens.len() + 1
                } else {
                    tokens
                        .iter()
                        .filter(|token| label.contains(**token))
                        .count()
                }
            })
            .max()
            .unwrap_or(0);
        if score > 0 {
            scored.push((score, recipe));
        }
    }
    scored.sort_by(|(a, left), (b, right)| b.cmp(a).then_with(|| left.id.cmp(&right.id)));
    recipes.extend(scored.into_iter().map(|(_, r)| r));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str, aliases: &[(&str, &str)], historical_names: &[&str]) -> Intent {
        let mut names = Names::new();
        for &(label, id) in aliases {
            names.entry(label.into()).or_default().insert(id.into());
        }
        interpret(
            text,
            text,
            &names,
            &BTreeSet::new(),
            &historical_names.iter().map(|name| (*name).into()).collect(),
        )
        .unwrap()
    }

    #[test]
    fn historical_name_blocks_shorter_matches_and_fallbacks() {
        let aliases = [
            ("橡木木板", "minecraft:oak_planks"),
            ("橡木楼梯", "minecraft:oak_stairs"),
            ("工作台", "minecraft:crafting_table"),
        ];
        let historical = ["苍白橡木木板", "苍白橡木楼梯"];
        for text in [
            "苍白橡木木板怎么做",
            "在工作台怎么做苍白橡木木板",
            "用苍白橡木木板做橡木楼梯",
            "用橡木木板做苍白橡木楼梯",
        ] {
            let intent = query(text, &aliases, &historical);
            assert!(intent.blocked_name, "{text}");
            assert!(!intent.can_match, "{text}");
            assert!(!intent.lexical, "{text}");
            assert_eq!(intent.filters.output, None, "{text}");
            assert_eq!(intent.filters.ingredient, None, "{text}");
            assert_eq!(intent.filters.station, None, "{text}");
            assert!(intent.candidates.is_empty(), "{text}");
        }

        let legacy = query("苍白橡木木板怎么做", &aliases, &[]);
        assert!(!legacy.blocked_name);
        assert_eq!(
            legacy.filters.output.as_deref(),
            Some("minecraft:oak_planks")
        );
    }

    #[test]
    fn active_names_win_ties_and_keep_the_longest_item_per_clause() {
        let aliases = [
            ("橡木木板", "minecraft:oak_planks"),
            ("苍白橡木木板", "minecraft:pale_oak_planks"),
            ("橡木楼梯", "minecraft:oak_stairs"),
            ("苍白橡木楼梯", "minecraft:pale_oak_stairs"),
        ];
        let intent = query(
            "用苍白橡木木板做苍白橡木楼梯",
            &aliases,
            &["苍白橡木木板", "苍白橡木楼梯", "橡木"],
        );
        assert!(!intent.blocked_name);
        assert!(intent.can_match);
        assert_eq!(
            intent.filters.ingredient.as_deref(),
            Some("minecraft:pale_oak_planks")
        );
        assert_eq!(
            intent.filters.output.as_deref(),
            Some("minecraft:pale_oak_stairs")
        );
        assert!(intent.candidates.is_empty());
    }

    #[test]
    fn active_longer_item_does_not_turn_its_fragment_into_a_station() {
        let intent = query(
            "灵魂营火怎么做",
            &[
                ("营火", "minecraft:campfire"),
                ("灵魂营火", "minecraft:soul_campfire"),
            ],
            &["苍白橡木木板"],
        );
        assert_eq!(
            intent.filters.output.as_deref(),
            Some("minecraft:soul_campfire")
        );
        assert_eq!(intent.filters.station, None);
    }
}
