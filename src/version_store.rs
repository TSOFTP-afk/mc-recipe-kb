use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;

use crate::{archive, import, model::*, query};

pub(crate) const SCHEMA: &str = "
CREATE TABLE archive_state (
    id INTEGER PRIMARY KEY CHECK (id=1),
    digest TEXT NOT NULL
);
CREATE TABLE archive_versions (
    version TEXT PRIMARY KEY,
    parent TEXT REFERENCES archive_versions(version) DEFERRABLE INITIALLY DEFERRED,
    commit_id TEXT NOT NULL
);
CREATE TABLE archive_blobs (
    sha256 TEXT PRIMARY KEY,
    bytes BLOB NOT NULL
);
CREATE TABLE archive_operations (
    version TEXT NOT NULL REFERENCES archive_versions(version),
    pack TEXT NOT NULL,
    id TEXT NOT NULL,
    path TEXT,
    sha256 TEXT REFERENCES archive_blobs(sha256),
    CHECK ((path IS NULL) = (sha256 IS NULL)),
    PRIMARY KEY (version, pack, id)
);
CREATE INDEX archive_operation_path ON archive_operations(version, path, sha256);
CREATE TABLE archive_tags (
    version TEXT NOT NULL REFERENCES archive_versions(version),
    pack TEXT NOT NULL,
    id TEXT NOT NULL,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL REFERENCES archive_blobs(sha256),
    PRIMARY KEY (version, pack, id)
);
CREATE INDEX archive_tag_path ON archive_tags(version, path, sha256);
";

type Key = (String, String);

