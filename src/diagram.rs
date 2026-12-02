use serde::{Deserialize, Serialize};

use crate::{Error, Evidence, Ingredient, Recipe, RecipeResult, Result, Scope, Station};

/// View of one effective recipe and its diagram.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipeDiagram {
    pub scope: Scope,
    pub id: String,
    pub station: Station,
    pub serializer: String,
    pub result: RecipeResult,
    pub result_name: Option<String>,
    pub evidence: Evidence,
    #[serde(flatten)]
    pub layout: DiagramLayout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DiagramLayout {
    Available {
        width: u8,
        height: u8,
        /// One item per occupied cell. None represents an empty slot.
        grid: [[Option<char>; 3]; 3],
        legend: Vec<DiagramLegendEntry>,
    },
    Process {
        process: DiagramProcess,
    },
    Unavailable {
        reason: String,
    },
}

impl DiagramLayout {
    pub fn has_image(&self) -> bool {
        !matches!(self, Self::Unavailable { .. })
    }
}

/// A transformation that can take place at a workstation or under world conditions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramProcess {
    pub context: DiagramProcessContext,
    pub inputs: Vec<DiagramPort>,
    pub outputs: Vec<DiagramPort>,
    pub conditions: Vec<DiagramCondition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ticks: Option<u32>,
    /// Value declared by the recipe data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experience: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramProcessContext {
    /// Namespaced ID of a workstation, machine, or world context.
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramPort {
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<DiagramAmount>,
    pub contents: DiagramPortContents,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramAmount {
    pub value: u32,
    /// Unit used by the adapter, such as item or mB.
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiagramPortContents {
    Items {
        alternatives: Vec<DiagramAlternative>,
    },
    Resource {
        id: String,
        name: Option<String>,
    },
    Dynamic {
        description: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramCondition {
    pub id: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramLegendEntry {
    pub symbol: char,
    pub source_symbol: char,
    /// Each occurrence of the symbol can independently use any listed match.
    pub choose_one: bool,
    pub alternatives: Vec<DiagramAlternative>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramAlternative {
    pub item: Option<String>,
    pub tag: Option<String>,
    pub items: Vec<DiagramItem>,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagramItem {
    pub id: String,
    pub name: Option<String>,
}

impl RecipeDiagram {
    pub(crate) fn from_recipe(
        scope: Scope,
        recipe: Recipe,
        custom_layout: Option<DiagramLayout>,
        mut item_name: impl FnMut(&str) -> Result<Option<String>>,
    ) -> Result<Self> {
        let result_name = match &recipe.result {
            RecipeResult::Fixed { item, .. } => item_name(item)?,
            RecipeResult::CodeDefined => None,
        };
        let layout = if let Some(layout) = custom_layout {
            layout
        } else if recipe.serializer == "minecraft:crafting_shaped" {
            shaped_layout(&recipe, &mut item_name)?
        } else if let Some((id, name)) = process_context(&recipe.serializer) {
            process_layout(&recipe, id, name, result_name.as_deref(), &mut item_name)?
        } else {
            let reason = match recipe.serializer.as_str() {
                "minecraft:crafting_shapeless" => "无序合成允许材料放在任意格。",
                _ if recipe.station == Station::Crafting => "特殊合成的摆法由游戏代码决定。",
                _ => "此配方类型暂无图例。",
            };
            DiagramLayout::Unavailable {
                reason: reason.into(),
            }
        };
        Ok(Self {
            scope,
            id: recipe.id,
            station: recipe.station,
            serializer: recipe.serializer,
            result: recipe.result,
            result_name,
            evidence: recipe.evidence,
            layout,
        })
    }
}

fn process_context(serializer: &str) -> Option<(&'static str, &'static str)> {
    Some(match serializer {
        "minecraft:smelting" => ("minecraft:furnace", "熔炉"),
        "minecraft:blasting" => ("minecraft:blast_furnace", "高炉"),
        "minecraft:smoking" => ("minecraft:smoker", "烟熏炉"),
        "minecraft:campfire_cooking" => ("minecraft:campfire", "营火"),
        "minecraft:stonecutting" => ("minecraft:stonecutter", "切石机"),
        _ => return None,
    })
}

fn process_layout(
    recipe: &Recipe,
    context_id: &str,
    context_name: &str,
    result_name: Option<&str>,
    item_name: &mut impl FnMut(&str) -> Result<Option<String>>,
) -> Result<DiagramLayout> {
    let [ingredient] = recipe.ingredients.as_slice() else {
        return Err(Error::InvalidData(format!("{} 的输入槽无效", recipe.id)));
    };
    let RecipeResult::Fixed { item, count } = &recipe.result else {
        return Err(Error::InvalidData(format!("{} 缺少固定产物", recipe.id)));
    };
    Ok(DiagramLayout::Process {
        process: DiagramProcess {
            context: DiagramProcessContext {
                id: context_id.into(),
                name: context_name.into(),
            },
            inputs: vec![DiagramPort {
                role: ingredient.role.clone(),
                name: "材料".into(),
                amount: Some(item_amount(ingredient.count)),
                contents: DiagramPortContents::Items {
                    alternatives: diagram_alternatives(ingredient, item_name)?,
                },
            }],
            outputs: vec![DiagramPort {
                role: "result".into(),
                name: "产物".into(),
                amount: Some(item_amount(*count)),
                contents: DiagramPortContents::Items {
                    alternatives: vec![DiagramAlternative {
                        item: Some(item.clone()),
                        tag: None,
                        items: vec![DiagramItem {
                            id: item.clone(),
                            name: result_name.map(str::to_owned),
                        }],
                        evidence: vec![],
                    }],
                },
            }],
            conditions: vec![],
            duration_ticks: recipe.cooking_ticks,
            experience: recipe.experience,
        },
    })
}

fn item_amount(value: u32) -> DiagramAmount {
    DiagramAmount {
        value,
        unit: "item".into(),
    }
}

fn diagram_alternatives(
    ingredient: &Ingredient,
    item_name: &mut impl FnMut(&str) -> Result<Option<String>>,
) -> Result<Vec<DiagramAlternative>> {
    ingredient
        .alternatives
        .iter()
        .map(|option| {
            let items = option
                .items
                .iter()
                .map(|id| {
                    Ok(DiagramItem {
                        id: id.clone(),
                        name: item_name(id)?,
                    })
                })
                .collect::<Result<_>>()?;
            Ok(DiagramAlternative {
                item: option.item.clone(),
                tag: option.tag.clone(),
                items,
                evidence: option.evidence.clone(),
            })
        })
        .collect()
}

fn shaped_layout(
    recipe: &Recipe,
    item_name: &mut impl FnMut(&str) -> Result<Option<String>>,
) -> Result<DiagramLayout> {
    let invalid_pattern = || Error::InvalidData(format!("{} 的配方图案无效", recipe.id));
    let pattern = recipe.pattern.as_ref().ok_or_else(invalid_pattern)?;
    let width = pattern.first().ok_or_else(invalid_pattern)?.chars().count();
    let height = pattern.len();
    if !(1..=3).contains(&width)
        || height > 3
        || pattern.iter().any(|row| row.chars().count() != width)
    {
        return Err(invalid_pattern());
    }

    let mut grid = [[None; 3]; 3];
    let mut legend: Vec<DiagramLegendEntry> = Vec::new();
    for (row, pattern_row) in pattern.iter().enumerate() {
        for (column, source_symbol) in pattern_row.chars().enumerate() {
            if source_symbol == ' ' {
                continue;
            }
            if let Some(entry) = legend
                .iter()
                .find(|entry| entry.source_symbol == source_symbol)
            {
                grid[row][column] = Some(entry.symbol);
                continue;
            }

            let role = source_symbol.to_string();
            let ingredient = recipe
                .ingredients
                .iter()
                .find(|ingredient| ingredient.role == role && !ingredient.alternatives.is_empty())
                .ok_or_else(invalid_pattern)?;
            let is_array = recipe
                .definition
                .as_ref()
                .and_then(|raw| raw.get("key"))
                .and_then(|key| key.get(&role))
                .is_some_and(serde_json::Value::is_array);
            let choose_one = is_array
                || ingredient.alternatives.len() > 1
                || ingredient
                    .alternatives
                    .iter()
                    .any(|option| option.tag.is_some());
            let symbol = char::from(b'A' + legend.len() as u8);
            grid[row][column] = Some(symbol);
            legend.push(DiagramLegendEntry {
                symbol,
                source_symbol,
                choose_one,
                alternatives: diagram_alternatives(ingredient, item_name)?,
            });
        }
    }
    if legend.is_empty() {
        return Err(invalid_pattern());
    }
    Ok(DiagramLayout::Available {
        width: width as u8,
        height: height as u8,
        grid,
        legend,
    })
}
