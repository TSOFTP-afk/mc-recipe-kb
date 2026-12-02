use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::{EDITION, Error, GAME_VERSION, Result, query};

const LOCALE: &str = "zh_cn";
const LANGUAGE_PATH: &str = "assets/minecraft/lang/zh_cn.json";
const BASELINE_SHA1: &str = "047c10e1a6ec7f7bcbb4d5c23a7d21f3b6673780";

pub(crate) const SCHEMA: &str = "
CREATE TABLE locale_snapshots (
    edition TEXT NOT NULL,
    version TEXT NOT NULL,
    locale TEXT NOT NULL,
    source_commit TEXT NOT NULL,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (edition, version, locale)
) WITHOUT ROWID;
CREATE TABLE locale_aliases (
    edition TEXT NOT NULL,
    version TEXT NOT NULL,
    locale TEXT NOT NULL,
    item TEXT NOT NULL,
    translation_key TEXT NOT NULL,
    name TEXT NOT NULL,
    normalized TEXT NOT NULL,
    PRIMARY KEY (edition, version, locale, item, translation_key),
    FOREIGN KEY (edition, version, locale) REFERENCES locale_snapshots(edition, version, locale)
) WITHOUT ROWID;
CREATE INDEX locale_aliases_name ON locale_aliases(edition, locale, normalized);
";

/// Import pinned language sources from a manifest and its content-addressed objects directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocaleImportRequest {
    pub manifest: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocaleImportReport {
    pub locale: String,
    pub versions: Vec<LocaleVersionReport>,
    pub missing_versions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocaleVersionReport {
    pub version: String,
    pub total_items: usize,
    pub named_items: usize,
    pub missing_items: Vec<String>,
    pub already_imported: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    sources: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    version: String,
    locale: String,
    source_commit: String,
    path: String,
    sha256: String,
}

struct Alias {
    item: String,
    key: String,
    name: String,
    normalized: String,
}

struct PreparedVersion {
    source: Source,
    aliases: Vec<Alias>,
    report: LocaleVersionReport,
}

fn canonical_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn read_source(root: &Path, source: &Source) -> Result<BTreeMap<String, String>> {
    if source.locale != LOCALE
        || source.path != LANGUAGE_PATH
        || !canonical_hex(&source.source_commit, 40)
        || !canonical_hex(&source.sha256, 64)
    {
        return Err(Error::InvalidData(format!(
            "Java {} 的中文名称来源清单无效",
            source.version
        )));
    }
    let object = root.join("objects").join(format!("{}.json", source.sha256));
    let bytes = fs::read(&object).map_err(|error| {
        Error::InvalidData(format!(
            "无法读取 Java {} 的语言文件 {}（{error}）",
            source.version,
            object.display()
        ))
    })?;
    if format!("{:x}", Sha256::digest(&bytes)) != source.sha256
        || (source.version == GAME_VERSION
            && format!("{:x}", Sha1::digest(&bytes)) != BASELINE_SHA1)
    {
        return Err(Error::InvalidData(format!(
            "Java {} 的中文语言文件摘要不符",
            source.version
        )));
    }
    let translations: BTreeMap<String, String> =
        serde_json::from_slice(&bytes).map_err(|error| {
            Error::InvalidData(format!(
                "Java {} 的中文语言 JSON 无效（{error}）",
                source.version
            ))
        })?;
    if translations.is_empty() {
        return Err(Error::InvalidData(format!(
            "Java {} 的中文语言文件为空",
            source.version
        )));
    }
    Ok(translations)
}

fn prepare(
    request: &LocaleImportRequest,
    known_items: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<PreparedVersion>> {
    let manifest: Manifest = serde_json::from_slice(&fs::read(&request.manifest)?)?;
    if manifest.schema_version != 1 || manifest.sources.is_empty() {
        return Err(Error::InvalidData("无效的语言清单版本或空清单".into()));
    }
    let root = request.manifest.parent().unwrap_or(Path::new("."));
    let mut seen = BTreeSet::new();
    let mut versions = Vec::with_capacity(manifest.sources.len());
    for source in manifest.sources {
        let items = known_items
            .get(&source.version)
            .ok_or_else(|| Error::UnsupportedVersion(source.version.clone()))?;
        if !seen.insert(source.version.clone()) {
            return Err(Error::InvalidData(format!(
                "语言清单重复指定 Java {}",
                source.version
            )));
        }
        let translations = read_source(root, &source)?;
        let mut aliases = Vec::new();
        let mut missing_items = Vec::new();
        for item in items {
            let before = aliases.len();
            let suffix = item.replace([':', '/'], ".");
            for prefix in ["block", "item"] {
                let key = format!("{prefix}.{suffix}");
                if let Some(name) = translations
                    .get(&key)
                    .filter(|name| !name.trim().is_empty())
                {
                    aliases.push(Alias {
                        item: item.clone(),
                        key,
                        name: name.clone(),
                        normalized: query::normalize(name),
                    });
                }
            }
            if aliases.len() == before {
                missing_items.push(item.clone());
            }
        }
        versions.push(PreparedVersion {
            report: LocaleVersionReport {
                version: source.version.clone(),
                total_items: items.len(),
                named_items: items.len() - missing_items.len(),
                missing_items,
                already_imported: false,
            },
            aliases,
            source,
        });
    }
    Ok(versions)
}

pub(crate) fn import(
    connection: &mut Connection,
    request: &LocaleImportRequest,
    known_items: &BTreeMap<String, BTreeSet<String>>,
) -> Result<LocaleImportReport> {
    let prepared = prepare(request, known_items)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut reports = Vec::with_capacity(prepared.len());
    {
        let mut prior = tx.prepare_cached(
            "SELECT source_commit,path,sha256 FROM locale_snapshots
             WHERE edition=?1 AND version=?2 AND locale=?3",
        )?;
        let mut snapshot = tx.prepare_cached(
            "INSERT INTO locale_snapshots (edition,version,locale,source_commit,path,sha256)
             VALUES (?1,?2,?3,?4,?5,?6)",
        )?;
        let mut alias = tx.prepare_cached(
            "INSERT INTO locale_aliases (edition,version,locale,item,translation_key,name,normalized)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
        )?;
        for PreparedVersion {
            source,
            aliases,
            mut report,
        } in prepared
        {
            let prior_source: Option<(String, String, String)> = prior
                .query_row(params![EDITION, source.version, LOCALE], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .optional()?;
            if let Some((commit, path, sha256)) = prior_source {
                if commit != source.source_commit || path != source.path || sha256 != source.sha256
                {
                    return Err(Error::InvalidData(format!(
                        "Java {} 已经导入另一份中文语言快照",
                        source.version
                    )));
                }
                report.already_imported = true;
            } else {
                snapshot.execute(params![
                    EDITION,
                    source.version,
                    LOCALE,
                    source.source_commit,
                    source.path,
                    source.sha256
                ])?;
                for row in aliases {
                    alias.execute(params![
                        EDITION,
                        source.version,
                        LOCALE,
                        row.item,
                        row.key,
                        row.name,
                        row.normalized
                    ])?;
                }
            }
            reports.push(report);
        }
    }
    let imported_versions: BTreeSet<String> = {
        let mut statement = tx.prepare_cached(
            "SELECT version FROM locale_snapshots WHERE edition=?1 AND locale=?2",
        )?;
        statement
            .query_map(params![EDITION, LOCALE], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let missing_versions = known_items
        .keys()
        .filter(|version| !imported_versions.contains(*version))
        .cloned()
        .collect();
    tx.commit()?;
    Ok(LocaleImportReport {
        locale: LOCALE.into(),
        versions: reports,
        missing_versions,
    })
}

pub(crate) fn exists(connection: &Connection, version: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM locale_snapshots WHERE edition=?1 AND version=?2 AND locale=?3
         )",
        params![EDITION, version, LOCALE],
        |row| row.get(0),
    )?)
}

pub(crate) fn catalog_exists(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM locale_snapshots WHERE edition=?1 AND locale=?2)",
        params![EDITION, LOCALE],
        |row| row.get(0),
    )?)
}

