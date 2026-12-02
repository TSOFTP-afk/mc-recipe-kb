use std::io::{self, BufRead, Write};

use mc_recipe_kb::{
    DiagramAlternative, DiagramLayout, DiagramPort, DiagramPortContents, RecipeDiagram,
    RecipeResult, ToolError, ToolService, diagram_png_base64, tool_definitions,
};
use serde_json::{Value, json};

const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MODERN_VERSION: &str = "2026-07-28";
const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
const INSTRUCTIONS: &str = "查询配方前先确定 Java 版本。配方工具需要显式传入 version。";

pub(crate) fn serve(service: &ToolService) -> Result<(), Box<dyn std::error::Error>> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut buffer = Vec::new();
    let mut session = Session::new(tool_definitions());

    loop {
        let response = match read_frame(&mut input, &mut buffer)? {
            Frame::End => return Ok(()),
            Frame::Oversized => Some(error(Value::Null, -32600, "MCP message is too large")),
            Frame::Message => match serde_json::from_slice(&buffer) {
                Ok(message) => session.handle(message, |name, args| {
                    if name == "recipe_diagram" {
                        let (diagram, include_image) = service.diagram_with_options(args)?;
                        return ToolOutput::diagram(diagram, include_image);
                    }
                    service.call(name, args).map(ToolOutput::json)
                }),
                Err(_) => Some(error(Value::Null, -32700, "Parse error")),
            },
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

enum Frame {
    End,
    Oversized,
    Message,
}

fn read_frame(input: &mut impl BufRead, message: &mut Vec<u8>) -> io::Result<Frame> {
    message.clear();
    let mut oversized = false;
    loop {
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            return Ok(if oversized {
                Frame::Oversized
            } else if message.is_empty() {
                Frame::End
            } else {
                Frame::Message
            });
        }
        let newline = bytes.iter().position(|&byte| byte == b'\n');
        let end = newline.unwrap_or(bytes.len());
        oversized |= message.len() + end > MAX_MESSAGE_BYTES;
        if !oversized {
            message.extend_from_slice(&bytes[..end]);
        }
        input.consume(end + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(if oversized {
                Frame::Oversized
            } else {
                Frame::Message
            });
        }
    }
}

#[derive(PartialEq)]
enum LegacyState {
    AwaitingInitialize,
    AwaitingNotification,
    Ready,
}

struct Session {
    definitions: Value,
    legacy: LegacyState,
}

struct ToolOutput {
    structured: Value,
    extra_content: Vec<Value>,
}

impl ToolOutput {
    fn json(structured: Value) -> Self {
        Self {
            structured,
            extra_content: Vec::new(),
        }
    }

    fn diagram(diagram: RecipeDiagram, include_image: bool) -> Result<Self, ToolError> {
        let structured = serde_json::to_value(&diagram).map_err(|error| ToolError {
            code: "internal_error",
            message: error.to_string(),
        })?;
        let mut extra_content = vec![json!({"type": "text", "text": diagram_text(&diagram)})];
        if include_image && diagram.layout.has_image() {
            match diagram_png_base64(&diagram) {
                Ok(data) => extra_content.push(json!({
                    "type": "image",
                    "mimeType": "image/png",
                    "data": data,
                })),
                Err(error) => eprintln!("无法生成 {} 配方图例图片 {error}", diagram.id),
            }
        }
        Ok(Self {
            structured,
            extra_content,
        })
    }
}

fn item_label(id: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{name}（{id}）"),
        None => id.to_owned(),
    }
}

fn alternative_labels(alternatives: &[DiagramAlternative]) -> String {
    let mut choices = Vec::new();
    for alternative in alternatives {
        let members: Vec<_> = alternative
            .items
            .iter()
            .map(|item| item_label(&item.id, item.name.as_deref()))
            .collect();
        if let Some(tag) = &alternative.tag {
            let members = if members.is_empty() {
                "无可用成员".into()
            } else {
                members.join("、")
            };
            choices.push(format!("#{tag}（{members}）"));
        } else if let Some(item) = &alternative.item {
            choices.push(members.into_iter().next().unwrap_or_else(|| item.clone()));
        }
    }
    choices.join(" 或 ")
}

