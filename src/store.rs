use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::{DiagramLayout, RecipeDiagram, locales, model::*, query, version_store};

const APP_ID: i64 = 0x4d43_524b;
const BASE_DATABASE_VERSION: i64 = 1;
const ARCHIVE_DATABASE_VERSION: i64 = 2;
const DATABASE_VERSION: i64 = 3;
const SCHEMA: &str = "
CREATE TABLE snapshots (
    id INTEGER PRIMARY KEY,
    edition TEXT NOT NULL,
    version TEXT NOT NULL,
    digest TEXT NOT NULL,
    UNIQUE (edition, version)
);
CREATE TABLE source_files (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id),
    path TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    bytes BLOB NOT NULL,
    PRIMARY KEY (snapshot_id, path)
);
CREATE TABLE recipes (
    snapshot_id INTEGER NOT NULL,
    id TEXT NOT NULL,
    path TEXT NOT NULL,
    feature TEXT,
    station TEXT NOT NULL,
    output TEXT,
    recipe_json TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, id),
    FOREIGN KEY (snapshot_id, path) REFERENCES source_files(snapshot_id, path)
);
CREATE INDEX recipes_filters ON recipes(snapshot_id, output, station);
CREATE TABLE ingredients (
    snapshot_id INTEGER NOT NULL,
    recipe_id TEXT NOT NULL,
    item TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, recipe_id, item),
    FOREIGN KEY (snapshot_id, recipe_id) REFERENCES recipes(snapshot_id, id)
);
CREATE INDEX ingredients_item ON ingredients(snapshot_id, item);
CREATE TABLE items (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id),
    id TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, id)
);
CREATE TABLE aliases (
    snapshot_id INTEGER NOT NULL,
    item TEXT NOT NULL,
    locale TEXT NOT NULL,
    name TEXT NOT NULL,
    normalized TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, item, locale, name),
    FOREIGN KEY (snapshot_id, item) REFERENCES items(snapshot_id, id)
);
CREATE INDEX aliases_normalized ON aliases(snapshot_id, normalized);
";

/// A local database handle. Open one handle per worker when sharing a file.
pub struct RecipeStore {
    connection: Connection,
    database_version: i64,
}

