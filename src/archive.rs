use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use serde::Deserialize;
use serde_json::Value;
use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::{EDITION, Error, Evidence, GAME_VERSION, Result};

type Key = (Option<String>, String);
type RecipeState = BTreeMap<Key, Origin>;

pub(crate) struct Entry {
    pub pack: Option<String>,
    pub id: String,
    pub evidence: Evidence,
    pub raw: Vec<u8>,
}

pub(crate) struct Operation {
    pub pack: Option<String>,
    pub id: String,
    pub entry: Option<Entry>,
}

pub(crate) struct Version {
    pub version: String,
    pub parent: Option<String>,
    pub commit: String,
    pub operations: Vec<Operation>,
    pub tags: Vec<Entry>,
}

pub(crate) struct PreparedArchive {
    pub digest: String,
    pub versions: Vec<Version>,
}

#[derive(Deserialize)]
struct Catalog {
    schema_version: u32,
    baseline: String,
    versions: Vec<CatalogVersion>,
}

#[derive(Deserialize)]
struct CatalogVersion {
    version: String,
    parent: Option<String>,
    manifest: Option<String>,
    tag: String,
    commit: String,
    default_recipes: usize,
    experimental_recipes: usize,
    semantic_sha256: String,
    source_sha256: String,
    delta_counts: BTreeMap<String, usize>,
}

#[derive(Deserialize)]
struct Delta {
    version: String,
    parent: String,
    added: Vec<Change>,
    modified: Vec<Change>,
    removed: Vec<Identity>,
    source_changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Identity {
    pack: Option<String>,
    id: String,
}

impl Identity {
    fn key(self) -> Key {
        (self.pack, self.id)
    }
}

#[derive(Deserialize)]
struct Change {
    #[serde(flatten)]
    identity: Identity,
    source_path: String,
    git_blob: String,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BlobRef {
    path: String,
    oid: String,
}

#[derive(Clone)]
struct Origin {
    source: BlobRef,
    sha256: String,
    semantic: String,
}

#[derive(Default)]
struct Tree {
    recipes: BTreeMap<Key, BlobRef>,
    tags: BTreeMap<Key, BlobRef>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidData(message.into())
}

fn sha256(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn git_oid(raw: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", raw.len()));
    hasher.update(raw);
    format!("{:x}", hasher.finalize())
}

fn semantic_hash(raw: &[u8]) -> Result<String> {
    let mut value: Value = serde_json::from_slice(raw)?;
    if !value.is_object() {
        return Err(invalid("recipe JSON must be an object"));
    }
    value.sort_all_objects();
    Ok(sha256(&serde_json::to_vec(&value)?))
}

fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
        })
}

fn key_for_path(path: &str) -> Option<(bool, Key)> {
    let mut components = path.split('/');
    if components.next()? != "data" {
        return None;
    }
    let owner = components.next()?;
    let folder = components.next()?;
    let (pack, namespace, folder) = if folder == "datapacks" {
        let pack = components.next()?;
        if !valid_component(owner) || !valid_component(pack) || components.next()? != "data" {
            return None;
        }
        (
            Some(format!("{owner}:{pack}")),
            components.next()?,
            components.next()?,
        )
    } else {
        (None, owner, folder)
    };
    let tag = match folder {
        "recipes" | "recipe" => false,
        "tags" if matches!(components.next()?, "items" | "item") => true,
        _ => return None,
    };
    let name = components.collect::<Vec<_>>().join("/");
    let name = name.strip_suffix(".json")?;
    if !valid_component(namespace) || !name.split('/').all(valid_component) {
        return None;
    }
    Some((tag, (pack, format!("{namespace}:{name}"))))
}

fn archive_file(root: &Path, relative: &str) -> Result<Vec<u8>> {
    // Callers also validate the relative path against the manifest identity.
    let path = root.join(relative);
    if !fs::symlink_metadata(&path)?.is_file() || !path.canonicalize()?.starts_with(root) {
        return Err(invalid(format!("invalid archive path {}", path.display())));
    }
    Ok(fs::read(path)?)
}

