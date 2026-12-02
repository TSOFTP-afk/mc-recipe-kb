use std::{
    error::Error,
    io::{self, Read},
    net::{IpAddr, Ipv6Addr, SocketAddr},
};

use mc_recipe_kb::{ToolError, ToolService, tool_definitions};
use serde_json::{Map, Value, json};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

#[path = "diagram_html.rs"]
mod diagram_html;

const MAX_BODY_SIZE: usize = 16 * 1024;
const MAX_TARGET_SIZE: usize = 4 * 1024;

type Args = Map<String, Value>;
type HttpResponse = Response<io::Cursor<Vec<u8>>>;

struct HttpError {
    status: u16,
    code: &'static str,
    message: String,
    allow: Option<&'static str>,
}

impl HttpError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            allow: None,
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_request", message)
    }
}

struct Call {
    tool: &'static str,
    arguments: Args,
    version_from_path: Option<String>,
    format: Format,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Json,
    DiagramHtml,
}

pub(crate) fn serve(address: SocketAddr, service: &ToolService) -> Result<(), Box<dyn Error>> {
    if !address.ip().is_loopback() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "API 仅可监听本机回环地址").into());
    }
    let server = Server::http(address).map_err(io::Error::other)?;
    eprintln!("配方 HTTP API 监听 {}", server.server_addr());
    for mut request in server.incoming_requests() {
        let response = match dispatch(&mut request, service) {
            Ok(response) => response,
            Err(error) => {
                let mut response = json_response(
                    error.status,
                    &json!({"error": {"code": error.code, "message": error.message}}),
                );
                if let Some(allow) = error.allow {
                    response.add_header(Header::from_bytes("Allow", allow).unwrap());
                }
                response
            }
        };
        if let Err(error) = request.respond(response) {
            eprintln!("发送配方 HTTP API 响应失败 {error}");
        }
    }
    Ok(())
}

fn dispatch(request: &mut Request, service: &ToolService) -> Result<HttpResponse, HttpError> {
    let mut hosts = request
        .headers()
        .iter()
        .filter(|header| header.field.equiv("Host"));
    let host = hosts
        .next()
        .map(|header| header.value.as_str())
        .unwrap_or_default();
    if !loopback_host(host) || hosts.next().is_some() {
        return Err(HttpError::new(
            400,
            "invalid_host",
            "Host 必须指向本机回环地址",
        ));
    }

    let mut call = route(request.method(), request.url())?;
    if call.tool == "tool_definitions" {
        return Ok(json_response(200, &json!({"tools":tool_definitions()})));
    }
    if let Some(version) = call.version_from_path {
        call.arguments = read_json_body(request)?;
        apply_path_version(&mut call.arguments, version)?;
    }
    let arguments = Value::Object(call.arguments);
    if call.format == Format::DiagramHtml {
        let (diagram, include_image) = service
            .diagram_with_options(arguments)
            .map_err(tool_error)?;
        let response = response(
            200,
            "text/html; charset=utf-8",
            diagram_html::render(&diagram, include_image).into_bytes(),
        )
        .with_header(
            Header::from_bytes(
                "Content-Security-Policy",
                "default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
            )
            .unwrap(),
        );
        return Ok(response);
    }
    let value = service.call(call.tool, arguments).map_err(tool_error)?;
    Ok(json_response(200, &value))
}

fn tool_error(error: ToolError) -> HttpError {
    let status = match error.code {
        "unknown_version" | "recipe_not_found" | "source_not_found" => 404,
        "semantic_unavailable" => 503,
        "internal_error" => 500,
        _ => 400,
    };
    HttpError::new(status, error.code, error.message)
}

