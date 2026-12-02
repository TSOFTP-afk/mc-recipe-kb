"""Acquire version-pinned Simplified Chinese assets for the recipe catalog."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen


PROJECT = Path(__file__).resolve().parents[1]
DEFAULT_CATALOG = PROJECT / "data/recipe-source-pins.json"
DEFAULT_PINS = PROJECT / "data/locale-source-pins.json"
DEFAULT_OUTPUT = PROJECT / "var/sources/locales"
REPOSITORY = "https://github.com/misode/mcmeta.git"
RAW_BASE = "https://raw.githubusercontent.com/misode/mcmeta"
LOCALE = "zh_cn"
ASSET_PATH = f"assets/minecraft/lang/{LOCALE}.json"
BASELINE = "1.20.1"
BASELINE_SHA1 = "047c10e1a6ec7f7bcbb4d5c23a7d21f3b6673780"


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def catalog_versions(catalog_path):
    versions = [row["version"] for row in read_json(catalog_path)["versions"]]
    if not versions or len(set(versions)) != len(versions):
        raise ValueError("配方清单为空或含有重复版本")
    for version in versions:
        if not re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", version):
            raise ValueError(f"无效的正式版版本号 {version}")
    return versions


def existing_sources(manifest_path):
    if not manifest_path.exists():
        return {}
    manifest = read_json(manifest_path)
    if manifest["schema_version"] != 1:
        raise ValueError("语言来源清单版本不受支持")
    entries = {}
    for source in manifest["sources"]:
        version = source["version"]
        if (
            version in entries
            or source["locale"] != LOCALE
            or source["path"] != ASSET_PATH
            or not re.fullmatch(r"[0-9a-f]{40}", source["source_commit"])
            or not re.fullmatch(r"[0-9a-f]{64}", source["sha256"])
        ):
            raise ValueError(f"{version} 的已固定语言来源不合法")
        entries[version] = source
    return entries


def resolve_commits(versions):
    if not versions:
        return {}
    tags = {f"refs/tags/{version}-assets": version for version in versions}
    refs = [ref for tag in tags for ref in (tag, f"{tag}^{{}}")]
    result = subprocess.run(
        ["git", "ls-remote", "--tags", REPOSITORY, *refs],
        check=True,
        capture_output=True,
        text=True,
        timeout=90,
    )
    objects = {}
    for line in result.stdout.splitlines():
        object_id, ref = line.split()
        if not re.fullmatch(r"[0-9a-f]{40}", object_id):
            raise ValueError(f"标签 {ref} 返回了无效的 Git 对象 ID")
        objects[ref] = object_id
    commits = {
        version: objects.get(f"{tag}^{{}}", objects.get(tag))
        for tag, version in tags.items()
    }
    missing = [version for version, commit in commits.items() if commit is None]
    if missing:
        raise ValueError(f"找不到版本资产标签 {', '.join(missing)}")
    return commits


def download(url):
    request = Request(url, headers={"User-Agent": "mc-recipe-kb-locales/1"})
    for attempt in range(3):
        try:
            with urlopen(request, timeout=30) as response:
                return response.read()
        except OSError as error:
            if attempt == 2 or isinstance(error, HTTPError) and error.code == 404:
                raise
            time.sleep(attempt + 1)


def verify_asset(version, raw, expected_sha256=None):
    sha256 = hashlib.sha256(raw).hexdigest()
    if expected_sha256 is not None and sha256 != expected_sha256:
        raise ValueError(f"{version} 的语言文件与已固定 SHA-256 不符")
    if version == BASELINE and hashlib.sha1(raw).hexdigest() != BASELINE_SHA1:
        raise ValueError(f"{BASELINE} 的语言文件与基线 SHA-1 不符")
    translations = json.loads(raw.decode("utf-8"))
    if (
        not isinstance(translations, dict)
        or any(not isinstance(name, str) for name in translations.values())
        or not any(key.startswith(("item.minecraft.", "block.minecraft.")) for key in translations)
    ):
        raise ValueError(f"{version} 的语言文件格式无效")
    return sha256


def atomic_write(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, filename = tempfile.mkstemp(dir=path.parent)
    temp_path = Path(filename)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(content)
        os.replace(temp_path, path)
    finally:
        temp_path.unlink(missing_ok=True)


def acquire(version, commit, expected, object_dir):
    if expected is not None:
        local_path = object_dir / f"{expected}.json"
        if local_path.is_file():
            raw = local_path.read_bytes()
            if hashlib.sha256(raw).hexdigest() == expected:
                verify_asset(version, raw, expected)
                return source_entry(version, commit, expected), None

    url = f"{RAW_BASE}/{commit}/{ASSET_PATH}"
    raw = download(url)
    sha256 = verify_asset(version, raw, expected)
    return source_entry(version, commit, sha256), raw


def source_entry(version, commit, sha256):
    return {
        "version": version,
        "locale": LOCALE,
        "source_commit": commit,
        "path": ASSET_PATH,
        "sha256": sha256,
    }


def fetch_locales(catalog, output, pins):
    versions = catalog_versions(catalog)
    manifest_path = output / "manifest.json"
    existing = existing_sources(manifest_path)
    pinned = existing_sources(pins)
    for version in versions:
        if version in existing and version in pinned and existing[version] != pinned[version]:
            raise ValueError(f"{version} 的本地清单与发布时固定的语言来源不符")
    sources_by_version = {**existing, **pinned}
    commits = resolve_commits([version for version in versions if version not in sources_by_version])
    object_dir = output / "objects"

    def fetch(version):
        prior = sources_by_version.get(version)
        commit = prior["source_commit"] if prior else commits[version]
        expected = prior["sha256"] if prior else None
        try:
            return acquire(version, commit, expected, object_dir)
        except (OSError, ValueError) as error:
            raise ValueError(f"{version} 的中文语言快照获取失败 {error}") from error

    with ThreadPoolExecutor(max_workers=8) as executor:
        acquired = list(executor.map(fetch, versions))
    for source, raw in acquired:
        if raw is None:
            continue
        path = object_dir / f"{source['sha256']}.json"
        if not path.is_file() or path.read_bytes() != raw:
            atomic_write(path, raw)
    sources = [source for source, _ in acquired]
    manifest = {"schema_version": 1, "sources": sources}
    content = (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    if not manifest_path.is_file() or manifest_path.read_bytes() != content:
        atomic_write(manifest_path, content)
    print(
        json.dumps(
            {
                "versions": len(sources),
                "unique_objects": len({source["sha256"] for source in sources}),
                "reused": sum(raw is None for _, raw in acquired),
                "manifest": str(manifest_path),
            },
            ensure_ascii=False,
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", type=Path, default=DEFAULT_CATALOG)
    parser.add_argument("--pins", type=Path, default=DEFAULT_PINS)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    args = parser.parse_args()
    try:
        fetch_locales(args.catalog, args.output, args.pins)
    except subprocess.CalledProcessError as error:
        parser.exit(1, f"无法获取资产标签 {error.stderr.strip()}\n")
    except (OSError, ValueError, KeyError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
