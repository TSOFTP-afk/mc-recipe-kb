use std::{
    error::Error,
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Parser, Subcommand, ValueEnum};
use mc_recipe_kb::{
    ArchiveRequest, FindRequest, GAME_VERSION, GetRequest, ImportRequest, LocaleImportRequest,
    RecipeStore, Scope, SearchRequest, SemanticRuntime, Station, ToolService, split_version_prefix,
};
use serde::Serialize;

mod http_api;
mod mcp;

#[derive(Parser)]
#[command(name = "mc-recipe-kb", about = "Minecraft Java 配方知识库")]
struct Cli {
    /// SQLite 数据库路径
    #[arg(
        long,
        global = true,
        default_value = "var/recipes.sqlite3",
        value_name = "PATH"
    )]
    db: PathBuf,

    /// 查询的游戏版本，例如 1.20.2
    #[arg(long, global = true, value_name = "VERSION")]
    version: Option<String>,

    /// 查询时启用的实验特性
    #[arg(long, global = true, value_enum)]
    feature: Option<Feature>,

    /// 查询时启用的内置数据包，可重复指定
    #[arg(long = "pack", global = true, value_name = "PACK_ID")]
    packs: Vec<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Feature {
    Bundle,
}

#[derive(Args)]
struct ToolOptions {
    /// 显式启用本地 4B 检索并指定索引清单
    #[arg(long, value_name = "JSON")]
    embedding_index: Option<PathBuf>,

    /// 本机 llama.cpp 向量推理地址
    #[arg(long, default_value = "http://127.0.0.1:8276")]
    embedding_endpoint: String,

    /// 只提供规则检索
    #[arg(long, conflicts_with = "embedding_index")]
    rules_only: bool,
}

#[derive(Subcommand)]
enum Command {
    /// 校验原始数据并导入配方快照
    Import {
        #[arg(long, value_name = "DIR")]
        source: PathBuf,

        #[arg(long, value_name = "JAR")]
        client_jar: PathBuf,

        #[arg(long, value_name = "JSON")]
        zh_cn: PathBuf,
    },

    /// 将多版本增量档案导入已有的基线数据库
    ImportVersions {
        #[arg(long, value_name = "DIR")]
        archive: PathBuf,

        #[arg(long, value_name = "DIR")]
        source_git: PathBuf,
    },

    /// 校验并导入各版本的中文名称快照
    ImportLocales {
        #[arg(long, value_name = "JSON")]
        manifest: PathBuf,
    },

    /// 按配方 ID 查找记录
    Get {
        /// 配方 ID，可携带版本前缀，例如 1.20.2:minecraft:bamboo_fence
        #[arg(long)]
        id: String,
    },

    /// 按产物、材料和工作站精确筛选
    Find {
        #[arg(long)]
        output: Option<String>,

        #[arg(long)]
        ingredient: Option<String>,

        #[arg(long)]
        station: Option<Station>,
    },

    /// 用中英文文本查询配方
    Search {
        /// 查询文本，可携带版本前缀，例如 1.20.2: 竹栅栏
        #[arg(long)]
        text: String,

        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u8).range(1..=50))]
        top_k: u8,
    },

    /// 启动本机版本化 HTTP 查询 API
    Serve {
        #[arg(long, default_value = "127.0.0.1:8780")]
        listen: SocketAddr,

        #[command(flatten)]
        tools: ToolOptions,
    },

    /// 通过标准输入输出提供 MCP 工具
    Mcp {
        #[command(flatten)]
        tools: ToolOptions,
    },
}

fn write_json(value: &impl Serialize) -> std::result::Result<(), Box<dyn Error>> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

fn query_version(
    flag: Option<&str>,
    prefix: Option<&str>,
) -> std::result::Result<String, Box<dyn Error>> {
    if let (Some(flag), Some(prefix)) = (flag, prefix)
        && flag != prefix
    {
        return Err(format!("查询版本前缀 {prefix} 与 --version {flag} 冲突").into());
    }
    flag.or(prefix)
        .filter(|version| !version.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "请为查询指定版本，例如 --version 1.20.2".into())
}

