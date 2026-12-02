# mc-recipe-kb · Minecraft Java 配方知识库

`mc-recipe-kb` 提供 Minecraft Java 配方的版本化查询、原始来源回查和可视化图例。Rust 库、CLI、本机 HTTP 和 MCP 共用同一套 SQLite 数据。完成首次导入后，规则检索和图例均可离线运行。

Versioned Minecraft Java recipes with Chinese and English search, source evidence, diagrams, and a local MCP server.

独立社区工具，未经 Mojang 或 Microsoft 批准，与两家公司无关联。 [Minecraft 使用指南](https://www.minecraft.net/en-us/usage-guidelines)

## 快速开始

需要 Git、Python 3.11 或更新版本、Rust stable 和本机 C 编译工具。Windows 可用 Visual Studio 2022 Build Tools 的开发人员终端，Linux 可用系统的 C 编译工具链。SQLite 随 Rust 项目构建。

```sh
git clone https://github.com/TSOFTP-afk/mc-recipe-kb.git
cd mc-recipe-kb
python tools/prepare_baseline.py
cargo run --locked --features cli -- import --source var/sources/baseline --client-jar var/sources/baseline/client.jar --zh-cn var/sources/baseline/zh_cn.json
cargo run --locked --features cli -- find --version 1.20.1 --output "切制铜台阶"
```

基线脚本校验原版 1.20.1 客户端和该版本的简体中文快照，再提取所需配方及标签。若已安装客户端，可传 `--client-jar PATH` 复用 JAR。示例查询命中三条切制铜台阶配方。数据库默认位于 `var/recipes.sqlite3`，可用全局参数 `--db` 指定其他位置。CLI 将成功结果以 JSON 写入标准输出。

## 导入多版本配方和简体中文名称

完成基线导入后，可在同一个数据库内补齐 Java 1.14 至 26.3 的 48 个正式版本及中文名称。

```sh
python tools/prepare_archive.py
cargo run --locked --features cli -- import-versions --archive var/sources/recipe-archive --source-git var/mcmeta-recipes/source.git
python tools/fetch_locales.py
cargo run --locked --features cli -- import-locales --manifest var/sources/locales/manifest.json
cargo run --locked --features cli -- search --version 1.21.4 --text "用苍白橡木木板做苍白橡木楼梯"
```

归档依据固定提交重建相邻版本的增量，较早版本从基线反向恢复，较新版本从基线正向恢复。中文名称使用另行固定的语言资产提交。导入报告列出每个版本的已命名物品和缺译 ID。游戏数据、数据库和下载缓存均在本地 `var/` 生成。 [配方来源清单](data/recipe-source-pins.json) · [中文来源清单](data/locale-source-pins.json) · [mcmeta 上游](https://github.com/misode/mcmeta#repository-structure)

## 命令行查询

每次查询须显式指定 Java 版本。`get` 和 `search` 也接受形如 `1.20.2:` 的前缀。前缀和 `--version` 同时提供时，两者须一致。

```sh
cargo run --locked --features cli -- get --id "1.20.2:minecraft:bamboo_fence"
cargo run --locked --features cli -- find --version 1.20.1 --output "切制铜台阶" --ingredient "切制铜" --station stonecutting
cargo run --locked --features cli -- search --text "1.21: 重锤怎么做"
cargo run --locked --features cli -- get --version 1.20.1 --id "minecraft:bundle" --feature bundle
```

- `get` 按完整配方 ID 取配方。`find` 按产物、材料及工作站精确筛选。条件可组合。
- `search` 接受中英文文本，`--top-k` 默认为 10，可取 1 至 50。材料标签和简体中文物品名按请求版本解析。完整名称仅在其他版本存在时，查询返回当前范围内无匹配。同一中文名对应多个有效 ID 时，结果返回候选。
- `--feature bundle` 启用收纳袋实验配方。`--pack` 可选择其他内置数据包并重复传参。同一 ID 由最后一个提供该配方的已启用数据包覆盖。

## 在 Codex 中查询

导入数据库后，可将同一个本机程序注册为 stdio MCP。下面以 PowerShell 为例。在 Linux 或 macOS 上使用程序和数据库的绝对路径，程序名为 `mc-recipe-kb`。 [Codex MCP 配置](https://developers.openai.com/codex/mcp/)

```powershell
cargo build --locked --release --features cli
$exe = (Resolve-Path ./target/release/mc-recipe-kb.exe).Path
$db = (Resolve-Path ./var/recipes.sqlite3).Path
codex mcp add minecraft_recipes -- "$exe" mcp --rules-only --db "$db"
```

可直接问「1.20.2 的竹栅栏怎么做？请附配方 ID 和来源。」Agent 可用 `recipe_versions` 确认已导入版本。其他 MCP 客户端可用同一程序及 `mcp --rules-only --db <绝对路径>` 参数配置 stdio。 [MCP stdio 规范](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#stdio)

## 本机 HTTP 与配方图例

```sh
cargo run --locked --features cli -- serve
```

服务默认监听 `127.0.0.1:8780`，可用 `--listen` 选择本机回环地址和端口。HTTP 和 MCP 共用以下只读工具。

| MCP 工具 | HTTP 路径 | 用途 |
| --- | --- | --- |
| `recipe_versions` | `GET /api/v1/versions` | 列出版本、直接继承关系和固定提交 |
| `recipe_get` | `GET /api/v1/recipes/{version}/{id}` | 回查目标版本的有效配方 |
| `recipe_find` | `POST /api/v1/recipes/{version}/find` | 按 `output`、`ingredient`、`station` 查询，支持 `limit` 和 `offset` |
| `recipe_search` | `POST /api/v1/recipes/{version}/search` | 用 `text` 搜索，支持 `top_k` 和 `mode` |
| `recipe_source` | `POST /api/v1/recipes/{version}/source` | 用 `id` 取得原始 JSON、路径、提交和 SHA-256 |
| `recipe_diagram` | `GET /api/v1/recipe-diagrams/{version}/{id}` | 查看九宫格或工作站流程以及材料、产物和来源 |

MCP 配方工具的参数需要 `version`。HTTP POST 接受 JSON，可用 `bundle` 和 `packs` 启用内置数据包。HTTP GET 支持 `bundle=true` 或重复的 `pack`。可在 `GET /api/v1/tools` 取得与 MCP 相同的工具定义。

有序合成返回九宫格。熔炉、高炉、烟熏炉、营火和切石机返回材料 → 工作站 → 产物流程。MCP 的 `include_image` 默认附带 PNG，设为 `false` 时提供文字和结构化结果。浏览器地址加 `?include_image=false` 可直接查看文字图例，`?format=json` 返回结构化数据。 [熔炉的合成图例](http://127.0.0.1:8780/api/v1/recipe-diagrams/1.20.1/minecraft:furnace) · [营火烤鳕鱼的流程](http://127.0.0.1:8780/api/v1/recipe-diagrams/1.20.1/minecraft:cooked_cod_from_campfire_cooking)

## Rust 接入

添加 `mc-recipe-kb` 的 Git 或本地路径依赖，通过 `RecipeStore::open_existing` 打开数据库。使用 `Scope::new("1.20.2")` 指定版本，再调用 `get_recipe`、`find_recipes`、`search` 或 `get_recipe_diagram`。可通过 `import_snapshot`、`import_archive` 和 `import_locales` 在 Rust 中复用导入流程。

`scope.version` 是查询的生效版本。`evidence.version` 是源配方所在版本。继承的配方保留对应的来源提交、原始路径和 SHA-256。`definition` 包含完整 JSON，也可使用 `RecipeStore::source_bytes` 取得原始字节。

`DiagramLayout::Process` 用 `context` 标识工作站、机器或世界环境，支持多路输入输出、计量单位、环境条件和动态产物说明。扩展可调用 `RecipeStore::get_recipe_diagram_with_layout` 提供自定义布局，或直接构建 `DiagramProcess` 并调用 `render_process_diagram_png`。模组及世界反应由各自的数据适配器提供。

## 验证

```sh
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
```

运行基线和归档准备脚本后，可用 `cargo test --locked --all-features -- --include-ignored` 一并验证真实游戏语料。测试默认读取脚本输出，也可用 `MC_RECIPE_TEST_SOURCE`、`MC_RECIPE_TEST_CLIENT_JAR`、`MC_RECIPE_TEST_ZH_CN`、`MC_RECIPE_TEST_ARCHIVE` 和 `MC_RECIPE_TEST_SOURCE_GIT` 指定其他路径。

## 许可与来源

本仓库的工具源码和文档采用 MIT 许可。Minecraft 游戏资源属于各自权利人。准备脚本从 Mojang 客户端与固定的 mcmeta 提交获取所需数据并在本地构建索引。 [MIT 许可](LICENSE) · [Minecraft 使用指南](https://www.minecraft.net/en-us/usage-guidelines)