fn baseline_entries(connection: &Connection) -> Result<Vec<archive::Entry>> {
    let mut statement = connection.prepare(
        "SELECT r.feature,r.id,f.path,f.commit_id,f.sha256,f.bytes FROM snapshots s
         JOIN recipes r ON r.snapshot_id=s.id
         JOIN source_files f ON f.snapshot_id=s.id AND f.path=r.path
         WHERE s.edition=?1 AND s.version=?2",
    )?;
    let rows = statement
        .query_map(params![EDITION, GAME_VERSION], |row| {
            Ok(archive::Entry {
                pack: row.get(0)?,
                id: row.get(1)?,
                evidence: Evidence {
                    edition: EDITION.into(),
                    version: GAME_VERSION.into(),
                    path: row.get(2)?,
                    source_commit: row.get(3)?,
                    sha256: row.get(4)?,
                },
                raw: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.is_empty() {
        return Err(Error::SnapshotMissing(GAME_VERSION.into()));
    }
    Ok(rows)
}

pub(crate) fn import_archive(
    connection: &mut Connection,
    request: &ArchiveRequest,
) -> Result<ArchiveReport> {
    let prepared = archive::prepare(
        &request.archive,
        &request.source_git,
        &baseline_entries(connection)?,
    )?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous: Option<String> = transaction
        .query_row("SELECT digest FROM archive_state WHERE id=1", [], |row| {
            row.get(0)
        })
        .optional()?;
    let mut report = ArchiveReport {
        baseline: GAME_VERSION.into(),
        versions: prepared.versions.len(),
        operations: prepared
            .versions
            .iter()
            .map(|version| version.operations.len())
            .sum(),
        already_imported: previous.as_deref() == Some(prepared.digest.as_str()),
        digest: prepared.digest,
    };
    if report.already_imported {
        transaction.commit()?;
        return Ok(report);
    }

    let known = {
        let mut statement =
            transaction.prepare("SELECT version,parent,commit_id FROM archive_versions")?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?
    };
    for (id, (parent, commit)) in &known {
        if !prepared
            .versions
            .iter()
            .any(|v| v.version == *id && v.parent == *parent && v.commit == *commit)
        {
            return Err(Error::InvalidData(format!(
                "增量档案无法覆盖已登记版本 {id} 的固定提交或继承关系"
            )));
        }
    }
    if previous.is_some() && known.len() == prepared.versions.len() {
        return Err(Error::InvalidData(
            "同一版本集合对应了不同的增量档案摘要".into(),
        ));
    }

    {
        let mut version_row =
            transaction.prepare("INSERT INTO archive_versions VALUES(?1,?2,?3)")?;
        let mut blob = transaction.prepare("INSERT OR IGNORE INTO archive_blobs VALUES(?1,?2)")?;
        let mut operation_row =
            transaction.prepare("INSERT INTO archive_operations VALUES(?1,?2,?3,?4,?5)")?;
        let mut tag_row = transaction.prepare("INSERT INTO archive_tags VALUES(?1,?2,?3,?4,?5)")?;
        for version in prepared
            .versions
            .into_iter()
            .filter(|v| !known.contains_key(&v.version))
        {
            version_row.execute(params![version.version, version.parent, version.commit])?;
            for operation in version.operations {
                let (path, sha256) = if let Some(entry) = operation.entry {
                    blob.execute(params![entry.evidence.sha256, entry.raw])?;
                    (Some(entry.evidence.path), Some(entry.evidence.sha256))
                } else {
                    (None, None)
                };
                operation_row.execute(params![
                    version.version,
                    operation.pack.as_deref().unwrap_or(""),
                    operation.id,
                    path,
                    sha256
                ])?;
            }
            for entry in version.tags {
                blob.execute(params![entry.evidence.sha256, entry.raw])?;
                tag_row.execute(params![
                    version.version,
                    entry.pack.as_deref().unwrap_or(""),
                    entry.id,
                    entry.evidence.path,
                    entry.evidence.sha256
                ])?;
            }
        }
    }
    transaction.execute(
        "INSERT INTO archive_state VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET digest=excluded.digest",
        params![report.digest],
    )?;
    transaction.commit()?;
    report.already_imported = false;
    Ok(report)
}

pub(crate) fn source_bytes(
    connection: &Connection,
    evidence: &Evidence,
) -> Result<Option<Vec<u8>>> {
    if evidence.edition != EDITION {
        return Ok(None);
    }
    Ok(connection
        .query_row(
            "SELECT bytes FROM archive_blobs WHERE sha256=?3 AND EXISTS (
            SELECT 1 FROM archive_versions v WHERE v.version=?1 AND v.commit_id=?4
        ) AND (
            EXISTS (SELECT 1 FROM archive_operations WHERE version=?1 AND path=?2 AND sha256=?3)
            OR EXISTS (SELECT 1 FROM archive_tags WHERE version=?1 AND path=?2 AND sha256=?3)
        )",
            params![
                evidence.version,
                evidence.path,
                evidence.sha256,
                evidence.source_commit
            ],
            |row| row.get(0),
        )
        .optional()?)
}

/// Rebuild the selected recipe map by applying the path from the baseline to
/// the target. A removal only erases the identity in its own data pack.
fn resolve_recipes(connection: &Connection, scope: &Scope) -> Result<Vec<archive::Entry>> {
    let mut lineage = Vec::new();
    let mut cursor = scope.version.clone();
    let mut visited = BTreeSet::new();
    while cursor != GAME_VERSION {
        if !visited.insert(cursor.clone()) {
            return Err(Error::InvalidData(format!(
                "版本 {cursor} 的继承链形成循环"
            )));
        }
        let (parent, commit): (Option<String>, String) = connection
            .query_row(
                "SELECT parent,commit_id FROM archive_versions WHERE version=?1",
                [&cursor],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| Error::SnapshotMissing(cursor.clone()))?;
        lineage.push((cursor.clone(), commit));
        cursor = parent.ok_or_else(|| Error::InvalidData(format!("版本 {cursor} 缺少继承基线")))?;
    }

    let mut entries = BTreeMap::<Key, _>::new();
    for recipe in baseline_entries(connection)? {
        entries.insert(
            (recipe.pack.clone().unwrap_or_default(), recipe.id.clone()),
            recipe,
        );
    }
    let mut changes = connection.prepare_cached(
        "SELECT a.pack,a.id,a.path,a.sha256,b.bytes FROM archive_operations a
         LEFT JOIN archive_blobs b ON b.sha256=a.sha256 WHERE a.version=?1",
    )?;
    for (version, source_commit) in lineage.into_iter().rev() {
        let mut rows = changes.query([&version])?;
        while let Some(row) = rows.next()? {
            let key = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
            if let Some(path) = row.get::<_, Option<String>>(2)? {
                let updated = archive::Entry {
                    pack: (!key.0.is_empty()).then(|| key.0.clone()),
                    id: key.1.clone(),
                    evidence: Evidence {
                        edition: EDITION.into(),
                        version: version.clone(),
                        source_commit: source_commit.clone(),
                        path,
                        sha256: row.get(3)?,
                    },
                    raw: row.get(4)?,
                };
                entries.insert(key, updated);
            } else {
                entries.remove(&key);
            }
        }
    }

    // Built-in packs are opt-in and the last selected pack takes precedence.
    let priorities: BTreeMap<_, _> = std::iter::once("")
        .chain(scope.active_packs())
        .enumerate()
        .map(|(priority, pack)| (pack, priority))
        .collect();
    let mut effective = BTreeMap::<String, (usize, archive::Entry)>::new();
    for ((pack, id), entry) in entries {
        if let Some(&priority) = priorities.get(pack.as_str())
            && effective
                .get(&id)
                .is_none_or(|(current, _)| priority > *current)
        {
            effective.insert(id, (priority, entry));
        }
    }
    Ok(effective.into_values().map(|(_, entry)| entry).collect())
}

#[derive(Deserialize)]
struct TagDefinition {
    #[serde(default)]
    replace: bool,
    values: Vec<TagMember>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TagMember {
    Name(String),
    Entry { id: String },
}

impl TagMember {
    fn into_id(self) -> String {
        match self {
            Self::Name(id) | Self::Entry { id } => id,
        }
    }
}

type Expansion = (Vec<String>, Vec<Evidence>);

struct Tags {
    definitions: BTreeMap<String, Vec<(Vec<u8>, Evidence)>>,
    expanded: BTreeMap<String, Expansion>,
}

impl Tags {
    fn load(connection: &Connection, scope: &Scope) -> Result<Self> {
        let mut definitions = BTreeMap::<String, Vec<_>>::new();
        let mut statement = connection.prepare_cached(
            "SELECT t.id,t.path,t.sha256,v.commit_id,b.bytes FROM archive_tags t
             JOIN archive_versions v ON v.version=t.version JOIN archive_blobs b ON b.sha256=t.sha256
             WHERE t.version=?1 AND t.pack=?2",
        )?;
        let mut seen = BTreeSet::new();
        let packs: Vec<_> = std::iter::once("").chain(scope.active_packs()).collect();
        let mut packs: Vec<_> = packs
            .into_iter()
            .rev()
            .filter(|pack| seen.insert(*pack))
            .collect();
        packs.reverse();
        for pack in packs {
            let mut rows = statement.query(params![scope.version, pack])?;
            while let Some(row) = rows.next()? {
                definitions.entry(row.get(0)?).or_default().push((
                    row.get(4)?,
                    Evidence {
                        edition: EDITION.into(),
                        version: scope.version.clone(),
                        path: row.get(1)?,
                        sha256: row.get(2)?,
                        source_commit: row.get(3)?,
                    },
                ));
            }
        }
        Ok(Self {
            definitions,
            expanded: BTreeMap::new(),
        })
    }

    fn expand(&mut self, id: &str, active: &mut BTreeSet<String>) -> Result<Expansion> {
        if let Some(found) = self.expanded.get(id) {
            return Ok(found.clone());
        }
        if !active.insert(id.into()) {
            return Err(Error::InvalidData(format!("物品标签形成循环 #{id}")));
        }
        let mut values = Vec::new();
        let mut evidence = BTreeMap::new();
        for (raw, source) in self.definitions.get(id).into_iter().flatten() {
            let definition: TagDefinition = serde_json::from_slice(raw)?;
            if definition.replace {
                values.clear();
                evidence.clear();
            }
            values.extend(definition.values.into_iter().map(TagMember::into_id));
            evidence.insert(source.path.clone(), source.clone());
        }
        let mut items: BTreeSet<String> = BTreeSet::new();
        for value in values {
            if let Some(nested) = value.strip_prefix('#') {
                let (nested_items, nested_evidence) =
                    self.expand(&query::recipe_id(nested), active)?;
                items.extend(nested_items);
                evidence.extend(
                    nested_evidence
                        .into_iter()
                        .map(|source| (source.path.clone(), source)),
                );
            } else {
                items.insert(query::recipe_id(&value));
            }
        }
        active.remove(id);
        let result = (
            items.into_iter().collect(),
            evidence.into_values().collect(),
        );
        self.expanded.insert(id.into(), result.clone());
        Ok(result)
    }
}

pub(crate) struct ResolvedVersion {
    recipes: Vec<Recipe>,
    items: BTreeSet<String>,
}

impl ResolvedVersion {
    pub(crate) fn load(connection: &Connection, scope: &Scope) -> Result<Self> {
        let entries = resolve_recipes(connection, scope)?;
        let mut tags = Tags::load(connection, scope)?;
        let mut items = BTreeSet::new();
        let mut recipes = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut recipe = import::parse_version_recipe(
                &entry.id,
                entry.pack.as_deref(),
                &entry.raw,
                &entry.evidence,
                &mut |tag| tags.expand(tag, &mut BTreeSet::new()),
            )?;
            recipe.definition = Some(serde_json::from_slice(&entry.raw)?);
            if let RecipeResult::Fixed { item, .. } = &recipe.result {
                items.insert(item.clone());
            }
            items.extend(
                recipe
                    .ingredients
                    .iter()
                    .flat_map(|ingredient| &ingredient.alternatives)
                    .flat_map(|alternative| alternative.items.iter())
                    .cloned(),
            );
            recipes.push(recipe);
        }
        Ok(Self { recipes, items })
    }

    pub(crate) fn items(&self) -> &BTreeSet<String> {
        &self.items
    }

    pub(crate) fn ids(&self) -> BTreeSet<String> {
        self.recipes
            .iter()
            .map(|recipe| recipe.id.clone())
            .collect()
    }

    pub(crate) fn select(
        &self,
        filters: &MatchedFilters,
        serializer: Option<&str>,
        named_dynamic: Option<&str>,
    ) -> Vec<Recipe> {
        self.recipes
            .iter()
            .filter(|recipe| {
                filters.id.as_ref().is_none_or(|id| recipe.id == *id)
                    && filters
                        .station
                        .is_none_or(|station| recipe.station == station)
                    && serializer.is_none_or(|serializer| recipe.serializer == serializer)
                    && filters
                        .output
                        .as_ref()
                        .is_none_or(|output| match &recipe.result {
                            RecipeResult::Fixed { item, .. } => item == output,
                            RecipeResult::CodeDefined => named_dynamic == Some(recipe.id.as_str()),
                        })
                    && filters.ingredient.as_ref().is_none_or(|ingredient| {
                        recipe
                            .ingredients
                            .iter()
                            .flat_map(|ingredient| &ingredient.alternatives)
                            .any(|alternative| alternative.items.contains(ingredient))
                    })
            })
            .cloned()
            .collect()
    }
}