fn run(cli: Cli) -> std::result::Result<(), Box<dyn Error>> {
    let Cli {
        db,
        version,
        feature,
        packs,
        command,
    } = cli;
    if matches!(&command, Command::Serve { .. } | Command::Mcp { .. })
        && (version.is_some() || feature.is_some() || !packs.is_empty())
    {
        return Err("服务启动时无需指定版本或数据包，每个工具请求单独指定".into());
    }
    let scope = |prefix: Option<&str>| -> std::result::Result<Scope, Box<dyn Error>> {
        Ok(Scope {
            version: query_version(version.as_deref(), prefix)?,
            bundle: matches!(feature, Some(Feature::Bundle)),
            packs,
        })
    };

    match command {
        Command::Import {
            source,
            client_jar,
            zh_cn,
        } => {
            if let Some(version) = version
                .as_deref()
                .filter(|version| *version != GAME_VERSION)
            {
                return Err(format!("基线导入器支持 Java {GAME_VERSION}，收到 {version}").into());
            }
            if let Some(parent) = db.parent().filter(|path| !path.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            let mut store = RecipeStore::open(&db)?;
            let report = store.import_snapshot(&ImportRequest {
                source,
                client_jar,
                zh_cn,
            })?;
            write_json(&report)
        }
        Command::ImportVersions {
            archive,
            source_git,
        } => {
            if version.is_some() {
                return Err("import-versions 按归档导入版本链，请省略 --version".into());
            }
            require_database(&db)?;
            let mut store = RecipeStore::open(&db)?;
            write_json(&store.import_archive(&ArchiveRequest {
                archive,
                source_git,
            })?)
        }
        Command::ImportLocales { manifest } => {
            if version.is_some() {
                return Err("import-locales 按清单导入各版本名称，请省略 --version".into());
            }
            require_database(&db)?;
            let mut store = RecipeStore::open(&db)?;
            write_json(&store.import_locales(&LocaleImportRequest { manifest })?)
        }
        Command::Get { id } => {
            let (prefix, id) = split_version_prefix(&id);
            let scope = scope(prefix)?;
            if id.trim().is_empty() {
                return Err("查询需要配方 ID".into());
            }
            let store = open_query_store(&db)?;
            write_json(&store.get_recipe(&GetRequest {
                scope,
                id: id.to_owned(),
            })?)
        }
        Command::Find {
            output,
            ingredient,
            station,
        } => {
            let scope = scope(None)?;
            let store = open_query_store(&db)?;
            write_json(&store.find_recipes(&FindRequest {
                scope,
                output,
                ingredient,
                station,
            })?)
        }
        Command::Search { text, top_k } => {
            let (prefix, text) = split_version_prefix(&text);
            let scope = scope(prefix)?;
            if text.trim().is_empty() {
                return Err("查询需要配方名称或描述".into());
            }
            let store = open_query_store(&db)?;
            write_json(&store.search(&SearchRequest {
                scope,
                text: text.to_owned(),
                top_k: usize::from(top_k),
            })?)
        }
        Command::Serve { listen, tools } => http_api::serve(listen, &tool_service(&db, tools)?),
        Command::Mcp { tools } => mcp::serve(&tool_service(&db, tools)?),
    }
}

fn tool_service(db: &Path, tools: ToolOptions) -> std::result::Result<ToolService, Box<dyn Error>> {
    require_database(db)?;
    let semantic = if tools.rules_only {
        None
    } else {
        tools
            .embedding_index
            .as_deref()
            .map(|index| SemanticRuntime::open(index, &tools.embedding_endpoint))
            .transpose()?
    };
    Ok(ToolService::open(db, semantic)?)
}

fn require_database(path: &Path) -> std::result::Result<(), Box<dyn Error>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!("找不到数据库 {}，请先导入配方", path.display()).into());
        }
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(format!("数据库路径 {} 需要指向文件", path.display()).into());
    }
    Ok(())
}

fn open_query_store(path: &Path) -> std::result::Result<RecipeStore, Box<dyn Error>> {
    require_database(path)?;
    Ok(RecipeStore::open_existing(path)?)
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_query_commands_require_a_version() {
        for arguments in [
            ["mc-recipe-kb", "get", "--id", "minecraft:bamboo_fence"],
            ["mc-recipe-kb", "find", "--output", "竹栅栏"],
            ["mc-recipe-kb", "search", "--text", "竹栅栏"],
        ] {
            let error = run(Cli::try_parse_from(arguments).unwrap()).unwrap_err();
            assert!(error.to_string().contains("指定版本"));
        }
    }

    #[test]
    fn inline_versions_preserve_namespaced_ids_and_reject_conflicts() {
        let id = "minecraft:bamboo_fence";
        assert_eq!(split_version_prefix(id), (None, id));
        assert_eq!(
            split_version_prefix("1.20.2:minecraft:bamboo_fence"),
            (Some("1.20.2"), id)
        );
        assert_eq!(
            split_version_prefix("1.20.2：竹栅栏"),
            (Some("1.20.2"), "竹栅栏")
        );
        assert!(query_version(Some("1.20.1"), Some("1.20.2")).is_err());
    }
}