impl RecipeStore {
    /// Open a writable database, or initialize an empty database at this path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::with_flags(path.as_ref(), true)
    }

    /// Open an already initialized database in read-only mode.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        Self::with_flags(path.as_ref(), false)
    }

    fn with_flags(path: &Path, writable: bool) -> Result<Self> {
        let flags = if writable {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let mut connection = Connection::open_with_flags(path, flags)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if writable && (0..DATABASE_VERSION).contains(&version) {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
            let id: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
            if version == 0 {
                let tables: i64 = tx.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |r| r.get(0),
                )?;
                if id != 0 || tables != 0 {
                    return Err(Error::DatabaseSchema(version));
                }
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "application_id", APP_ID)?;
            } else if id != APP_ID {
                return Err(Error::DatabaseSchema(version));
            }
            if version < ARCHIVE_DATABASE_VERSION {
                tx.execute_batch(version_store::SCHEMA)?;
            }
            if version < DATABASE_VERSION {
                tx.execute_batch(locales::SCHEMA)?;
                tx.pragma_update(None, "user_version", DATABASE_VERSION)?;
            }
            tx.commit()?;
        }
        let version: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let id: i64 = connection.pragma_query_value(None, "application_id", |r| r.get(0))?;
        if id != APP_ID || !(BASE_DATABASE_VERSION..=DATABASE_VERSION).contains(&version) {
            return Err(Error::DatabaseSchema(version));
        }
        Ok(Self {
            connection,
            database_version: version,
        })
    }

    /// Verify and insert the complete Java 1.20.1 recipe snapshot.
    pub fn import_snapshot(&mut self, request: &ImportRequest) -> Result<ImportReport> {
        let data = crate::import::prepare(request)?;
        let mut report = ImportReport {
            version: GAME_VERSION.into(),
            digest: data.digest,
            recipes: data.recipes.len(),
            experimental_recipes: data.recipes.iter().filter(|r| r.feature.is_some()).count(),
            default_recipes: 0,
            source_files: data.files.len(),
            already_imported: false,
        };
        report.default_recipes = report.recipes - report.experimental_recipes;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<String> = tx
            .query_row(
                "SELECT digest FROM snapshots WHERE edition=?1 AND version=?2",
                params![EDITION, GAME_VERSION],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prior) = prior {
            if prior != report.digest {
                return Err(Error::InvalidData(format!(
                    "Java {GAME_VERSION} already has a different snapshot"
                )));
            }
            tx.commit()?;
            report.already_imported = true;
            return Ok(report);
        }
        tx.execute(
            "INSERT INTO snapshots(edition,version,digest) VALUES(?1,?2,?3)",
            params![EDITION, GAME_VERSION, report.digest],
        )?;
        let snapshot = tx.last_insert_rowid();
        {
            let mut file = tx.prepare("INSERT INTO source_files VALUES(?1,?2,?3,?4,?5)")?;
            for entry in data.files {
                file.execute(params![
                    snapshot,
                    entry.evidence.path,
                    entry.evidence.source_commit,
                    entry.evidence.sha256,
                    entry.bytes
                ])?;
            }
            let mut recipe_row = tx.prepare("INSERT INTO recipes VALUES(?1,?2,?3,?4,?5,?6,?7)")?;
            let mut component = tx.prepare("INSERT INTO ingredients VALUES(?1,?2,?3)")?;
            let mut items: BTreeSet<&str> = data.aliases.iter().map(|a| a.item.as_str()).collect();
            for recipe in &data.recipes {
                let output = match &recipe.result {
                    RecipeResult::Fixed { item, .. } => {
                        items.insert(item);
                        Some(item.as_str())
                    }
                    RecipeResult::CodeDefined => None,
                };
                recipe_row.execute(params![
                    snapshot,
                    recipe.id,
                    recipe.evidence.path,
                    recipe.feature,
                    recipe.station.as_str(),
                    output,
                    serde_json::to_string(recipe)?
                ])?;
                let ingredients: BTreeSet<_> = recipe
                    .ingredients
                    .iter()
                    .flat_map(|i| &i.alternatives)
                    .flat_map(|a| &a.items)
                    .collect();
                for ingredient in ingredients {
                    items.insert(ingredient);
                    component.execute(params![snapshot, recipe.id, ingredient])?;
                }
            }
            let mut item_row = tx.prepare("INSERT INTO items VALUES(?1,?2)")?;
            for id in items {
                item_row.execute(params![snapshot, id])?;
            }
            let mut alias = tx.prepare("INSERT OR IGNORE INTO aliases VALUES(?1,?2,?3,?4,?5)")?;
            for entry in data.aliases {
                alias.execute(params![
                    snapshot,
                    entry.item,
                    entry.locale,
                    entry.name,
                    query::normalize(&entry.name)
                ])?;
            }
        }
        tx.commit()?;
        Ok(report)
    }

    /// Verify and add a versioned archive to the imported 1.20.1 baseline.
    pub fn import_archive(&mut self, request: &ArchiveRequest) -> Result<ArchiveReport> {
        version_store::import_archive(&mut self.connection, request)
    }

    /// Verify and import Chinese names for the supplied recipe versions.
    pub fn import_locales(
        &mut self,
        request: &locales::LocaleImportRequest,
    ) -> Result<locales::LocaleImportReport> {
        let packs: Vec<String> = self
            .connection
            .prepare(
                "SELECT pack FROM archive_operations WHERE pack<>'' UNION
                 SELECT pack FROM archive_tags WHERE pack<>''",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut known_items = BTreeMap::new();
        for version in self.versions()? {
            let mut scope = Scope::new(version.version);
            let mut items = self.dataset(&scope)?.items(&scope)?.into_owned();
            if scope.version == GAME_VERSION {
                scope.bundle = true;
                items.extend(self.dataset(&scope)?.items(&scope)?.into_owned());
            } else {
                for pack in &packs {
                    scope.packs = vec![pack.clone()];
                    items.extend(self.dataset(&scope)?.items(&scope)?.into_owned());
                }
                if packs.len() > 1 {
                    scope.packs = packs.clone();
                    items.extend(self.dataset(&scope)?.items(&scope)?.into_owned());
                }
            }
            known_items.insert(scope.version, items);
        }
        locales::import(&mut self.connection, request, &known_items)
    }

    /// List imported versions and their direct predecessors in the archive.
    pub fn versions(&self) -> Result<Vec<VersionInfo>> {
        if self.database_version >= ARCHIVE_DATABASE_VERSION {
            let mut statement = self
                .connection
                .prepare_cached("SELECT version,parent,commit_id FROM archive_versions")?;
            let mut versions = statement
                .query_map([], |row| {
                    Ok(VersionInfo {
                        version: row.get(0)?,
                        parent: row.get(1)?,
                        source_commit: row.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if !versions.is_empty() {
                versions.sort_by_cached_key(|item| {
                    item.version
                        .split('.')
                        .map(str::parse::<u32>)
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .unwrap_or_default()
                });
                return Ok(versions);
            }
        }
        let baseline = self
            .connection
            .query_row(
                "SELECT f.commit_id FROM snapshots s JOIN source_files f ON f.snapshot_id=s.id
             WHERE s.edition=?1 AND s.version=?2 LIMIT 1",
                params![EDITION, GAME_VERSION],
                |row| {
                    Ok(VersionInfo {
                        version: GAME_VERSION.into(),
                        parent: None,
                        source_commit: row.get(0)?,
                    })
                },
            )
            .optional()?;
        Ok(baseline.into_iter().collect())
    }

    pub fn get_recipe(&self, request: &GetRequest) -> Result<Retrieval> {
        let data = self.dataset(&request.scope)?;
        let id = query::recipe_id(&request.id);
        let filters = MatchedFilters {
            id: Some(id),
            ..Default::default()
        };
        let recipes = data.select(&request.scope, &filters, None, None)?;
        Ok(Retrieval::new(
            &request.scope,
            filters,
            recipes,
            vec![],
            None,
        ))
    }

    /// Resolve one recipe in the requested scope and derive its read-only diagram.
    pub fn get_recipe_diagram(&self, request: &GetRequest) -> Result<Option<RecipeDiagram>> {
        self.get_recipe_diagram_with_layout(request, |_, _| Ok(None))
    }

    /// Supply a diagram layout for the effective recipe. Return None to use the built-in layout.
    pub fn get_recipe_diagram_with_layout(
        &self,
        request: &GetRequest,
        layout_for: impl FnOnce(&Scope, &Recipe) -> Result<Option<DiagramLayout>>,
    ) -> Result<Option<RecipeDiagram>> {
        let result = self.get_recipe(request)?;
        let Some(recipe) = result.recipes.into_iter().next() else {
            return Ok(None);
        };
        let layout = layout_for(&result.scope, &recipe)?;
        let version = result.scope.version.clone();
        let versioned = self.uses_versioned_names(&version)?;
        let diagram = RecipeDiagram::from_recipe(result.scope, recipe, layout, |item| {
            if versioned {
                locales::display_name(&self.connection, &version, item)
            } else {
                Ok(self
                    .connection
                    .prepare_cached(
                        "SELECT a.name FROM aliases a JOIN snapshots s ON s.id=a.snapshot_id
                     WHERE s.edition=?1 AND s.version=?2 AND a.item=?3 AND a.locale='zh_cn'
                     ORDER BY a.name LIMIT 1",
                    )?
                    .query_row(params![EDITION, GAME_VERSION, item], |row| row.get(0))
                    .optional()?)
            }
        })?;
        Ok(Some(diagram))
    }

    /// Find all recipes matching the structured filters. An output filter
    /// only selects recipes with a fixed declared output.
    pub fn find_recipes(&self, request: &FindRequest) -> Result<Retrieval> {
        let data = self.dataset(&request.scope)?;
        let (output, out_candidate, ingredient, in_candidate) = if request.output.is_none()
            && request.ingredient.is_none()
        {
            (None, None, None, None)
        } else {
            let items = data.items(&request.scope)?;
            let names = self.names(data.baseline(), &items, &request.scope.version)?;
            let (output, out_candidate) = resolve_item(request.output.as_deref(), &items, &names);
            let (ingredient, in_candidate) =
                resolve_item(request.ingredient.as_deref(), &items, &names);
            (output, out_candidate, ingredient, in_candidate)
        };
        let filters = MatchedFilters {
            output,
            ingredient,
            station: request.station,
            ..Default::default()
        };
        let candidates: Vec<_> = [out_candidate, in_candidate]
            .into_iter()
            .flatten()
            .collect();
        let recipes = if !candidates.is_empty()
            || (request.output.is_some() && filters.output.is_none())
            || (request.ingredient.is_some() && filters.ingredient.is_none())
        {
            vec![]
        } else {
            data.select(&request.scope, &filters, None, None)?
        };
        Ok(Retrieval::new(
            &request.scope,
            filters,
            recipes,
            candidates,
            None,
        ))
    }

    /// Retrieve version-scoped evidence for a short natural language query.
    pub fn search(&self, request: &SearchRequest) -> Result<Retrieval> {
        Ok(self.rule_search(request)?.0)
    }

    // The tool layer uses the second value to preserve authoritative rules.
    pub(crate) fn rule_search(&self, request: &SearchRequest) -> Result<(Retrieval, bool)> {
        let text = query::normalize(&request.text);
        if text.is_empty() || text.len() > 2048 || !(1..=50).contains(&request.top_k) {
            return Err(Error::InvalidData(
                "search requires 1–2048 text bytes and top_k in 1..=50".into(),
            ));
        }
        let data = self.dataset(&request.scope)?;
        let explicit = MatchedFilters {
            id: Some(query::recipe_id(&text)),
            text: Some(request.text.clone()),
            ..Default::default()
        };
        let direct = data.select(&request.scope, &explicit, None, None)?;
        // A complete namespaced recipe ID disambiguates the declared recipe.
        if query::is_id(&text)
            && !direct.is_empty()
            && (text.contains(':')
                || !direct.iter().any(
                    |r| matches!(&r.result, RecipeResult::Fixed { item, .. } if item == &r.id),
                ))
        {
            return Ok((
                Retrieval::new(
                    &request.scope,
                    explicit,
                    direct,
                    vec![],
                    Some(request.top_k),
                ),
                true,
            ));
        }
        let items = data.items(&request.scope)?;
        let names = self.names(data.baseline(), &items, &request.scope.version)?;
        let historical_names = if self.database_version >= DATABASE_VERSION {
            locales::all_names(&self.connection)?
        } else {
            BTreeSet::new()
        };
        let intent = query::interpret(
            &text,
            &request.text,
            &names,
            &data.ids(&request.scope)?,
            &historical_names,
        )?;
        let authoritative = !intent.candidates.is_empty()
            || intent.blocked_name
            || intent.filters.id.is_some()
            || intent.filters.output.is_some()
            || intent.filters.ingredient.is_some()
            || intent.filters.station.is_some()
            || intent.serializer.is_some()
            || names.contains_key(&text)
            || (query::is_id(&text) && text.contains(':'));
        let mut recipes = if intent.can_match && intent.candidates.is_empty() {
            data.select(
                &request.scope,
                &intent.filters,
                intent.serializer,
                intent.named_dynamic.as_deref(),
            )?
        } else {
            vec![]
        };
        if intent.lexical {
            query::rank(&text, &names, &mut recipes);
        }
        Ok((
            Retrieval::new(
                &request.scope,
                intent.filters,
                recipes,
                intent.candidates,
                Some(request.top_k),
            ),
            authoritative,
        ))
    }

    /// Return the original source bytes, using the evidence to verify identity.
    pub fn source_bytes(&self, evidence: &Evidence) -> Result<Vec<u8>> {
        let bytes = self
            .connection
            .query_row(
                "SELECT f.bytes FROM source_files f JOIN snapshots s ON s.id=f.snapshot_id
             WHERE s.edition=?1 AND s.version=?2 AND f.path=?3 AND f.commit_id=?4 AND f.sha256=?5",
                params![
                    evidence.edition,
                    evidence.version,
                    evidence.path,
                    evidence.source_commit,
                    evidence.sha256
                ],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(bytes) = bytes {
            return Ok(bytes);
        }
        if self.database_version >= ARCHIVE_DATABASE_VERSION {
            return version_store::source_bytes(&self.connection, evidence)?
                .ok_or(Error::UnknownEvidence);
        }
        Err(Error::UnknownEvidence)
    }

    fn dataset(&self, scope: &Scope) -> Result<Dataset<'_>> {
        if !scope.version.contains('.')
            || scope
                .version
                .split('.')
                .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(Error::InvalidData(
                "每次查询必须显式指定正式版本，例如 1.20.1".into(),
            ));
        }
        let baseline = self
            .connection
            .query_row(
                "SELECT id FROM snapshots WHERE edition=?1 AND version=?2",
                params![EDITION, GAME_VERSION],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::SnapshotMissing(GAME_VERSION.into()))?;
        if scope.version == GAME_VERSION {
            return Ok(Dataset::Baseline(self, baseline));
        }
        if self.database_version < ARCHIVE_DATABASE_VERSION {
            return Err(Error::SnapshotMissing(scope.version.clone()));
        }
        Ok(Dataset::Archived(
            version_store::ResolvedVersion::load(&self.connection, scope)?,
            baseline,
        ))
    }

    fn select(
        &self,
        snapshot: i64,
        scope: &Scope,
        filters: &MatchedFilters,
        serializer: Option<&str>,
        named_dynamic: Option<&str>,
    ) -> Result<Vec<Recipe>> {
        // Filter against the relational index before loading recipe documents.
        let mut statement = self.connection.prepare_cached(
            "
            SELECT r.recipe_json, f.bytes FROM recipes r
            JOIN source_files f ON f.snapshot_id=r.snapshot_id AND f.path=r.path
            WHERE r.snapshot_id=?1 AND (r.feature IS NULL OR (?2 AND r.feature=?3))
              AND (?4 IS NULL OR r.id=?4)
              AND (?5 IS NULL OR r.station=?5)
              AND (?6 IS NULL OR r.output=?6 OR (r.output IS NULL AND r.id=?7))
              AND (?8 IS NULL OR EXISTS (SELECT 1 FROM ingredients i
                   WHERE i.snapshot_id=r.snapshot_id AND i.recipe_id=r.id AND i.item=?8))
            ORDER BY r.id",
        )?;
        let rows = statement.query_map(
            params![
                snapshot,
                scope.active_packs().any(|pack| pack == BUNDLE_FEATURE),
                BUNDLE_FEATURE,
                filters.id,
                filters.station.map(Station::as_str),
                filters.output,
                named_dynamic,
                filters.ingredient
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )?;
        let mut recipes = Vec::new();
        for row in rows {
            let (document, raw) = row?;
            let mut recipe: Recipe = serde_json::from_str(&document)?;
            let definition: serde_json::Value = serde_json::from_slice(&raw)?;
            recipe.group = definition
                .get("group")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            recipe.definition = Some(definition);
            if serializer.is_none_or(|value| recipe.serializer == value) {
                recipes.push(recipe);
            }
        }
        Ok(recipes)
    }

    fn uses_versioned_names(&self, version: &str) -> Result<bool> {
        if self.database_version < DATABASE_VERSION {
            return Ok(false);
        }
        if version == GAME_VERSION {
            return locales::exists(&self.connection, version);
        }
        locales::catalog_exists(&self.connection)
    }

    fn scope_items(&self, snapshot: i64, scope: &Scope) -> Result<BTreeSet<String>> {
        let mut statement = self.connection.prepare_cached(
            "WITH effective AS (
                     SELECT id,output FROM recipes WHERE snapshot_id=?1
                     AND (feature IS NULL OR (?2 AND feature=?3))
                 )
                 SELECT output FROM effective WHERE output IS NOT NULL
                 UNION SELECT i.item FROM ingredients i JOIN effective e ON i.recipe_id=e.id
                       WHERE i.snapshot_id=?1
                 UNION SELECT e.id FROM effective e JOIN items i ON i.id=e.id AND i.snapshot_id=?1
                       WHERE e.output IS NULL",
        )?;
        Ok(statement
            .query_map(
                params![
                    snapshot,
                    scope.active_packs().any(|pack| pack == BUNDLE_FEATURE),
                    BUNDLE_FEATURE
                ],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn names(
        &self,
        baseline: i64,
        items: &BTreeSet<String>,
        version: &str,
    ) -> Result<query::Names> {
        let mut names = query::Names::new();
        for id in items {
            let path = id.strip_prefix("minecraft:").unwrap_or(id);
            for name in [id.clone(), path.to_owned(), path.replace('_', " ")] {
                names.entry(name).or_default().insert(id.clone());
            }
        }
        let versioned = self.uses_versioned_names(version)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT normalized,item FROM aliases WHERE snapshot_id=?1 AND (NOT ?2 OR locale<>'zh_cn')",
        )?;
        let baseline_names = statement.query_map(params![baseline, versioned], |r| {
            Ok((r.get(0)?, r.get::<_, String>(1)?))
        })?;
        for alias in baseline_names {
            let (name, item) = alias?;
            if items.contains(&item) {
                names.entry(name).or_default().insert(item);
            }
        }
        if versioned {
            for (name, item) in locales::names(&self.connection, version)? {
                if items.contains(&item) {
                    names.entry(name).or_default().insert(item);
                }
            }
        }
        for &(alias, item) in query::SEARCH_ALIASES {
            if items.contains(item) {
                names.entry(alias.into()).or_default().insert(item.into());
            }
        }
        Ok(names)
    }

    fn ids(&self, snapshot: i64, scope: &Scope) -> Result<BTreeSet<String>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM recipes WHERE snapshot_id=?1 AND (feature IS NULL OR (?2 AND feature=?3))")?;
        Ok(statement
            .query_map(
                params![
                    snapshot,
                    scope.active_packs().any(|pack| pack == BUNDLE_FEATURE),
                    BUNDLE_FEATURE
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?)
    }
}

fn resolve_item(
    value: Option<&str>,
    items: &BTreeSet<String>,
    names: &query::Names,
) -> (Option<String>, Option<Candidate>) {
    let Some(input) = value else {
        return (None, None);
    };
    let normalized = query::normalize(input);
    let id = query::recipe_id(&normalized);
    if items.contains(&id) {
        return (Some(id), None);
    }
    match names.get(&normalized) {
        None => (None, None),
        Some(ids) if ids.len() == 1 => (ids.iter().next().cloned(), None),
        Some(ids) => (
            None,
            Some(Candidate {
                query: input.into(),
                item_ids: ids.iter().cloned().collect(),
            }),
        ),
    }
}

enum Dataset<'a> {
    Baseline(&'a RecipeStore, i64),
    Archived(version_store::ResolvedVersion, i64),
}

impl Dataset<'_> {
    fn select(
        &self,
        scope: &Scope,
        filters: &MatchedFilters,
        serializer: Option<&str>,
        named_dynamic: Option<&str>,
    ) -> Result<Vec<Recipe>> {
        match self {
            Self::Baseline(store, snapshot) => {
                store.select(*snapshot, scope, filters, serializer, named_dynamic)
            }
            Self::Archived(data, _) => Ok(data.select(filters, serializer, named_dynamic)),
        }
    }

    fn baseline(&self) -> i64 {
        match self {
            Self::Baseline(_, snapshot) | Self::Archived(_, snapshot) => *snapshot,
        }
    }

    fn items(&self, scope: &Scope) -> Result<Cow<'_, BTreeSet<String>>> {
        match self {
            Self::Baseline(store, snapshot) => Ok(Cow::Owned(store.scope_items(*snapshot, scope)?)),
            Self::Archived(data, _) => Ok(Cow::Borrowed(data.items())),
        }
    }

    fn ids(&self, scope: &Scope) -> Result<BTreeSet<String>> {
        match self {
            Self::Baseline(store, snapshot) => store.ids(*snapshot, scope),
            Self::Archived(data, _) => Ok(data.ids()),
        }
    }
}