fn port_label(port: &DiagramPort, direction: &str) -> String {
    let amount = match &port.amount {
        Some(amount) if amount.unit == "item" => format!(" · {} 件", amount.value),
        Some(amount) => format!(" · {} {}", amount.value, amount.unit),
        None => String::new(),
    };
    let contents = match &port.contents {
        DiagramPortContents::Items { alternatives } => alternative_labels(alternatives),
        DiagramPortContents::Resource { id, name } => item_label(id, name.as_deref()),
        DiagramPortContents::Dynamic { description } => description.clone(),
    };
    format!("{direction} {}{amount} · {contents}", port.name)
}

fn diagram_text(diagram: &RecipeDiagram) -> String {
    let station = match &diagram.layout {
        DiagramLayout::Process { process } => {
            item_label(&process.context.id, Some(&process.context.name))
        }
        _ => diagram.station.as_str().into(),
    };
    let mut lines = vec![format!(
        "Java {} · {station} · {}（来源版本 {}）",
        diagram.scope.version, diagram.id, diagram.evidence.version,
    )];
    if !matches!(&diagram.layout, DiagramLayout::Process { .. }) {
        lines.push(match &diagram.result {
            RecipeResult::Fixed { item, count } => format!(
                "产出 {} ×{count}",
                item_label(item, diagram.result_name.as_deref())
            ),
            RecipeResult::CodeDefined => "产出由游戏代码决定".into(),
        });
    }
    match &diagram.layout {
        DiagramLayout::Available {
            width,
            height,
            grid,
            legend,
        } => {
            if *width < 3 || *height < 3 {
                lines.push(format!("{width}×{height} 图案的示例摆法"));
            }
            for row in grid {
                let [left, middle, right] = row.map(|slot| slot.unwrap_or('·'));
                lines.push(format!("{left} {middle} {right}"));
            }
            for entry in legend {
                let condition = if entry.choose_one {
                    "每格任选一种 · "
                } else {
                    ""
                };
                lines.push(format!(
                    "{} · {condition}{}",
                    entry.symbol,
                    alternative_labels(&entry.alternatives)
                ));
            }
        }
        DiagramLayout::Process { process } => {
            for port in &process.inputs {
                lines.push(port_label(port, "输入"));
            }
            for condition in &process.conditions {
                lines.push(format!("条件 {} · {}", condition.id, condition.description));
            }
            if let Some(ticks) = process.duration_ticks {
                lines.push(format!("处理时间 {ticks} 游戏刻"));
            }
            if let Some(experience) = process.experience {
                lines.push(format!("配方声明经验 {experience}"));
            }
            for port in &process.outputs {
                lines.push(port_label(port, "输出"));
            }
        }
        DiagramLayout::Unavailable { reason } => lines.push(format!("图例不可用 · {reason}")),
    }
    lines.join("\n")
}

impl Session {
    fn new(definitions: Value) -> Self {
        Self {
            definitions,
            legacy: LegacyState::AwaitingInitialize,
        }
    }

