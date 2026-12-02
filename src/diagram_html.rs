use std::fmt::Write as _;

use mc_recipe_kb::{
    DiagramAlternative, DiagramLayout, DiagramLegendEntry, DiagramPort, DiagramPortContents,
    DiagramProcess, Evidence, RecipeDiagram, RecipeResult, Station, diagram_png_base64,
};

const PAGE_START: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>配方图例</title>
  <style>
    :root { color-scheme: light; color: #24291f; background: #f4f2e9; font: 16px/1.55 system-ui, sans-serif; }
    * { box-sizing: border-box; }
    body { margin: 0; }
    main { max-width: 68rem; margin: auto; padding: clamp(1rem, 4vw, 3rem); }
    header { border-top: .375rem solid #446458; padding-top: 1rem; margin-bottom: 1.5rem; }
    h1, h2, p, figure { margin: 0; }
    h1 { font-size: clamp(1.55rem, 4vw, 2.4rem); }
    h2 { font-size: 1.15rem; }
    .meta, figcaption, .qualifier { color: #4f594f; }
    .meta + p, figcaption, details { margin-top: .5rem; }
    .layout { display: grid; grid-template-columns: minmax(0, 1.1fr) minmax(0, 1fr); gap: 1.5rem; align-items: start; }
    .card { min-width: 0; border: 1px solid #d8d6ca; border-radius: .7rem; padding: 1rem; background: #fffdf7; }
    img { width: 100%; height: auto; display: block; }
    ol, ul, dl { padding: 0; margin: 0; }
    .legend { list-style: none; }
    .legend > li { margin-top: .75rem; padding-top: .75rem; border-top: 1px solid #e3e0d5; }
    .legend ul { padding-inline-start: 1.25rem; }
    .symbol { display: inline-grid; place-items: center; width: 1.8rem; height: 1.8rem; margin-inline-end: .45rem; background: #e2ebe2; color: #29473b; border: 1px solid #a3b7a9; border-radius: .35rem; font-weight: 700; }
    summary { cursor: pointer; color: #2d5142; font-weight: 650; }
    :focus-visible { outline: .15rem solid #2d5142; outline-offset: .2rem; }
    code { overflow-wrap: anywhere; font-family: ui-monospace, monospace; font-size: .9em; }
    table { border-collapse: collapse; margin-top: .5rem; text-align: center; }
    td { width: 2.5rem; height: 2.5rem; border: 1px solid #b3b8a9; font: 700 1.05rem ui-monospace, monospace; }
    .source { margin-top: 1.5rem; }
    .process-flow { display: grid; grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr) auto minmax(0, 1fr); align-items: start; gap: .75rem; }
    .process-flow h2, .port-name { overflow-wrap: anywhere; }
    .process-arrow { align-self: center; justify-self: center; color: #446458; font-size: 1.35rem; }
    .process-image { margin-top: 1.5rem; }
    .conditions { padding-inline-start: 1.25rem; margin-top: .5rem; }
    .conditions li { overflow-wrap: anywhere; }
    dl { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: .2rem .7rem; margin-top: .5rem; }
    dd { margin: 0; }
    @media (max-width: 46rem) { .layout { grid-template-columns: minmax(0, 1fr); gap: 1rem; } }
    @media (max-width: 46rem) {
      .process-flow { grid-template-columns: minmax(0, 1fr); gap: .4rem; }
      .process-arrow { transform: rotate(90deg); }
    }
  </style>
</head>
<body>
<main>
"#;

pub(super) fn render(diagram: &RecipeDiagram, include_image: bool) -> String {
    let mut html = PAGE_START.to_owned();
    let version = escaped(&diagram.scope.version);
    let id = escaped(&diagram.id);
    let station = match &diagram.layout {
        DiagramLayout::Process { process } => process.context.name.as_str(),
        _ => station_name(&diagram.station),
    };
    let title = diagram
        .result_name
        .as_deref()
        .unwrap_or(match &diagram.result {
            RecipeResult::Fixed { item, .. } => item,
            RecipeResult::CodeDefined => &diagram.id,
        });
    write!(
        html,
        "<header><p class=\"meta\">Java {version} · {}</p><h1>{}</h1><p>配方 ID <code>{id}</code></p>",
        escaped(station),
        escaped(title),
    )
    .unwrap();
    if !matches!(diagram.layout, DiagramLayout::Process { .. }) {
        html.push_str("<p>产物 ");
        match &diagram.result {
            RecipeResult::Fixed { item, count } => {
                write_item(&mut html, item, diagram.result_name.as_deref());
                write!(html, " × {count}").unwrap();
            }
            RecipeResult::CodeDefined => html.push_str("由游戏代码决定"),
        }
        html.push_str("</p>");
    }
    if diagram.scope.bundle || !diagram.scope.packs.is_empty() {
        html.push_str("<p>启用的数据包 ");
        let packs = diagram
            .scope
            .bundle
            .then_some("minecraft:bundle")
            .into_iter()
            .chain(diagram.scope.packs.iter().map(String::as_str));
        for pack in packs {
            write!(html, "<code>{}</code> ", escaped(pack)).unwrap();
        }
        html.push_str("</p>");
    }
    html.push_str("</header>");

    match &diagram.layout {
        DiagramLayout::Available {
            width,
            height,
            grid,
            legend,
        } => {
            let png = if include_image {
                diagram_png_base64(diagram).ok()
            } else {
                None
            };
            html.push_str(
                "<div class=\"layout\"><figure class=\"card\" aria-label=\"工作台九宫格\">",
            );
            if let Some(png) = &png {
                write!(html, "<img src=\"data:image/png;base64,{png}\" alt=\"工作台九宫格及材料标记。文本摆法和完整材料图例见本页。\">").unwrap();
            }
            let caption = if *width == 3 && *height == 3 {
                "工作台摆法"
            } else {
                "示例摆法"
            };
            let details = if png.is_some() { "" } else { " open" };
            write!(
                html,
                "<figcaption>{caption} · 原图案 {width} 列 × {height} 行<details{details}><summary>文本摆法</summary><table aria-label=\"工作台九宫格\"><tbody>",
            )
            .unwrap();
            for row in grid {
                html.push_str("<tr>");
                for cell in row {
                    if let Some(symbol) = cell {
                        write!(html, "<td>{}</td>", escaped(&symbol.to_string())).unwrap();
                    } else {
                        html.push_str("<td aria-label=\"空格\">·</td>");
                    }
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table></details></figcaption></figure><section class=\"card\"><h2>材料图例</h2><ol class=\"legend\">");
            for entry in legend {
                let count = grid
                    .iter()
                    .flatten()
                    .filter(|cell| **cell == Some(entry.symbol))
                    .count();
                write_entry(&mut html, entry, count);
            }
            html.push_str("</ol></section></div>");
        }
        DiagramLayout::Process { process } => {
            write_process(&mut html, process);
            if include_image && let Ok(png) = diagram_png_base64(diagram) {
                write!(
                    html,
                    "<figure class=\"card process-image\"><img src=\"data:image/png;base64,{png}\" alt=\"流程示意图。输入、处理条件和输出在上方列出。\"></figure>"
                )
                .unwrap();
            }
        }
        DiagramLayout::Unavailable { reason } => {
            write!(
                html,
                "<section class=\"card\"><h2>九宫格图例不可用</h2><p>{}</p><p>配方类型 <code>{}</code></p></section>",
                escaped(reason),
                escaped(&diagram.serializer),
            )
            .unwrap();
        }
    }

    html.push_str("<section class=\"card source\"><h2>原始配方来源</h2>");
    write_evidence(&mut html, &diagram.evidence);
    html.push_str("</section></main></body></html>");
    html
}

fn write_process(html: &mut String, process: &DiagramProcess) {
    html.push_str("<div class=\"process-flow\">");
    write_ports(html, "输入", "任选一种", &process.inputs);
    html.push_str("<span class=\"process-arrow\" aria-hidden=\"true\">→</span>");
    write!(
        html,
        "<section class=\"card\"><h2>{}</h2><p><code>{}</code></p>",
        escaped(&process.context.name),
        escaped(&process.context.id),
    )
    .unwrap();
    if process.duration_ticks.is_some() || process.experience.is_some() {
        html.push_str("<dl>");
        if let Some(ticks) = process.duration_ticks {
            write!(html, "<dt>处理用时</dt><dd>{ticks} 刻</dd>").unwrap();
        }
        if let Some(experience) = process.experience {
            write!(html, "<dt>配方经验字段</dt><dd>{experience}</dd>").unwrap();
        }
        html.push_str("</dl>");
    }
    if !process.conditions.is_empty() {
        html.push_str("<ul class=\"conditions\" aria-label=\"处理条件\">");
        for condition in &process.conditions {
            write!(html, "<li>{}</li>", escaped(&condition.description)).unwrap();
        }
        html.push_str("</ul>");
    }
    html.push_str("</section><span class=\"process-arrow\" aria-hidden=\"true\">→</span>");
    write_ports(html, "输出", "候选产物", &process.outputs);
    html.push_str("</div>");
}

fn write_ports(html: &mut String, heading: &str, alternatives_label: &str, ports: &[DiagramPort]) {
    write!(html, "<section class=\"card\"><h2>{heading}</h2>").unwrap();
    if ports.is_empty() {
        write!(html, "<p>无{heading}项</p></section>").unwrap();
        return;
    }
    html.push_str("<ul class=\"legend\">");
    for port in ports {
        write!(
            html,
            "<li><p class=\"port-name\"><strong>{}</strong>",
            escaped(&port.name)
        )
        .unwrap();
        if let Some(amount) = &port.amount {
            let unit = if amount.unit == "item" {
                "件"
            } else {
                &amount.unit
            };
            write!(html, " · {} {}", amount.value, escaped(unit)).unwrap();
        }
        html.push_str("</p>");
        match &port.contents {
            DiagramPortContents::Items { alternatives } => {
                if alternatives.len() > 1 || alternatives.iter().any(|option| option.tag.is_some())
                {
                    write!(html, "<p class=\"qualifier\">{alternatives_label}</p>").unwrap();
                }
                write_alternatives(html, alternatives);
            }
            DiagramPortContents::Resource { id, name } => {
                html.push_str("<p>");
                write_item(html, id, name.as_deref());
                html.push_str("</p>");
            }
            DiagramPortContents::Dynamic { description } => {
                write!(html, "<p>{}</p>", escaped(description)).unwrap();
            }
        }
        html.push_str("</li>");
    }
    html.push_str("</ul></section>");
}

fn write_entry(html: &mut String, entry: &DiagramLegendEntry, count: usize) {
    let qualifier = if entry.choose_one {
        "每格任选一种"
    } else {
        "每格一件"
    };
    write!(
        html,
        "<li><p><span class=\"symbol\">{}</span><span class=\"qualifier\">{count} 格 · {qualifier}</span></p>",
        escaped(&entry.symbol.to_string()),
    )
    .unwrap();
    write_alternatives(html, &entry.alternatives);
    html.push_str("</li>");
}

fn write_alternatives(html: &mut String, alternatives: &[DiagramAlternative]) {
    html.push_str("<ul>");
    for alternative in alternatives {
        html.push_str("<li>");
        if let Some(item) = &alternative.item {
            let name = alternative
                .items
                .iter()
                .find(|member| member.id == *item)
                .and_then(|member| member.name.as_deref());
            write_item(html, item, name);
        } else if let Some(tag) = &alternative.tag {
            write!(html, "标签 <code>#{}</code>", escaped(tag)).unwrap();
            let count = alternative.items.len();
            if count == 0 {
                html.push_str("<p>此版本和数据包范围内没有可用物品。</p>");
            } else {
                let open = if count <= 4 { " open" } else { "" };
                write!(
                    html,
                    "<details{open}><summary>标签成员（{count}）</summary><ul>"
                )
                .unwrap();
                for member in &alternative.items {
                    html.push_str("<li>");
                    write_item(html, &member.id, member.name.as_deref());
                    html.push_str("</li>");
                }
                html.push_str("</ul></details>");
            }
        }
        if !alternative.evidence.is_empty() {
            html.push_str("<details><summary>材料来源</summary>");
            for evidence in &alternative.evidence {
                write_evidence(html, evidence);
            }
            html.push_str("</details>");
        }
        html.push_str("</li>");
    }
    html.push_str("</ul>");
}

fn write_evidence(html: &mut String, evidence: &Evidence) {
    write!(
        html,
        "<dl><dt>来源版本</dt><dd>Java {}</dd><dt>文件</dt><dd><code>{}</code></dd><dt>提交</dt><dd><code>{}</code></dd><dt>SHA-256</dt><dd><code>{}</code></dd></dl>",
        escaped(&evidence.version),
        escaped(&evidence.path),
        escaped(&evidence.source_commit),
        escaped(&evidence.sha256),
    )
    .unwrap();
}

fn write_item(html: &mut String, id: &str, name: Option<&str>) {
    if let Some(name) = name.filter(|name| *name != id) {
        write!(html, "{} ", escaped(name)).unwrap();
    }
    write!(html, "<code>{}</code>", escaped(id)).unwrap();
}

fn station_name(station: &Station) -> &'static str {
    match station {
        Station::Crafting => "工作台",
        Station::Smelting => "熔炉",
        Station::Blasting => "高炉",
        Station::Smoking => "烟熏炉",
        Station::Campfire => "营火",
        Station::Stonecutting => "切石机",
        Station::Smithing => "锻造台",
        Station::Brewing => "酿造台",
    }
}

fn escaped(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(character),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_recipe_kb::{DiagramAmount, DiagramCondition, DiagramProcessContext, Scope};

    #[test]
    fn escapes_html_labels_and_paths() {
        assert_eq!(escaped("图例 <&>\"'"), "图例 &lt;&amp;&gt;&quot;&#39;");
    }

    #[test]
    fn process_keeps_custom_context_resources_and_conditions_without_an_image() {
        let diagram = RecipeDiagram {
            scope: Scope::new("1.20.1"),
            id: "example:reaction".into(),
            station: Station::Crafting,
            serializer: "example:reaction".into(),
            result: RecipeResult::CodeDefined,
            result_name: None,
            evidence: Evidence {
                edition: "java".into(),
                version: "1.20.1".into(),
                path: "data/example/recipes/reaction.json".into(),
                source_commit: "commit".into(),
                sha256: "checksum".into(),
            },
            layout: DiagramLayout::Process {
                process: DiagramProcess {
                    context: DiagramProcessContext {
                        id: "example:reactor".into(),
                        name: "反应器".into(),
                    },
                    inputs: vec![DiagramPort {
                        role: "fluid_in".into(),
                        name: "液体入口".into(),
                        amount: Some(DiagramAmount {
                            value: 250,
                            unit: "mB".into(),
                        }),
                        contents: DiagramPortContents::Resource {
                            id: "minecraft:water".into(),
                            name: Some("水".into()),
                        },
                    }],
                    outputs: vec![DiagramPort {
                        role: "world_out".into(),
                        name: "世界变化".into(),
                        amount: None,
                        contents: DiagramPortContents::Dynamic {
                            description: "替换目标方块".into(),
                        },
                    }],
                    conditions: vec![DiagramCondition {
                        id: "example:min_temperature".into(),
                        description: "温度 >= 80".into(),
                    }],
                    duration_ticks: Some(120),
                    experience: Some(0.25),
                },
            },
        };
        let html = render(&diagram, false);
        for expected in [
            "Java 1.20.1 · 反应器",
            "example:reactor",
            "液体入口",
            "250 mB",
            "minecraft:water",
            "温度 &gt;= 80",
            "120 刻",
            "配方经验字段</dt><dd>0.25",
            "替换目标方块",
            "data/example/recipes/reaction.json",
        ] {
            assert!(html.contains(expected), "missing {expected}");
        }
        assert!(!html.contains("<img"));
    }

    #[test]
    fn image_opt_out_opens_the_text_grid_and_keeps_the_legend() {
        let diagram = RecipeDiagram {
            scope: Scope::new("1.20.1"),
            id: "minecraft:crafting_table".into(),
            station: Station::Crafting,
            serializer: "minecraft:crafting_shaped".into(),
            result: RecipeResult::Fixed {
                item: "minecraft:crafting_table".into(),
                count: 1,
            },
            result_name: Some("工作台".into()),
            evidence: Evidence {
                edition: "java".into(),
                version: "1.20.1".into(),
                path: "data/minecraft/recipes/crafting_table.json".into(),
                source_commit: "commit".into(),
                sha256: "checksum".into(),
            },
            layout: DiagramLayout::Available {
                width: 2,
                height: 2,
                grid: [
                    [Some('A'), Some('A'), None],
                    [Some('A'), Some('A'), None],
                    [None; 3],
                ],
                legend: vec![DiagramLegendEntry {
                    symbol: 'A',
                    source_symbol: '#',
                    choose_one: true,
                    alternatives: vec![DiagramAlternative {
                        item: None,
                        tag: Some("minecraft:planks".into()),
                        items: vec![],
                        evidence: vec![],
                    }],
                }],
            },
        };

        let text_only = render(&diagram, false);
        assert!(!text_only.contains("<img"));
        assert!(text_only.contains("<details open><summary>文本摆法</summary>"));
        assert_eq!(text_only.matches("<td>A</td>").count(), 4);
        assert!(text_only.contains("#minecraft:planks"));
        assert!(text_only.contains("data/minecraft/recipes/crafting_table.json"));

        let with_image = render(&diagram, true);
        assert!(with_image.contains("<img src=\"data:image/png;base64,"));
        assert!(with_image.contains("<details><summary>文本摆法</summary>"));
    }
}
