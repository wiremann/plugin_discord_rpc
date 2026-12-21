#!/usr/bin/env python3
import base64
import copy
import hashlib
import io
import json
import os
import pathlib
import tarfile
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request


API_ROOT = "https://api.github.com"
REGISTRY = "wiremann/plugin-registry"
CATALOG_PATH = "catalog.json"


def api_request(method, path, token, payload=None):
    headers = {
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {token}",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    data = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(payload).encode()
    request = urllib.request.Request(
        f"{API_ROOT}{path}", data=data, headers=headers, method=method
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def load_catalog(token):
    result = api_request(
        "GET",
        f"/repos/{REGISTRY}/contents/{CATALOG_PATH}?ref=main",
        token,
    )
    content = base64.b64decode(result["content"])
    catalog = json.loads(content)
    if catalog.get("schema_version") != 1 or not isinstance(
        catalog.get("plugins"), list
    ):
        raise ValueError("registry catalog has an unsupported or invalid schema")
    return catalog, result["sha"]


def parse_checksums(path):
    checksums = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        digest, filename = line.split(maxsplit=1)
        checksums[filename.lstrip("*").strip()] = digest
    return checksums


def release_artifacts(dist, repo, release_tag, wiremann_version, checksums):
    artifacts = []
    listing_data = None
    pattern = f"plugin-*-wiremann-{wiremann_version}-*.tar.gz"
    for archive_path in sorted(dist.glob(pattern)):
        expected_checksum = checksums.get(archive_path.name)
        if expected_checksum is None:
            raise ValueError(f"{archive_path.name} is missing from SHA256SUMS")
        archive_bytes = archive_path.read_bytes()
        checksum = hashlib.sha256(archive_bytes).hexdigest()
        if checksum != expected_checksum:
            raise ValueError(f"SHA-256 mismatch for {archive_path.name}")

        with tarfile.open(fileobj=io.BytesIO(archive_bytes), mode="r:gz") as archive:
            manifest_file = archive.extractfile("wiremann-plugin.toml")
            abi_file = archive.extractfile("plugin-abi.json")
            if manifest_file is None or abi_file is None:
                raise ValueError(f"{archive_path.name} is missing package metadata")
            manifest = tomllib.loads(manifest_file.read().decode("utf-8"))
            abi = json.loads(abi_file.read())

        required_manifest = (
            "id",
            "name",
            "version",
            "api_version",
            "abi_revision",
            "target",
        )
        if any(key not in manifest for key in required_manifest):
            raise ValueError(f"{archive_path.name} has incomplete plugin metadata")
        if (
            manifest["version"] != os.environ["PLUGIN_VERSION"]
            or archive_path.name
            != f"plugin-{manifest['version']}-wiremann-{wiremann_version}-{abi['target']}.tar.gz"
            or abi["target"] != manifest["target"]
            or abi["api_version"] != manifest["api_version"]
            or abi["abi_revision"] != manifest["abi_revision"]
            or abi["wiremann_version"] != wiremann_version
        ):
            raise ValueError(f"{archive_path.name} manifest and ABI metadata disagree")
        if os.environ["PLUGIN_SOURCE"] not in ("official", "community"):
            raise ValueError("PLUGIN_SOURCE must be 'official' or 'community'")

        current_listing = {
            "id": manifest["id"],
            "name": manifest["name"],
            "version": manifest["version"],
            "source": os.environ["PLUGIN_SOURCE"],
            "wiremann_major": abi["wiremann_major"],
        }
        for key in ("author", "description"):
            if manifest.get(key):
                current_listing[key] = manifest[key]
        if listing_data is None:
            listing_data = current_listing
        elif current_listing != listing_data:
            raise ValueError("plugin metadata differs between release artifacts")

        artifacts.append(
            {
                "wiremann_version": abi["wiremann_version"],
                "target": abi["target"],
                "api_version": abi["api_version"],
                "abi_revision": abi["abi_revision"],
                "build_hash": abi["build_hash"],
                "url": (
                    f"https://github.com/{repo}/releases/download/"
                    f"{urllib.parse.quote(release_tag, safe='')}/"
                    f"{urllib.parse.quote(archive_path.name, safe='')}"
                ),
                "sha256": checksum,
            }
        )

    if not artifacts or listing_data is None:
        raise ValueError(
            f"no plugin archives found for Wiremann {wiremann_version} in {dist}"
        )
    return listing_data, artifacts


def merge_listing(catalog, listing, new_artifacts):
    matches = [
        plugin
        for plugin in catalog["plugins"]
        if plugin.get("id") == listing["id"]
    ]
    if len(matches) > 1:
        raise ValueError(f"catalog has duplicate plugin ID {listing['id']}")

    if matches:
        existing = matches[0]
        if (
            existing.get("version") == listing["version"]
            and existing.get("wiremann_major") == listing["wiremann_major"]
        ):
            artifacts = existing.get("artifacts", [])
        else:
            artifacts = []
        catalog["plugins"].remove(existing)
    else:
        artifacts = []

    replacements = {
        (artifact["wiremann_version"], artifact["target"]): artifact
        for artifact in new_artifacts
    }
    merged = {
        (artifact["wiremann_version"], artifact["target"]): artifact
        for artifact in artifacts
        if (
            artifact.get("wiremann_version"),
            artifact.get("target"),
        )
        not in replacements
    }
    merged.update(replacements)
    listing["artifacts"] = sorted(
        merged.values(),
        key=lambda artifact: (
            artifact["wiremann_version"],
            artifact["target"],
        ),
    )
    catalog["plugins"].append(listing)
    catalog["plugins"].sort(key=lambda plugin: plugin["id"])


def main():
    token = os.environ.get("PLUGIN_REGISTRY_TOKEN")
    if not token:
        raise ValueError("PLUGIN_REGISTRY_TOKEN secret is required")
    repo = os.environ["GITHUB_REPOSITORY"]
    wiremann_version = os.environ["WIREMANN_VERSION"]
    plugin_version = os.environ["PLUGIN_VERSION"]
    release_tag = f"wiremann-v{wiremann_version}-plugin-v{plugin_version}"
    dist = pathlib.Path("dist")
    checksums = parse_checksums(dist / "SHA256SUMS")
    listing, artifacts = release_artifacts(
        dist,
        repo,
        release_tag,
        wiremann_version,
        checksums,
    )

    for attempt in range(5):
        catalog, catalog_sha = load_catalog(token)
        original_catalog = copy.deepcopy(catalog)
        merge_listing(catalog, listing.copy(), artifacts)
        if catalog == original_catalog:
            print(
                f"{listing['id']} is already up to date "
                f"in {REGISTRY}/{CATALOG_PATH}"
            )
            return
        payload = {
            "message": f"Update {listing['id']} {listing['version']} catalog entry",
            "content": base64.b64encode(
                (json.dumps(catalog, indent=2) + "\n").encode()
            ).decode(),
            "sha": catalog_sha,
            "branch": "main",
        }
        try:
            api_request(
                "PUT",
                f"/repos/{REGISTRY}/contents/{CATALOG_PATH}",
                token,
                payload,
            )
            print(
                f"Updated {REGISTRY}/{CATALOG_PATH}: {listing['id']} "
                f"{listing['version']} ({len(artifacts)} artifacts)"
            )
            return
        except urllib.error.HTTPError as error:
            if error.code not in (409, 422) or attempt == 4:
                raise
            time.sleep(2**attempt)


if __name__ == "__main__":
    main()