fn git(git_dir: &Path) -> Command {
    let mut path = OsString::from("--git-dir=");
    path.push(git_dir);
    let mut command = Command::new("git");
    command
        .arg(path)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

fn git_output(git_dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git(git_dir).args(args).output()?;
    if !output.status.success() {
        return Err(invalid(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn pinned_tags(git_dir: &Path) -> Result<BTreeMap<String, String>> {
    let raw = git_output(
        git_dir,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname:strip=2)",
            "refs/tags",
        ],
    )?;
    let tags = std::str::from_utf8(&raw).map_err(|_| invalid("invalid Git tag output"))?;
    tags.lines()
        .map(|line| {
            let (oid, tag) = line
                .split_once(' ')
                .ok_or_else(|| invalid("invalid Git tag line"))?;
            Ok((tag.to_owned(), oid.to_owned()))
        })
        .collect()
}

fn tree(git_dir: &Path, commit: &str) -> Result<Tree> {
    let raw = git_output(
        git_dir,
        &["ls-tree", "-r", "-z", "--full-tree", commit, "--", "data"],
    )?;
    let mut tree = Tree::default();
    for line in raw.split(|&byte| byte == 0).filter(|line| !line.is_empty()) {
        let text = std::str::from_utf8(line).map_err(|_| invalid("invalid UTF-8 in Git tree"))?;
        let (metadata, path) = text
            .split_once('\t')
            .ok_or_else(|| invalid("invalid Git tree line"))?;
        let Some((tag, key)) = key_for_path(path) else {
            continue;
        };
        let mut metadata = metadata.split_ascii_whitespace();
        if !matches!(metadata.next(), Some("100644" | "100755")) || metadata.next() != Some("blob")
        {
            return Err(invalid(format!("Git source is not a regular file: {path}")));
        }
        let oid = metadata
            .next()
            .filter(|oid| valid_hex(oid, 40))
            .ok_or_else(|| invalid(format!("invalid Git object for {path}")))?;
        let target = if tag {
            &mut tree.tags
        } else {
            &mut tree.recipes
        };
        if target
            .insert(
                key,
                BlobRef {
                    path: path.to_owned(),
                    oid: oid.to_owned(),
                },
            )
            .is_some()
        {
            return Err(invalid(format!("duplicate Git source identity: {path}")));
        }
    }
    Ok(tree)
}

struct GitBlobs {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    cache: HashMap<String, Vec<u8>>,
}

impl GitBlobs {
    fn open(git_dir: &Path) -> Result<Self> {
        let mut child = git(git_dir)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().expect("piped Git stdin");
        let output = BufReader::new(child.stdout.take().expect("piped Git stdout"));
        Ok(Self {
            child,
            input,
            output,
            cache: HashMap::new(),
        })
    }

    fn read(&mut self, oid: &str) -> Result<&[u8]> {
        if !self.cache.contains_key(oid) {
            writeln!(self.input, "{oid}")?;
            self.input.flush()?;
            let mut header = String::new();
            self.output.read_line(&mut header)?;
            let mut fields = header.split_ascii_whitespace();
            if fields.next() != Some(oid) || fields.next() != Some("blob") {
                return Err(invalid(format!("missing Git blob {oid}")));
            }
            let size: usize = fields
                .next()
                .and_then(|size| size.parse().ok())
                .ok_or_else(|| invalid(format!("invalid Git blob length for {oid}")))?;
            let mut raw = vec![0; size];
            self.output.read_exact(&mut raw)?;
            let mut end = [0];
            self.output.read_exact(&mut end)?;
            if end != *b"\n" || git_oid(&raw) != oid {
                return Err(invalid(format!("invalid Git blob bytes for {oid}")));
            }
            self.cache.insert(oid.to_owned(), raw);
        }
        Ok(&self.cache[oid])
    }
}

impl Drop for GitBlobs {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn validate_versions(catalog: &Catalog, git_dir: &Path) -> Result<usize> {
    if catalog.schema_version != 1 || catalog.baseline != GAME_VERSION {
        return Err(invalid("unsupported archive format or baseline version"));
    }
    let tags = pinned_tags(git_dir)?;
    let versions = &catalog.versions;
    let pivot = versions
        .iter()
        .position(|entry| entry.version == GAME_VERSION)
        .ok_or_else(|| invalid("missing archive baseline"))?;
    let mut last = Vec::new();
    for (index, entry) in versions.iter().enumerate() {
        let numeric: Vec<u32> = entry
            .version
            .split('.')
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| invalid(format!("invalid release {}", entry.version)))?;
        if numeric.len() < 2
            || numeric <= last
            || entry.tag != format!("{}-data", entry.version)
            || !valid_hex(&entry.commit, 40)
            || tags.get(&entry.tag) != Some(&entry.commit)
        {
            return Err(invalid(format!(
                "invalid or unpinned release {}",
                entry.version
            )));
        }
        last = numeric;
        if index == pivot {
            if entry.parent.is_some() || entry.manifest.is_some() || !entry.delta_counts.is_empty()
            {
                return Err(invalid("the archive baseline cannot have a delta"));
            }
        } else {
            let parent = &versions[if index < pivot { index + 1 } else { index - 1 }].version;
            let manifest = format!("versions/{}/delta.json", entry.version);
            if entry.parent.as_ref() != Some(parent) || entry.manifest.as_ref() != Some(&manifest) {
                return Err(invalid(format!(
                    "invalid inheritance edge for {}",
                    entry.version
                )));
            }
        }
    }
    Ok(pivot)
}

fn baseline_state(baseline: &[Entry], entry: &CatalogVersion) -> Result<RecipeState> {
    let mut state = BTreeMap::new();
    for recipe in baseline {
        let key = (recipe.pack.clone(), recipe.id.clone());
        let evidence = &recipe.evidence;
        let checksum = sha256(&recipe.raw);
        if key_for_path(&evidence.path) != Some((false, key.clone()))
            || evidence.edition != EDITION
            || evidence.version != entry.version
            || evidence.source_commit != entry.commit
            || evidence.sha256 != checksum
        {
            return Err(invalid(format!(
                "invalid baseline evidence for {}",
                recipe.id
            )));
        }
        let source = BlobRef {
            path: evidence.path.clone(),
            oid: git_oid(&recipe.raw),
        };
        if state
            .insert(
                key,
                Origin {
                    source,
                    sha256: checksum,
                    semantic: semantic_hash(&recipe.raw)?,
                },
            )
            .is_some()
        {
            return Err(invalid(format!("duplicate baseline recipe {}", recipe.id)));
        }
    }
    Ok(state)
}

fn validate_state(version: &CatalogVersion, state: &RecipeState, tree: &Tree) -> Result<()> {
    let default = state.keys().filter(|key| key.0.is_none()).count();
    if default == 0
        || default != version.default_recipes
        || state.len() - default != version.experimental_recipes
        || tree.recipes.len() != state.len()
    {
        return Err(invalid(format!(
            "{}: recipe count mismatch",
            version.version
        )));
    }
    let mut semantic = Vec::with_capacity(state.len());
    let mut source = Vec::with_capacity(state.len());
    for ((pack, id), origin) in state {
        if tree.recipes.get(&(pack.clone(), id.clone())) != Some(&origin.source) {
            return Err(invalid(format!(
                "{}: Git source mismatch for {id}",
                version.version
            )));
        }
        let pack = pack.as_deref().unwrap_or("");
        semantic.push([pack, id, &origin.semantic]);
        source.push([pack, id, &origin.source.path, &origin.sha256]);
    }
    if sha256(&serde_json::to_vec(&semantic)?) != version.semantic_sha256
        || sha256(&serde_json::to_vec(&source)?) != version.source_sha256
    {
        return Err(invalid(format!(
            "{}: archive fingerprint mismatch",
            version.version
        )));
    }
    Ok(())
}

fn source_entry(
    key: Key,
    version: &CatalogVersion,
    source: &BlobRef,
    checksum: String,
    raw: Vec<u8>,
) -> Entry {
    Entry {
        pack: key.0,
        id: key.1,
        evidence: Evidence {
            edition: EDITION.into(),
            version: version.version.clone(),
            source_commit: version.commit.clone(),
            path: source.path.clone(),
            sha256: checksum,
        },
        raw,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChangeKind {
    Add,
    Modify,
    Provenance,
}

fn read_delta(
    root: &Path,
    version: &CatalogVersion,
    state: &mut RecipeState,
    tree: &Tree,
    blobs: &mut GitBlobs,
) -> Result<Vec<Operation>> {
    let manifest = version.manifest.as_deref().expect("validated delta path");
    let delta: Delta = serde_json::from_slice(&archive_file(root, manifest)?)?;
    let lengths = [
        ("added", delta.added.len()),
        ("modified", delta.modified.len()),
        ("removed", delta.removed.len()),
        ("source_changes", delta.source_changes.len()),
    ];
    if delta.version != version.version
        || version.parent.as_deref() != Some(&delta.parent)
        || version.delta_counts.len() != lengths.len()
        || lengths
            .iter()
            .any(|(name, count)| version.delta_counts.get(*name) != Some(count))
    {
        return Err(invalid(format!(
            "{}: delta metadata mismatch",
            version.version
        )));
    }
    let delta_folder = Path::new(manifest).parent().expect("delta folder");
    let mut operations = Vec::new();
    let mut seen = BTreeSet::new();
    for (kind, changes) in [
        (ChangeKind::Add, delta.added),
        (ChangeKind::Modify, delta.modified),
        (ChangeKind::Provenance, delta.source_changes),
    ] {
        for change in changes {
            let key = change.identity.key();
            let source = BlobRef {
                path: change.source_path,
                oid: change.git_blob,
            };
            let prior = state.get(&key);
            let expects_prior = kind != ChangeKind::Add;
            if !seen.insert(key.clone())
                || prior.is_some() != expects_prior
                || tree.recipes.get(&key) != Some(&source)
            {
                return Err(invalid(format!(
                    "{}: invalid delta for {}",
                    version.version, key.1
                )));
            }
            let raw = if kind == ChangeKind::Provenance {
                blobs.read(&source.oid)?.to_vec()
            } else {
                let path = delta_folder.join(&source.path);
                archive_file(root, path.to_str().expect("UTF-8 archive paths"))?
            };
            let checksum = sha256(&raw);
            let semantic = semantic_hash(&raw)?;
            if checksum != change.sha256
                || git_oid(&raw) != source.oid
                || prior.is_some_and(|old| {
                    let same_definition = old.semantic == semantic;
                    (kind == ChangeKind::Provenance) != same_definition
                        || (same_definition && old.source == source)
                })
            {
                return Err(invalid(format!(
                    "{}: invalid content or checksum for {}",
                    version.version, key.1
                )));
            }
            let entry = source_entry(key.clone(), version, &source, checksum.clone(), raw);
            state.insert(
                key.clone(),
                Origin {
                    source,
                    sha256: checksum,
                    semantic,
                },
            );
            operations.push(Operation {
                pack: key.0,
                id: key.1,
                entry: Some(entry),
            });
        }
    }
    for removed in delta.removed {
        let key = removed.key();
        if !seen.insert(key.clone())
            || state.remove(&key).is_none()
            || tree.recipes.contains_key(&key)
        {
            return Err(invalid(format!(
                "{}: invalid removal for {}",
                version.version, key.1
            )));
        }
        operations.push(Operation {
            pack: key.0,
            id: key.1,
            entry: None,
        });
    }
    Ok(operations)
}

fn collect_version(
    root: &Path,
    git_dir: &Path,
    version: &CatalogVersion,
    state: &mut RecipeState,
    blobs: &mut GitBlobs,
) -> Result<Version> {
    let tree = tree(git_dir, &version.commit)?;
    let operations = if version.parent.is_some() {
        read_delta(root, version, state, &tree, blobs)?
    } else {
        Vec::new()
    };
    validate_state(version, state, &tree)?;
    let tags = tree
        .tags
        .into_iter()
        .map(|(key, source)| {
            let raw = blobs.read(&source.oid)?.to_vec();
            let parsed: Value = serde_json::from_slice(&raw)?;
            if !parsed.get("values").is_some_and(Value::is_array) {
                return Err(invalid(format!("invalid item tag {}", source.path)));
            }
            Ok(source_entry(key, version, &source, sha256(&raw), raw))
        })
        .collect::<Result<_>>()?;
    Ok(Version {
        version: version.version.clone(),
        parent: version.parent.clone(),
        commit: version.commit.clone(),
        operations,
        tags,
    })
}

/// Prepare the archive against the installed baseline and pinned local Git objects.
pub(crate) fn prepare(
    archive: &Path,
    git_dir: &Path,
    baseline: &[Entry],
) -> Result<PreparedArchive> {
    let root = archive.canonicalize()?;
    // Git for Windows does not accept the verbatim path returned by canonicalize.
    let git_dir = std::path::absolute(git_dir)?;
    let raw_catalog = archive_file(&root, "versions.json")?;
    let catalog: Catalog = serde_json::from_slice(&raw_catalog)?;
    let pivot = validate_versions(&catalog, &git_dir)?;
    let anchor = &catalog.versions[pivot];
    let mut state = baseline_state(baseline, anchor)?;
    let mut blobs = GitBlobs::open(&git_dir)?;
    let anchor = collect_version(&root, &git_dir, anchor, &mut state, &mut blobs)?;
    let mut earlier_state = state.clone();
    let mut versions = Vec::with_capacity(catalog.versions.len());
    for version in catalog.versions[..pivot].iter().rev() {
        versions.push(collect_version(
            &root,
            &git_dir,
            version,
            &mut earlier_state,
            &mut blobs,
        )?);
    }
    versions.reverse();
    versions.push(anchor);
    for version in &catalog.versions[pivot + 1..] {
        versions.push(collect_version(
            &root, &git_dir, version, &mut state, &mut blobs,
        )?);
    }
    Ok(PreparedArchive {
        digest: sha256(&raw_catalog),
        versions,
    })
}