fn route(method: &Method, target: &str) -> Result<Call, HttpError> {
    if target.len() > MAX_TARGET_SIZE {
        return Err(HttpError::new(414, "uri_too_long", "请求路径过长"));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if let Some(tool) = match path {
        "/api/v1/versions" => Some("recipe_versions"),
        "/api/v1/tools" => Some("tool_definitions"),
        _ => None,
    } {
        if method != &Method::Get {
            return Err(method_error("GET"));
        }
        if !query.is_empty() {
            return Err(HttpError::invalid("目录端点不接受查询参数"));
        }
        return Ok(Call {
            tool,
            arguments: Args::new(),
            version_from_path: None,
            format: Format::Json,
        });
    }

    if let Some(path) = path.strip_prefix("/api/v1/recipe-diagrams/") {
        if method != &Method::Get {
            return Err(method_error("GET"));
        }
        let (version, id) = path.split_once('/').unwrap_or(("", path));
        if !valid_version(version) {
            return Err(HttpError::new(
                400,
                "version_required",
                "请求路径必须携带 Java 正式版，例如 1.20.2",
            ));
        }
        let (mut arguments, format) = get_options(query, Format::DiagramHtml)?;
        arguments.insert("version".into(), json!(version));
        arguments.insert("id".into(), json!(decode_path_value(id)?));
        return Ok(Call {
            tool: "recipe_diagram",
            arguments,
            version_from_path: None,
            format,
        });
    }

    let path = path
        .strip_prefix("/api/v1/recipes/")
        .ok_or_else(not_found)?;
    let (version, action) = path
        .split_once('/')
        .ok_or_else(|| HttpError::invalid("请求路径需要游戏版本和配方 ID 或查询操作"))?;
    if !valid_version(version) {
        return Err(HttpError::invalid(
            "请求路径必须携带 Java 正式版，例如 1.20.2",
        ));
    }

    let tool = match action {
        "find" => Some("recipe_find"),
        "search" => Some("recipe_search"),
        "source" => Some("recipe_source"),
        "" => return Err(HttpError::invalid("请求路径需要配方 ID 或查询操作")),
        _ => None,
    };
    if let Some(tool) = tool {
        if method != &Method::Post {
            return Err(method_error("POST"));
        }
        if !query.is_empty() {
            return Err(HttpError::invalid("请在 JSON 请求体中提供查询参数"));
        }
        return Ok(Call {
            tool,
            arguments: Args::new(),
            version_from_path: Some(version.into()),
            format: Format::Json,
        });
    }

    if method != &Method::Get {
        return Err(method_error("GET"));
    }
    let id = decode_path_value(action)?;
    let (mut arguments, format) = get_options(query, Format::Json)?;
    arguments.insert("version".into(), json!(version));
    arguments.insert("id".into(), json!(id));
    Ok(Call {
        tool: "recipe_get",
        arguments,
        version_from_path: None,
        format,
    })
}

fn valid_version(version: &str) -> bool {
    version.contains('.')
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn loopback_host(host: &str) -> bool {
    if host.starts_with('[') {
        return host
            .parse::<SocketAddr>()
            .is_ok_and(|address| address.ip().is_loopback())
            || host
                .strip_prefix('[')
                .and_then(|host| host.strip_suffix(']'))
                .and_then(|host| host.parse::<Ipv6Addr>().ok())
                .is_some_and(|ip| ip.is_loopback());
    }

    let name = match host.split_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        Some(_) => return false,
        None => host,
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn method_error(allow: &'static str) -> HttpError {
    HttpError {
        allow: Some(allow),
        ..HttpError::new(405, "method_not_allowed", "该端点不接受此 HTTP 方法")
    }
}

fn not_found() -> HttpError {
    HttpError::new(404, "not_found", "找不到该 API 端点")
}

fn decode_path_value(value: &str) -> Result<String, HttpError> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let hi = bytes.next().and_then(hex);
            let lo = bytes.next().and_then(hex);
            match (hi, lo) {
                (Some(hi), Some(lo)) => (hi << 4) | lo,
                _ => return Err(HttpError::invalid("URL 百分号编码无效")),
            }
        } else {
            byte
        };
        if byte.is_ascii_control() {
            return Err(HttpError::invalid("URL 参数含控制字符"));
        }
        decoded.push(byte);
    }
    String::from_utf8(decoded).map_err(|_| HttpError::invalid("URL 参数必须是 UTF-8"))
}

