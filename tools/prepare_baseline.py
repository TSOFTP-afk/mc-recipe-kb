"""Prepare the verified Minecraft Java 1.20.1 baseline for the Rust importer."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import re
from tempfile import NamedTemporaryFile
from urllib.error import URLError
from urllib.request import urlopen
from zipfile import BadZipFile, ZipFile


PROJECT = Path(__file__).resolve().parents[1]
DEFAULT_OUTPUT = PROJECT / "var/sources/baseline"
CLIENT_SHA1 = "0c3ec587af28e5a785c0b4a7b8a30f9a8f78f838"
CLIENT_URL = f"https://piston-data.mojang.com/v1/objects/{CLIENT_SHA1}/client.jar"
CHINESE_SHA1 = "047c10e1a6ec7f7bcbb4d5c23a7d21f3b6673780"
CHINESE_COMMIT = "906b6e49f59f4b07a809632c061f9b334b7eb764"
CHINESE_URL = (
    f"https://raw.githubusercontent.com/misode/mcmeta/{CHINESE_COMMIT}"
    "/assets/minecraft/lang/zh_cn.json"
)

DEFAULT_RECIPES = "data/minecraft/recipes/"
BUNDLE_RECIPES = "data/minecraft/datapacks/bundle/data/minecraft/recipes/"
BUNDLE_META = "data/minecraft/datapacks/bundle/pack.mcmeta"
ITEM_TAGS = "data/minecraft/tags/items/"
RESOURCE_PATH = re.compile(r"[a-z0-9_.-]+(?:/[a-z0-9_.-]+)*")


def verified_bytes(cache, url, expected_sha1, local=None):
    if local is not None:
        data = local.read_bytes()
    elif cache.is_file() and hashlib.sha1(data := cache.read_bytes()).hexdigest() == expected_sha1:
        return data
    else:
        with urlopen(url, timeout=60) as response:
            data = response.read()
    if hashlib.sha1(data).hexdigest() != expected_sha1:
        raise ValueError(f"SHA-1 mismatch for {local if local is not None else url}")
    return data


def check_resource_path(path):
    if RESOURCE_PATH.fullmatch(path) is None or any(
        part in {".", ".."} for part in path.split("/")
    ):
        raise ValueError(f"Invalid Minecraft resource path {path}")
    return path


def ingredient_tags(value):
    if isinstance(value, dict):
        if isinstance(tag := value.get("tag"), str):
            yield tag
        for child in value.values():
            yield from ingredient_tags(child)
    elif isinstance(value, list):
        for child in value:
            yield from ingredient_tags(child)


def extract_data(client):
    with ZipFile(io.BytesIO(client)) as jar:
        files = {BUNDLE_META: jar.read(BUNDLE_META)}
        recipe_counts = [0, 0]
        pending_tags = set()
        for member in jar.namelist():
            for index, prefix in enumerate((DEFAULT_RECIPES, BUNDLE_RECIPES)):
                if member.startswith(prefix) and member.endswith(".json"):
                    check_resource_path(member[len(prefix):-5])
                    data = jar.read(member)
                    files[member] = data
                    pending_tags.update(ingredient_tags(json.loads(data)))
                    recipe_counts[index] += 1
                    break

        while pending_tags:
            tag = pending_tags.pop()
            namespace, separator, resource = tag.partition(":")
            if separator and namespace != "minecraft":
                raise ValueError(f"Unexpected item tag namespace in {tag}")
            member = ITEM_TAGS + check_resource_path(resource if separator else tag) + ".json"
            if member in files:
                continue
            data = jar.read(member)
            files[member] = data
            pending_tags.update(
                value[1:] for value in json.loads(data)["values"] if value.startswith("#")
            )

    if recipe_counts != [1174, 1] or len(files) != 1199:
        raise ValueError("The selected baseline must have 1,175 recipes and 1,199 data files")
    return files


def write_atomic(path, data):
    if path.is_file() and path.read_bytes() == data:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    with NamedTemporaryFile(dir=path.parent, delete=False) as temporary:
        staged = Path(temporary.name)
        try:
            temporary.write(data)
            temporary.close()
            staged.replace(path)
        finally:
            temporary.close()
            staged.unlink(missing_ok=True)


def prepare(output, client_jar):
    client = verified_bytes(output / "client.jar", CLIENT_URL, CLIENT_SHA1, client_jar)
    chinese = verified_bytes(output / "zh_cn.json", CHINESE_URL, CHINESE_SHA1)
    files = extract_data(client)
    data_dir = output / "data"
    if data_dir.is_symlink() or (data_dir.exists() and not data_dir.is_dir()):
        raise ValueError(f"Use a real directory for {data_dir}")
    for path in data_dir.rglob("*"):
        relative = path.relative_to(output).as_posix()
        if path.is_symlink() or (not path.is_dir() and relative not in files):
            raise ValueError(f"Unexpected entry in destination data directory: {relative}")

    write_atomic(output / "client.jar", client)
    write_atomic(output / "zh_cn.json", chinese)
    for relative, data in sorted(files.items()):
        write_atomic(output / relative, data)
    return len(files)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--client-jar", type=Path, help="Use a local client JAR with the same SHA-1")
    args = parser.parse_args()
    try:
        count = prepare(args.output, args.client_jar)
    except (BadZipFile, KeyError, OSError, URLError, ValueError) as error:
        parser.exit(1, f"prepare_baseline: {error}\n")
    print(f"Prepared {count} baseline data files in {args.output}")


if __name__ == "__main__":
    main()
