"""Fetch pinned mcmeta recipe sources and build a local version-delta archive."""

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory


PROJECT = Path(__file__).resolve().parents[1]
DEFAULT_PINS = PROJECT / "data/recipe-source-pins.json"
DEFAULT_OUTPUT = PROJECT / "var/sources/recipe-archive"
DEFAULT_GIT = PROJECT / "var/mcmeta-recipes/source.git"
UPSTREAM = "https://github.com/misode/mcmeta.git"
BASELINE = "1.20.1"
VERSION = re.compile(r"[0-9]+(?:\.[0-9]+)+")
OID = re.compile(r"[0-9a-f]{40}")
COMPONENT = r"[a-z0-9_.-]+"
RECIPE = rf"({COMPONENT})/recipes?/({COMPONENT}(?:/{COMPONENT})*)\.json"
DEFAULT_RECIPE = re.compile(rf"data/{RECIPE}")
PACK_RECIPE = re.compile(rf"data/({COMPONENT})/datapacks/({COMPONENT})/data/{RECIPE}")
OPERATIONS = ("added", "modified", "removed", "source_changes")
GIT_ENV = {**os.environ, "GIT_NO_REPLACE_OBJECTS": "1", "GIT_NO_LAZY_FETCH": "1"}


def sha256(value):
    return hashlib.sha256(value).hexdigest()


def canonical_json(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode(
        "utf-8"
    )


def recipe_key(path):
    if match := DEFAULT_RECIPE.fullmatch(path):
        namespace, name = match.groups()
        pack = ""
    elif match := PACK_RECIPE.fullmatch(path):
        owner, pack_name, namespace, name = match.groups()
        pack = f"{owner}:{pack_name}"
    else:
        return None
    if any(part in (".", "..") for part in path.split("/")):
        raise ValueError(f"Unsafe recipe path: {path}")
    return pack, f"{namespace}:{name}"


def read_pins(raw):
    data = json.loads(raw)
    if (
        data["schema_version"] != 1
        or data["baseline"] != BASELINE
        or data["upstream"] != UPSTREAM
    ):
        raise ValueError("Invalid recipe source catalog")
    versions = data["versions"]
    ids = [row["version"] for row in versions]
    if (
        BASELINE not in ids
        or len(ids) != len(set(ids))
        or not all(VERSION.fullmatch(version) for version in ids)
    ):
        raise ValueError("Invalid game versions in source catalog")
    pivot = ids.index(BASELINE)
    for index, row in enumerate(versions):
        version = row["version"]
        if row["tag"] != f"{version}-data" or not OID.fullmatch(row["commit"]):
            raise ValueError(f"Invalid source pin for Java {version}")
        manifest = None if index == pivot else f"versions/{version}/delta.json"
        parent = None if index == pivot else ids[index + (1 if index < pivot else -1)]
        if row["manifest"] != manifest or row["parent"] != parent:
            raise ValueError(f"Invalid version delta link for Java {version}")
    return versions


def git_command(git_dir, *args):
    return ["git", f"--git-dir={git_dir}", *args]


def output(git_dir, *args):
    return subprocess.check_output(git_command(git_dir, *args), env=GIT_ENV)


def ensure_git(git_dir, versions):
    if not git_dir.exists():
        git_dir.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "init", "--quiet", "--bare", str(git_dir)], check=True, env=GIT_ENV)
    if output(git_dir, "rev-parse", "--is-bare-repository").strip() != b"true":
        raise ValueError(f"Expected a bare Git cache at {git_dir}")

    def local_tags():
        raw = output(git_dir, "for-each-ref", "--format=%(refname) %(objectname)", "refs/tags")
        return dict(line.split(" ", 1) for line in raw.decode("utf-8").splitlines())

    expected = {f'refs/tags/{row["tag"]}': row["commit"] for row in versions}
    tags = local_tags()
    if any(ref in tags and tags[ref] != commit for ref, commit in expected.items()):
        raise ValueError(f"Cached tags differ from the source pins: {git_dir}")
    missing = [ref for ref in expected if ref not in tags]
    if missing:
        print(f"Fetching {len(missing)} pinned data tags from {UPSTREAM}", flush=True)
        subprocess.run(
            git_command(
                git_dir, "fetch", "--quiet", "--atomic", "--depth=1", "--no-tags", UPSTREAM,
                *(f"{ref}:{ref}" for ref in missing),
            ),
            check=True,
            env=GIT_ENV,
        )
        tags = local_tags()
        if any(tags.get(ref) != commit for ref, commit in expected.items()):
            raise ValueError("Upstream tags differ from the pinned commits")


@dataclass(frozen=True)
class Blob:
    raw: bytes
    checksum: str
    semantic: str


class BlobReader:
    def __init__(self, process):
        self.stdin = process.stdin
        self.stdout = process.stdout
        self.cache = {}

    def read(self, oid):
        if oid not in self.cache:
            self.stdin.write(f"{oid}\n".encode("ascii"))
            self.stdin.flush()
            header = self.stdout.readline().decode("ascii").split()
            if len(header) != 3 or header[:2] != [oid, "blob"]:
                raise ValueError(f"Missing Git blob {oid}")
            size = int(header[2])
            raw = self.stdout.read(size)
            if len(raw) != size or self.stdout.read(1) != b"\n":
                raise ValueError(f"Incomplete Git blob {oid}")
            value = json.loads(raw)
            if not isinstance(value, dict):
                raise ValueError(f"Recipe must be a JSON object: {oid}")
            self.cache[oid] = Blob(raw, sha256(raw), sha256(canonical_json(value)))
        return self.cache[oid]