fn get_options(query: &str, default_format: Format) -> Result<(Args, Format), HttpError> {
    let mut arguments = Args::new();
    let mut packs = Vec::new();
    let mut format = None;
    for option in query.split('&').filter(|option| !option.is_empty()) {
        let (key, value) = option
            .split_once('=')
            .ok_or_else(|| HttpError::invalid("查询参数需要键和值"))?;
        let value = decode_path_value(value)?;
        match key {
            "pack" if !value.is_empty() => packs.push(value),
            "bundle" | "include_image"
                if (key == "bundle" || default_format == Format::DiagramHtml)
                    && !arguments.contains_key(key) =>
            {
                let enabled = match value.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(HttpError::invalid(format!("{key} 必须是 true 或 false"))),
                };
                arguments.insert(key.into(), json!(enabled));
            }
            "format" if default_format == Format::DiagramHtml && format.is_none() => {
                format = Some(match value.as_str() {
                    "html" => Format::DiagramHtml,
                    "json" => Format::Json,
                    _ => return Err(HttpError::invalid("format 必须是 html 或 json")),
                });
            }
            _ => return Err(HttpError::invalid("无效或重复的查询参数")),
        }
    }
    if !packs.is_empty() {
        arguments.insert("packs".into(), json!(packs));
    }
    Ok((arguments, format.unwrap_or(default_format)))
}

fn apply_path_version(arguments: &mut Args, version: String) -> Result<(), HttpError> {
    if arguments
        .get("version")
        .is_some_and(|body| body.as_str() != Some(&version))
    {
        return Err(HttpError::new(
            400,
            "version_conflict",
            "请求体版本与请求路径不一致",
        ));
    }
    arguments.insert("version".into(), json!(version));
    Ok(())
}

fn read_json_body(request: &mut Request) -> Result<Args, HttpError> {
    let mut content_types = request
        .headers()
        .iter()
        .filter(|header| header.field.equiv("Content-Type"));
    let json_content_type = content_types.next().is_some_and(|header| {
        header
            .value
            .as_str()
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    });
    if !json_content_type || content_types.next().is_some() {
        return Err(HttpError::new(
            415,
            "unsupported_media_type",
            "请求体必须使用 application/json",
        ));
    }

    fn body_too_large() -> HttpError {
        HttpError::new(413, "payload_too_large", "JSON 请求体超出 16 KiB 限制")
    }

    if request
        .body_length()
        .is_some_and(|length| length > MAX_BODY_SIZE)
    {
        return Err(body_too_large());
    }
    let mut bytes = Vec::new();
    request
        .as_reader()
        .take(MAX_BODY_SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HttpError::invalid("读取 JSON 请求体失败"))?;
    if bytes.len() > MAX_BODY_SIZE {
        return Err(body_too_large());
    }
    serde_json::from_slice(&bytes).map_err(|_| HttpError::invalid("请求体必须是合法 JSON 对象"))
}

fn json_response(status: u16, value: &Value) -> HttpResponse {
    response(
        status,
        "application/json; charset=utf-8",
        value.to_string().into_bytes(),
    )
}