pub(crate) fn names(connection: &Connection, version: &str) -> Result<Vec<(String, String)>> {
    let mut statement = connection.prepare_cached(
        "SELECT normalized,item FROM locale_aliases WHERE edition=?1 AND version=?2 AND locale=?3",
    )?;
    Ok(statement
        .query_map(params![EDITION, version, LOCALE], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn display_name(
    connection: &Connection,
    version: &str,
    item: &str,
) -> Result<Option<String>> {
    let mut statement = connection.prepare_cached(
        "SELECT name FROM locale_aliases WHERE edition=?1 AND version=?2 AND locale=?3 AND item=?4
         ORDER BY translation_key LIMIT 1",
    )?;
    Ok(statement
        .query_row(params![EDITION, version, LOCALE, item], |row| row.get(0))
        .optional()?)
}

pub(crate) fn all_names(connection: &Connection) -> Result<BTreeSet<String>> {
    let mut statement = connection.prepare_cached(
        "SELECT DISTINCT normalized FROM locale_aliases WHERE edition=?1 AND locale=?2",
    )?;
    Ok(statement
        .query_map(params![EDITION, LOCALE], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let tick = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "mc-locale-{}-{tick}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("objects")).unwrap();
            Self(root)
        }

        fn source(&self, version: &str, content: Value) -> Value {
            let bytes = serde_json::to_vec(&content).unwrap();
            let sha256 = format!("{:x}", Sha256::digest(&bytes));
            fs::write(self.0.join("objects").join(format!("{sha256}.json")), bytes).unwrap();
            json!({
                "version":version, "locale":LOCALE, "source_commit":"a".repeat(40),
                "path":LANGUAGE_PATH, "sha256":sha256,
            })
        }

        fn request(&self, sources: &[Value]) -> LocaleImportRequest {
            let manifest = self.0.join("manifest.json");
            fs::write(
                &manifest,
                serde_json::to_vec(&json!({"schema_version":1,"sources":sources})).unwrap(),
            )
            .unwrap();
            LocaleImportRequest { manifest }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open_memory() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
    }

    fn known_items() -> BTreeMap<String, BTreeSet<String>> {
        let clay = "minecraft:clay".to_string();
        BTreeMap::from([
            (
                "1.21".into(),
                BTreeSet::from([clay.clone(), "minecraft:missing".into()]),
            ),
            (
                "1.21.4".into(),
                BTreeSet::from([clay, "minecraft:pale_oak_planks".into()]),
            ),
        ])
    }

    #[test]
    fn indexes_versioned_names_and_reports_coverage_idempotently() {
        let fixture = Fixture::new();
        let mut connection = open_memory();
        let items = known_items();
        let previous = fixture.source(
            "1.21",
            json!({
                "block.minecraft.clay":"黏土块",
                "item.minecraft.clay":"黏土",
                "block.minecraft.pale_oak_planks":"苍白橡木木板",
            }),
        );
        let request = fixture.request(std::slice::from_ref(&previous));
        let first = import(&mut connection, &request, &items).unwrap();
        assert_eq!(first.missing_versions, ["1.21.4"]);
        assert_eq!(first.versions[0].total_items, 2);
        assert_eq!(first.versions[0].named_items, 1);
        assert_eq!(first.versions[0].missing_items, ["minecraft:missing"]);
        assert_eq!(
            display_name(&connection, "1.21", "minecraft:clay").unwrap(),
            Some("黏土块".into()),
        );
        assert_eq!(all_names(&connection).unwrap().len(), 2);
        assert!(import(&mut connection, &request, &items).unwrap().versions[0].already_imported);

        let next = fixture.source(
            "1.21.4",
            json!({"block.minecraft.clay":"黏土", "block.minecraft.pale_oak_planks":"苍白橡木木板"}),
        );
        let report = import(&mut connection, &fixture.request(&[previous, next]), &items).unwrap();
        assert!(report.missing_versions.is_empty());
        assert_eq!(report.versions[1].named_items, 2);
        assert_eq!(names(&connection, "1.21.4").unwrap().len(), 2);
        assert!(all_names(&connection).unwrap().contains("苍白橡木木板"));
        assert_eq!(
            display_name(&connection, "1.21.4", "minecraft:clay").unwrap(),
            Some("黏土".into()),
        );
    }

    #[test]
    fn rolls_back_when_a_snapshot_conflicts() {
        let fixture = Fixture::new();
        let mut connection = open_memory();
        let items = known_items();
        let original = fixture.source("1.21", json!({"block.minecraft.clay":"旧名称"}));
        import(&mut connection, &fixture.request(&[original]), &items).unwrap();
        let next = fixture.source("1.21.4", json!({"block.minecraft.clay":"新版名称"}));
        let conflict = fixture.source("1.21", json!({"block.minecraft.clay":"冲突名称"}));
        assert!(import(&mut connection, &fixture.request(&[next, conflict]), &items).is_err());
        assert!(!exists(&connection, "1.21.4").unwrap());
        assert_eq!(
            display_name(&connection, "1.21", "minecraft:clay").unwrap(),
            Some("旧名称".into()),
        );
    }

    #[test]
    fn rejects_corrupt_files_and_unpinned_baseline() {
        let fixture = Fixture::new();
        let mut connection = open_memory();
        let mut items = known_items();
        let corrupt = fixture.source("1.21", json!({"block.minecraft.clay":"黏土"}));
        let sha256 = corrupt["sha256"].as_str().unwrap();
        fs::write(
            fixture.0.join("objects").join(format!("{sha256}.json")),
            b"corrupt",
        )
        .unwrap();
        assert!(import(&mut connection, &fixture.request(&[corrupt]), &items).is_err());
        assert!(!exists(&connection, "1.21").unwrap());

        items.insert(
            GAME_VERSION.into(),
            BTreeSet::from(["minecraft:clay".into()]),
        );
        let baseline = fixture.source(GAME_VERSION, json!({"block.minecraft.clay":"未固定词条"}));
        assert!(import(&mut connection, &fixture.request(&[baseline]), &items).is_err());
        assert!(!exists(&connection, GAME_VERSION).unwrap());
    }
}