@dataclass(frozen=True)
class Recipe:
    path: str
    oid: str
    blob: Blob


def read_snapshot(git_dir, version, blobs):
    tree = output(git_dir, "ls-tree", "-r", "-z", "--full-tree", version["commit"], "--", "data")
    recipes = {}
    for entry in tree.split(b"\0"):
        if not entry:
            continue
        metadata, name = entry.split(b"\t", 1)
        path = name.decode("utf-8")
        key = recipe_key(path)
        if key is None:
            continue
        mode, kind, oid = metadata.decode("ascii").split()
        if kind != "blob" or mode not in ("100644", "100755") or not OID.fullmatch(oid):
            raise ValueError(f"Invalid recipe entry: {version['version']}/{path}")
        if key in recipes:
            raise ValueError(f"Duplicate recipe in Java {version['version']}: {key}")
        recipes[key] = Recipe(path, oid, blobs.read(oid))

    keys = sorted(recipes)
    default = sum(not pack for pack, _ in keys)
    semantic = [[*key, recipes[key].blob.semantic] for key in keys]
    source = [[*key, recipes[key].path, recipes[key].blob.checksum] for key in keys]
    if (
        default != version["default_recipes"]
        or len(keys) - default != version["experimental_recipes"]
        or sha256(canonical_json(semantic)) != version["semantic_sha256"]
        or sha256(canonical_json(source)) != version["source_sha256"]
    ):
        raise ValueError(f"Recipe snapshot differs from the source catalog: {version['version']}")
    return recipes


def identity(key):
    pack, recipe_id = key
    return {"pack": pack or None, "id": recipe_id}


def evidence(key, recipe):
    return {
        **identity(key),
        "source_path": recipe.path,
        "git_blob": recipe.oid,
        "sha256": recipe.blob.checksum,
    }


def write_delta(root, version, current, prior):
    added = sorted(current.keys() - prior.keys())
    removed = sorted(prior.keys() - current.keys())
    common = sorted(current.keys() & prior.keys())
    modified = [key for key in common if current[key].blob.semantic != prior[key].blob.semantic]
    sources = [
        key for key in common if current[key].blob.semantic == prior[key].blob.semantic
        and (current[key].path, current[key].oid) != (prior[key].path, prior[key].oid)
    ]
    delta = {
        "version": version["version"],
        "parent": version["parent"],
        "added": [evidence(key, current[key]) for key in added],
        "modified": [evidence(key, current[key]) for key in modified],
        "removed": [identity(key) for key in removed],
        "source_changes": [evidence(key, current[key]) for key in sources],
    }
    if {field: len(delta[field]) for field in OPERATIONS} != version["delta_counts"]:
        raise ValueError(f"Delta counts differ from the source catalog: {version['version']}")
    manifest = root / version["manifest"]
    manifest.parent.mkdir(parents=True)
    for key in added + modified:
        recipe = current[key]
        path = manifest.parent / recipe.path
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as handle:
            handle.write(recipe.blob.raw)
    content = json.dumps(delta, ensure_ascii=False, indent=2) + "\n"
    manifest.write_bytes(content.encode("utf-8"))


def archive_filesystem_path(path):
    absolute = os.path.abspath(path)
    if os.name != "nt" or absolute.startswith("\\\\?\\"):
        return Path(absolute)
    if absolute.startswith("\\\\"):
        return Path("\\\\?\\UNC\\" + absolute[2:])
    return Path("\\\\?\\" + absolute)


def prepare(pins, git_dir, archive):
    # Deep datapack paths can exceed MAX_PATH in the staging directory.
    archive = archive_filesystem_path(archive)
    raw_pins = pins.read_bytes().replace(b"\r\n", b"\n")
    versions = read_pins(raw_pins)
    ensure_git(git_dir, versions)
    if archive.exists() or archive.is_symlink():
        if archive.is_symlink() or not archive.is_dir():
            raise FileExistsError(f"Archive output already exists: {archive}")
        catalog = archive / "versions.json"
        if not catalog.is_file() or catalog.read_bytes() != raw_pins:
            raise FileExistsError(f"Archive output has different source pins: {archive}")
        print(f"Using existing archive at {archive}", flush=True)
        return

    archive.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix=".recipe-archive-", dir=archive.parent) as stage:
        root = Path(stage) / "archive"
        root.mkdir()
        with subprocess.Popen(
            git_command(git_dir, "cat-file", "--batch"),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env=GIT_ENV,
        ) as process:
            blobs = BlobReader(process)
            try:
                snapshots = {
                    row["version"]: read_snapshot(git_dir, row, blobs) for row in versions
                }
            finally:
                process.stdin.close()
            if process.wait():
                raise RuntimeError("Git blob reader failed")
        for row in versions:
            if row["manifest"]:
                write_delta(root, row, snapshots[row["version"]], snapshots[row["parent"]])
        (root / "versions.json").write_bytes(raw_pins)
        root.rename(archive)
    print(f"Prepared {len(versions)} versions at {archive}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pins", type=Path, default=DEFAULT_PINS)
    parser.add_argument("--source-git", type=Path, default=DEFAULT_GIT)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    args = parser.parse_args()
    try:
        prepare(args.pins, args.source_git.absolute(), args.output.absolute())
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