fn response(status: u16, content_type: &str, body: Vec<u8>) -> HttpResponse {
    Response::from_data(body)
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes("Content-Type", content_type).unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
        .with_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_direct_tool_discovery_without_a_model_gateway() {
        let call = route(&Method::Get, "/api/v1/tools")
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(call.tool, "tool_definitions");
        let old_route = route(&Method::Post, "/api/v1/agent/1.20.2/ask");
        assert!(old_route.is_err_and(|error| error.status == 404));
    }

    #[test]
    fn only_returns_calls_with_explicit_versioned_recipe_paths() {
        let request = route(
            &Method::Get,
            "/api/v1/recipes/1.20.2/minecraft%3Acustom/test?bundle=true&pack=minecraft%3Abundle&pack=minecraft%3Atrial",
        );
        let call = request.unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(call.tool, "recipe_get");
        assert_eq!(call.arguments["version"], "1.20.2");
        assert_eq!(call.arguments["id"], "minecraft:custom/test");
        assert_eq!(call.arguments["bundle"], true);
        assert_eq!(
            call.arguments["packs"],
            json!(["minecraft:bundle", "minecraft:trial"])
        );
        assert!(route(&Method::Get, "/api/v1/recipes/minecraft:crafting_table").is_err());
        assert!(route(&Method::Post, "/api/v1/recipes/1.20.2/search?text=bamboo").is_err());
        assert!(route(&Method::Get, "/api/v1/recipes/1.20.2/minecraft%ZZbamboo").is_err());
    }

    #[test]
    fn rejects_body_version_conflicts() {
        let mut body = Args::from_iter([("version".into(), json!("1.20.1"))]);
        assert!(apply_path_version(&mut body, "1.20.2".into()).is_err());
        let mut body = Args::new();
        assert!(apply_path_version(&mut body, "1.20.2".into()).is_ok());
        assert_eq!(body["version"], "1.20.2");
    }

    #[test]
    fn diagrams_default_to_html_and_offer_the_same_versioned_json_tool() {
        let path = "/api/v1/recipe-diagrams/1.20.2/minecraft%3Acustom/test";
        let html = route(&Method::Get, path).unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(html.tool, "recipe_diagram");
        assert_eq!(html.format, Format::DiagramHtml);
        assert_eq!(html.arguments["version"], "1.20.2");
        assert_eq!(html.arguments["id"], "minecraft:custom/test");
        let json = route(
            &Method::Get,
            &format!("{path}?bundle=true&format=json&pack=minecraft%3Aa&pack=minecraft%3Ab"),
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(json.format, Format::Json);
        assert_eq!(json.arguments["bundle"], true);
        assert_eq!(
            json.arguments["packs"],
            json!(["minecraft:a", "minecraft:b"])
        );
        assert!(!json.arguments.contains_key("format"));
        assert!(route(&Method::Post, path).is_err_and(|error| error.status == 405));
        assert!(
            route(&Method::Get, "/api/v1/recipe-diagrams/minecraft:torch")
                .is_err_and(|error| error.code == "version_required")
        );
        assert!(route(&Method::Get, &format!("{path}?format=json&format=html")).is_err());
        assert!(route(&Method::Get, &format!("{path}?format=png")).is_err());
        assert!(route(&Method::Get, "/api/v1/recipes/1.20.2/torch?format=json").is_err());
    }

    #[test]
    fn only_diagram_requests_accept_the_optional_image_flag() {
        let path = "/api/v1/recipe-diagrams/1.20.1/minecraft:furnace";
        let default = route(&Method::Get, path).unwrap_or_else(|error| panic!("{}", error.message));
        assert!(!default.arguments.contains_key("include_image"));

        for (query, format, enabled) in [
            ("include_image=true", Format::DiagramHtml, true),
            ("include_image=false", Format::DiagramHtml, false),
            ("format=json&include_image=false", Format::Json, false),
        ] {
            let call = route(&Method::Get, &format!("{path}?{query}"))
                .unwrap_or_else(|error| panic!("{}", error.message));
            assert_eq!(call.format, format);
            assert_eq!(call.arguments["include_image"], enabled);
        }

        for query in ["include_image=1", "include_image=true&include_image=false"] {
            assert!(route(&Method::Get, &format!("{path}?{query}")).is_err());
        }
        assert!(
            route(
                &Method::Get,
                "/api/v1/recipes/1.20.1/minecraft:furnace?include_image=false",
            )
            .is_err()
        );
    }

    #[test]
    fn accepts_loopback_host_headers_only() {
        for host in [
            "localhost",
            "LOCALHOST:8080",
            "127.0.0.1:8080",
            "[::1]",
            "[::1]:8080",
        ] {
            assert!(loopback_host(host), "{host}");
        }
        for host in [
            "localhost.example",
            "1.1.1.1",
            "[::]",
            "localhost@127.0.0.1",
            "localhost:path",
        ] {
            assert!(!loopback_host(host), "{host}");
        }
    }
}