    fn handle(
        &mut self,
        message: Value,
        call: impl FnOnce(&str, Value) -> Result<ToolOutput, ToolError>,
    ) -> Option<Value> {
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id");
        let valid_id = id.filter(|id| id.is_string() || id.is_i64() || id.is_u64());
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || method.is_none()
            || (id.is_some() && valid_id.is_none())
        {
            return Some(error(
                valid_id.cloned().unwrap_or(Value::Null),
                -32600,
                "Invalid request",
            ));
        }
        let method = method?;
        let params = message.get("params");
        let Some(id) = valid_id.cloned() else {
            if method == "notifications/initialized"
                && self.legacy == LegacyState::AwaitingNotification
            {
                self.legacy = LegacyState::Ready;
            }
            return None;
        };
        if params.is_some_and(|params| !params.is_object()) {
            return Some(error(id, -32602, "MCP params must be an object"));
        }
        let params = params.unwrap_or(&Value::Null);
        let meta = params.get("_meta").unwrap_or(&Value::Null);
        let declared_version = meta.get(VERSION_KEY);
        let modern = method == "server/discover" || declared_version.is_some();
        if modern {
            match declared_version.and_then(Value::as_str) {
                Some(MODERN_VERSION)
                    if meta
                        .get(CLIENT_CAPABILITIES_KEY)
                        .is_some_and(Value::is_object) => {}
                Some(MODERN_VERSION) => {
                    return Some(error(id, -32602, "Missing MCP client capabilities"));
                }
                Some(requested) => {
                    return Some(json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": {
                            "code": -32022, "message": "Unsupported protocol version",
                            "data": {"supported": supported_versions(), "requested": requested}
                        }
                    }));
                }
                None => return Some(error(id, -32602, "Missing MCP protocol version metadata")),
            }
        } else if method == "initialize" {
            return Some(self.initialize(id, params));
        } else if method == "ping" {
            return Some(success(id, json!({}), false));
        } else if self.legacy != LegacyState::Ready {
            return Some(error(
                id,
                -32602,
                "Complete the MCP initialize handshake or supply modern protocol metadata",
            ));
        }

        Some(match method {
            "server/discover" => success(
                id,
                json!({
                    "supportedVersions": supported_versions(),
                    "capabilities": {"tools": {}},
                    "instructions": INSTRUCTIONS,
                }),
                modern,
            ),
            "tools/list" if params.get("cursor").is_some() => {
                error(id, -32602, "Unknown tools cursor")
            }
            "tools/list" => success(id, json!({"tools": self.definitions}), modern),
            "tools/call" => self.call_tool(id, params, modern, call),
            _ => error(id, -32601, "Method not found"),
        })
    }

    fn initialize(&mut self, id: Value, params: &Value) -> Value {
        if self.legacy != LegacyState::AwaitingInitialize {
            return error(id, -32602, "MCP initialization has already started");
        }
        let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
            return error(id, -32602, "initialize requires protocolVersion");
        };
        if !params.get("capabilities").is_some_and(Value::is_object)
            || !params.get("clientInfo").is_some_and(Value::is_object)
        {
            return error(
                id,
                -32602,
                "initialize requires capabilities and clientInfo objects",
            );
        }
        let version = LEGACY_VERSIONS
            .iter()
            .copied()
            .find(|version| *version == requested)
            .unwrap_or(LEGACY_VERSIONS[0]);
        self.legacy = LegacyState::AwaitingNotification;
        success(
            id,
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS,
            }),
            false,
        )
    }

    fn call_tool(
        &self,
        id: Value,
        params: &Value,
        modern: bool,
        call: impl FnOnce(&str, Value) -> Result<ToolOutput, ToolError>,
    ) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return error(id, -32602, "tools/call requires a tool name");
        };
        if !self.definitions.as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
        }) {
            return error(id, -32602, &format!("Unknown tool: {name}"));
        }
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !args.is_object() {
            return error(id, -32602, "tools/call arguments must be an object");
        }
        match call(name, args) {
            Ok(output) => {
                let mut blocks =
                    vec![json!({"type": "text", "text": output.structured.to_string()})];
                blocks.extend(output.extra_content);
                let mut content = json!({"content": blocks, "isError": false});
                if modern || output.structured.is_object() {
                    content["structuredContent"] = output.structured;
                }
                success(id, content, modern)
            }
            Err(err) => success(
                id,
                json!({
                    "content": [{"type": "text", "text": json!({"code": err.code, "message": err.message}).to_string()}],
                    "isError": true,
                }),
                modern,
            ),
        }
    }
}

fn supported_versions() -> Vec<&'static str> {
    std::iter::once(MODERN_VERSION)
        .chain(LEGACY_VERSIONS.iter().copied())
        .collect()
}

fn server_info() -> Value {
    json!({"name": "mc-recipe-kb", "version": env!("CARGO_PKG_VERSION")})
}

fn success(id: Value, mut result: Value, modern: bool) -> Value {
    if modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({SERVER_INFO_KEY: server_info()});
    }
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_recipe_kb::{
        DiagramAmount, DiagramCondition, DiagramItem, DiagramLegendEntry, DiagramProcess,
        DiagramProcessContext, Evidence, Scope, Station,
    };

    fn example_diagram() -> RecipeDiagram {
        RecipeDiagram {
            scope: Scope::new("1.20.2"),
            id: "minecraft:furnace".into(),
            station: Station::Crafting,
            serializer: "minecraft:crafting_shaped".into(),
            result: RecipeResult::Fixed {
                item: "minecraft:furnace".into(),
                count: 1,
            },
            result_name: Some("熔炉".into()),
            evidence: Evidence {
                edition: "java".into(),
                version: "1.20.1".into(),
                source_commit: "test".into(),
                path: "furnace.json".into(),
                sha256: "test".into(),
            },
            layout: DiagramLayout::Available {
                width: 3,
                height: 3,
                grid: [
                    [Some('A'), Some('A'), Some('A')],
                    [Some('A'), None, Some('A')],
                    [Some('A'), Some('A'), Some('A')],
                ],
                legend: vec![DiagramLegendEntry {
                    symbol: 'A',
                    source_symbol: '#',
                    choose_one: true,
                    alternatives: vec![DiagramAlternative {
                        item: None,
                        tag: Some("minecraft:stone_crafting_materials".into()),
                        items: vec![DiagramItem {
                            id: "minecraft:cobblestone".into(),
                            name: Some("圆石".into()),
                        }],
                        evidence: Vec::new(),
                    }],
                }],
            },
        }
    }

    #[test]
    fn stdio_reader_recovers_after_oversized_line() {
        let mut bytes = vec![b'x'; MAX_MESSAGE_BYTES + 1];
        bytes.extend_from_slice(b"\n{}\r\n");
        let mut buf = Vec::new();
        let mut input = io::BufReader::with_capacity(32, bytes.as_slice());
        assert!(matches!(
            read_frame(&mut input, &mut buf).unwrap(),
            Frame::Oversized
        ));
        assert!(matches!(
            read_frame(&mut input, &mut buf).unwrap(),
            Frame::Message
        ));
        assert_eq!(buf, b"{}\r");
        assert!(matches!(
            read_frame(&mut input, &mut buf).unwrap(),
            Frame::End
        ));
    }

    #[test]
    fn legacy_handshake_negotiates_and_lists_tools() {
        let mut session = Session::new(json!([{"name": "recipe_get"}]));
        let no_call = |_: &str, _: Value| unreachable!();
        let initialization = session.handle(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {}}
        }), no_call).unwrap();
        assert_eq!(initialization["result"]["protocolVersion"], "2025-06-18");
        let notification = session.handle(
            json!({
                "jsonrpc": "2.0", "method": "notifications/initialized"
            }),
            no_call,
        );
        assert!(notification.is_none());
        let list = session
            .handle(
                json!({"jsonrpc": "2.0", "id": "t", "method": "tools/list"}),
                no_call,
            )
            .unwrap();
        assert_eq!(list["id"], "t");
        assert_eq!(list["result"]["tools"][0]["name"], "recipe_get");
    }

    #[test]
    fn modern_call_can_run_without_a_handshake() {
        let mut session = Session::new(json!([{"name": "recipe_get"}]));
        let response = session
            .handle(
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"_meta": {VERSION_KEY: MODERN_VERSION, CLIENT_CAPABILITIES_KEY: {}},
                               "name": "recipe_get", "arguments": {"version": "1.20.2"}}
                }),
                |name, args| {
                    assert_eq!(name, "recipe_get");
                    Ok(ToolOutput::json(args))
                },
            )
            .unwrap();
        assert_eq!(response["result"]["resultType"], "complete");
        assert_eq!(response["result"]["structuredContent"]["version"], "1.20.2");
        assert_eq!(
            response["result"]["_meta"][SERVER_INFO_KEY]["name"],
            "mc-recipe-kb"
        );
    }

    #[test]
    fn diagram_call_returns_same_data_text_and_png() {
        let mut session = Session::new(json!([{"name": "recipe_diagram"}]));
        let diagram = example_diagram();
        let expected = serde_json::to_value(&diagram).unwrap();
        let response = session
            .handle(
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"_meta": {VERSION_KEY: MODERN_VERSION, CLIENT_CAPABILITIES_KEY: {}},
                               "name": "recipe_diagram",
                               "arguments": {"id": "minecraft:furnace", "version": "1.20.2"}}
                }),
                |name, args| {
                    assert_eq!(name, "recipe_diagram");
                    assert_eq!(args["version"], "1.20.2");
                    ToolOutput::diagram(diagram, true)
                },
            )
            .unwrap();
        let result = &response["result"];
        assert_eq!(result["structuredContent"], expected);
        let content = result["content"].as_array().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(content[0]["text"].as_str().unwrap()).unwrap(),
            expected,
        );
        let text = content[1]["text"].as_str().unwrap();
        assert!(text.contains("A A A\nA · A\nA A A"));
        assert!(text.contains("每格任选一种"));
        assert!(text.contains("圆石（minecraft:cobblestone）"));
        assert!(text.contains("来源版本 1.20.1"));
        assert_eq!(content[2]["type"], "image");
        assert_eq!(content[2]["mimeType"], "image/png");
        assert!(
            content[2]["data"]
                .as_str()
                .unwrap()
                .starts_with("iVBORw0KGgo")
        );
    }

    #[test]
    fn diagram_without_image_keeps_the_same_text_and_structured_data() {
        let diagram = example_diagram();
        let full = ToolOutput::diagram(diagram.clone(), true).unwrap();
        let text_only = ToolOutput::diagram(diagram, false).unwrap();
        assert_eq!(text_only.structured, full.structured);
        assert_eq!(text_only.extra_content, full.extra_content[..1]);
    }

    #[test]
    fn process_text_supports_custom_context_and_optional_image() {
        let mut diagram = example_diagram();
        diagram.layout = DiagramLayout::Process {
            process: DiagramProcess {
                context: DiagramProcessContext {
                    id: "demo:world".into(),
                    name: "世界反应".into(),
                },
                inputs: vec![DiagramPort {
                    role: "fluid".into(),
                    name: "流体".into(),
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
                    role: "world_effect".into(),
                    name: "作用".into(),
                    amount: None,
                    contents: DiagramPortContents::Dynamic {
                        description: "改变目标方块".into(),
                    },
                }],
                conditions: vec![DiagramCondition {
                    id: "demo:daytime".into(),
                    description: "在白天触发".into(),
                }],
                duration_ticks: Some(20),
                experience: Some(0.5),
            },
        };
        let full = ToolOutput::diagram(diagram.clone(), true).unwrap();
        let text_only = ToolOutput::diagram(diagram, false).unwrap();
        assert_eq!(full.structured, text_only.structured);
        assert_eq!(text_only.extra_content, full.extra_content[..1]);
        assert_eq!(full.extra_content[1]["mimeType"], "image/png");
        let decoded: RecipeDiagram = serde_json::from_value(full.structured).unwrap();
        let DiagramLayout::Process { process } = decoded.layout else {
            panic!("expected process layout");
        };
        let input = &process.inputs[0];
        assert_eq!(input.name, "流体");
        assert!(matches!(
            &input.contents,
            DiagramPortContents::Resource { name: Some(name), .. } if name == "水"
        ));
        let text = text_only.extra_content[0]["text"].as_str().unwrap();
        for phrase in [
            "世界反应（demo:world）",
            "输入 流体 · 250 mB · 水（minecraft:water）",
            "条件 demo:daytime · 在白天触发",
            "处理时间 20 游戏刻",
            "配方声明经验 0.5",
            "输出 作用 · 改变目标方块",
            "来源版本 1.20.1",
        ] {
            assert!(text.contains(phrase), "{text}");
        }
        assert!(!text.contains("产出 熔炉"));
    }

    #[test]
    fn unavailable_diagram_only_adds_text() {
        let mut diagram = example_diagram();
        diagram.layout = DiagramLayout::Unavailable {
            reason: "该配方没有固定摆法".into(),
        };
        let output = ToolOutput::diagram(diagram, true).unwrap();
        assert_eq!(output.extra_content.len(), 1);
        assert!(
            output.extra_content[0]["text"]
                .as_str()
                .unwrap()
                .contains("该配方没有固定摆法")
        );
    }
}
