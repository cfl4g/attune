#!/usr/bin/env python3
"""Generate or verify THIRD_PARTY_NOTICES.md for all shipped Attune packages."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import difflib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

SHIPPED_TARGETS: list[tuple[str, str]] = [
    ("aarch64-apple-darwin", "macOS"),
    ("x86_64-unknown-linux-gnu", "Linux"),
    ("x86_64-pc-windows-msvc", "Windows"),
]

RUNE_GIT_PREFIX = "git+https://github.com/anomalyco/rune.git"


def normalize_text(text: str) -> str:
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").split("\n")]
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)


def read_text_file(path: Path) -> str:
    if not path.is_file():
        raise RuntimeError(f"Required licence file is missing: {path}")
    return normalize_text(path.read_text(encoding="utf-8"))


def fenced_block(text: str) -> str:
    # Use a 4-backtick fence if the licence text itself contains triple backticks.
    fence = "````" if "```" in text else "```"
    return f"{fence}text\n{text}\n{fence}"


def run_cmd(cmd: list[str], cwd: Path) -> str:
    proc = subprocess.run(cmd, cwd=cwd, text=True, capture_output=True)
    if proc.returncode != 0:
        detail = proc.stderr.strip() or proc.stdout.strip()
        raise RuntimeError(f"Command failed ({proc.returncode}): {' '.join(cmd)}\n{detail}")
    return proc.stdout


def parse_single_var(text: str, pattern: str, label: str, path: Path) -> str:
    m = re.search(pattern, text, re.MULTILINE)
    if not m:
        raise RuntimeError(f"Could not find {label} in {path}")
    return m.group(1)


def verify_llama_cpp_pins(root: Path, pin: dict[str, str]) -> None:
    sh_path = root / "scripts/bundle-llama-server.sh"
    ps_path = root / "scripts/bundle-llama-server.ps1"
    sh_text = sh_path.read_text(encoding="utf-8")
    ps_text = ps_path.read_text(encoding="utf-8")

    checks = [
        ("llama.cpp build (bundle-llama-server.sh)", parse_single_var(sh_text, r'^build=([^\s"]+)', "build", sh_path), pin["build"]),
        ("llama.cpp commit (bundle-llama-server.sh)", parse_single_var(sh_text, r'^commit=([^\s"]+)', "commit", sh_path), pin["commit"]),
        ("Vulkan-Headers version (bundle-llama-server.sh)", parse_single_var(sh_text, r'^vk_headers_version=([^\s"]+)', "vk_headers_version", sh_path), pin["vk_headers_version"]),
        ("Vulkan-Headers commit (bundle-llama-server.sh)", parse_single_var(sh_text, r'^vk_headers_commit=([^\s"]+)', "vk_headers_commit", sh_path), pin["vk_headers_commit"]),
        ("llama.cpp build (bundle-llama-server.ps1)", parse_single_var(ps_text, r'^\$build\s*=\s*"([^"]+)"', "$build", ps_path), pin["build"]),
        ("llama.cpp commit (bundle-llama-server.ps1)", parse_single_var(ps_text, r'^\$commit\s*=\s*"([^"]+)"', "$commit", ps_path), pin["commit"]),
    ]
    mismatches = [f"  - {label}: script has {actual!r}, notices/static.toml has {expected!r}" for label, actual, expected in checks if actual != expected]
    if mismatches:
        raise RuntimeError(
            "llama.cpp / Vulkan-Headers pin mismatch between bundle scripts and notices/static.toml:\n"
            + "\n".join(mismatches)
            + "\nUpdate notices/llama.cpp/ and notices/static.toml to match the new upstream revision."
        )


def read_transcribe_cpp_rev(root: Path) -> str:
    script = root / "scripts/vendor-transcribe-cpp"
    return parse_single_var(script.read_text(encoding="utf-8"), r'^REV="([^"]+)"', "REV", script)


def verify_transcribe_third_party(root: Path, components: list[dict[str, str]]) -> None:
    tp_dir = root / "vendor/transcribe.cpp/src/third_party"
    if not tp_dir.is_dir():
        return
    covered = {c["license_file"] for c in components if "license_file" in c}
    missing = []
    for child in sorted(tp_dir.iterdir()):
        if child.is_dir():
            expected = f"vendor/transcribe.cpp/src/third_party/{child.name}/LICENSE"
            if expected not in covered:
                missing.append(child.name)
    if missing:
        raise RuntimeError(
            "Uncovered vendored third-party directories under vendor/transcribe.cpp/src/third_party/: "
            + ", ".join(missing)
            + ". Add them to notices/static.toml."
        )


def cargo_metadata(root: Path) -> dict:
    out = run_cmd(["cargo", "metadata", "--locked", "--format-version", "1"], cwd=root)
    return json.loads(out)


def find_rune_checkout(metadata: dict) -> tuple[Path, str]:
    for pkg in metadata["packages"]:
        source = pkg.get("source") or ""
        if pkg["name"] == "rune" and source.startswith(RUNE_GIT_PREFIX):
            m = re.search(r"#([0-9a-f]{40})$", source)
            if not m:
                raise RuntimeError(f"Could not parse Rune commit revision from {source!r}")
            rev = m.group(1)
            manifest_dir = Path(pkg["manifest_path"]).parent
            for candidate in [manifest_dir, *manifest_dir.parents]:
                if (candidate / "LICENSE").is_file() and (candidate / "Cargo.toml").is_file():
                    return candidate, rev
            raise RuntimeError(f"Could not locate Rune workspace root LICENSE above {manifest_dir}")
    raise RuntimeError("Could not find pinned `rune` crate in cargo metadata")


def collect_cargo_tree(root: Path, target: str) -> set[tuple[str, str]]:
    out = run_cmd(
        [
            "cargo",
            "tree",
            "--locked",
            "-p",
            "attune-app",
            "-e",
            "normal",
            "--target",
            target,
            "--prefix",
            "none",
            "--format",
            "{p}",
        ],
        cwd=root,
    )
    pkgs: set[tuple[str, str]] = set()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 2:
            pkgs.add((parts[0], parts[1].lstrip("v")))
    return pkgs


def run_cargo_about(root: Path, cargo_about: str, target: str) -> dict:
    with tempfile.NamedTemporaryFile(prefix=f"attune-about-{target}-", suffix=".json", delete=False) as tmp:
        tmp_path = Path(tmp.name)
    try:
        run_cmd(
            [
                cargo_about,
                "generate",
                "--locked",
                "--offline",
                "--fail",
                "-c",
                str(root / "about.toml"),
                "-m",
                str(root / "crates/attune-app/Cargo.toml"),
                "--target",
                target,
                "--format",
                "json",
                "-o",
                str(tmp_path),
            ],
            cwd=root,
        )
        return json.loads(tmp_path.read_text(encoding="utf-8"))
    finally:
        tmp_path.unlink(missing_ok=True)


def scan_rune_extra_licenses(rune_root: Path, rune_pkg_manifests: list[Path]) -> list[tuple[str, str]]:
    """Find any extra LICENSE* or THIRD_PARTY_NOTICES* files inside shipped Rune crates."""
    extras: list[tuple[str, str]] = []
    seen_paths: set[Path] = set()
    for manifest in sorted(rune_pkg_manifests):
        crate_dir = manifest.parent
        if not crate_dir.is_dir():
            continue
        for entry in sorted(crate_dir.iterdir()):
            if not entry.is_file():
                continue
            low = entry.name.lower()
            if (low.startswith("license") or "third_party_notices" in low or "notice" in low) and entry not in seen_paths:
                seen_paths.add(entry)
                rel = entry.relative_to(rune_root).as_posix()
                extras.append((rel, read_text_file(entry)))
    return extras


def scan_crate_notices(crate_dir: Path) -> list[tuple[str, str]]:
    """Find NOTICE* and COPYRIGHT* files in a shipped crate's source directory."""
    found: list[tuple[str, str]] = []
    if not crate_dir.is_dir():
        return found
    for dirpath, dirnames, filenames in os.walk(crate_dir):
        dirnames[:] = sorted(d for d in dirnames if d not in ("target", ".git", "tests", "benches", "examples"))
        rel_dir = Path(dirpath).relative_to(crate_dir)
        for fn in sorted(filenames):
            low = fn.lower()
            if low.endswith((".rs", ".c", ".h", ".cpp", ".hpp", ".py", ".sh", ".json", ".toml", ".yml", ".yaml")):
                continue
            is_notice = low == "notice" or low.startswith("notice.") or low.startswith("notice-") or "thirdpartynotices" in low
            is_copyright = low in ("copyright", "copyright.txt", "copyright.md")
            if is_notice or is_copyright:
                full = Path(dirpath) / fn
                rel = (rel_dir / fn).as_posix() if str(rel_dir) != "." else fn
                found.append((rel, read_text_file(full)))
    return found


def format_targets(targets: set[str]) -> str:
    order = [label for _, label in SHIPPED_TARGETS]
    present = [label for label in order if label in targets]
    if len(present) == len(order):
        return ""
    return f" ({', '.join(present)})"


def generate(root: Path, cargo_about: str) -> str:
    static_cfg = tomllib.loads((root / "notices/static.toml").read_text(encoding="utf-8"))
    verify_llama_cpp_pins(root, static_cfg["llama_cpp_pin"])
    verify_transcribe_third_party(root, static_cfg["transcribe_cpp_components"])
    transcribe_rev = read_transcribe_cpp_rev(root)

    metadata = cargo_metadata(root)
    workspace_ids = set(metadata["workspace_members"])
    pkg_by_key: dict[tuple[str, str], dict] = {}
    workspace_keys: set[tuple[str, str]] = set()
    rune_keys: set[tuple[str, str]] = set()
    transcribe_keys: set[tuple[str, str]] = set()

    vendor_transcribe_prefix = str((root / "vendor/transcribe.cpp").resolve())
    for pkg in metadata["packages"]:
        key = (pkg["name"], pkg["version"])
        pkg_by_key[key] = pkg
        if pkg["id"] in workspace_ids:
            workspace_keys.add(key)
        source = pkg.get("source") or ""
        if source.startswith(RUNE_GIT_PREFIX):
            rune_keys.add(key)
        if str(Path(pkg["manifest_path"]).resolve()).startswith(vendor_transcribe_prefix):
            transcribe_keys.add(key)

    rune_root, rune_rev = find_rune_checkout(metadata)

    # Run cargo-about and cargo tree in parallel across the three shipped targets.
    tree_by_target: dict[str, set[tuple[str, str]]] = {}
    about_by_target: dict[str, dict] = {}
    with ThreadPoolExecutor(max_workers=len(SHIPPED_TARGETS) * 2) as pool:
        tree_futs = {
            target: pool.submit(collect_cargo_tree, root, target)
            for target, _ in SHIPPED_TARGETS
        }
        about_futs = {
            target: pool.submit(run_cargo_about, root, cargo_about, target)
            for target, _ in SHIPPED_TARGETS
        }
        for target, fut in tree_futs.items():
            tree_by_target[target] = fut.result()
        for target, fut in about_futs.items():
            about_by_target[target] = fut.result()

    # Cross-check cargo-about against cargo tree for every shipped target.
    shipped_rune_crates: dict[tuple[str, str], set[str]] = {}
    crate_targets: dict[tuple[str, str], set[str]] = {}
    # (spdx_id, license_name, normalized_text) -> set of (name, version)
    license_groups: dict[tuple[str, str, str], set[tuple[str, str]]] = {}
    crate_info: dict[tuple[str, str], dict] = {}
    mpl_crates: dict[tuple[str, str], dict] = {}

    for target, label in SHIPPED_TARGETS:
        tree_pkgs = tree_by_target[target]
        about_data = about_by_target[target]

        about_pkgs: set[tuple[str, str]] = set()
        for lic in about_data["licenses"]:
            lid = lic["id"]
            lname = lic["name"]
            ltext = normalize_text(lic["text"])
            for used in lic["used_by"]:
                c = used["crate"]
                key = (c["name"], c["version"])
                about_pkgs.add(key)
                if key in rune_keys or key in transcribe_keys:
                    continue
                crate_info[key] = c
                crate_targets.setdefault(key, set()).add(label)
                license_groups.setdefault((lid, lname, ltext), set()).add(key)
                if "MPL-2.0" in lid:
                    mpl_crates[key] = c

        # Every non-workspace, non-Rune, non-transcribe.cpp crate in cargo tree
        # must appear in cargo-about for this target, and vice versa.
        expected_external = tree_pkgs - workspace_keys - rune_keys - transcribe_keys
        actual_external = about_pkgs - rune_keys - transcribe_keys
        missing = sorted(expected_external - actual_external)
        extra = sorted(actual_external - expected_external)
        if missing or extra:
            parts = [f"Crate mismatch on target {target}:"]
            if missing:
                parts.append(f"  In cargo tree but missing from cargo-about: {missing}")
            if extra:
                parts.append(f"  In cargo-about but not in cargo tree: {extra}")
            raise RuntimeError("\n".join(parts))

        for key in tree_pkgs & rune_keys:
            shipped_rune_crates.setdefault(key, set()).add(label)

    # Scan crate directories for NOTICE and COPYRIGHT files.
    crate_notice_entries: list[tuple[str, str, str, str]] = []
    for (name, version), c in sorted(crate_info.items()):
        manifest_path = c.get("manifest_path")
        if not manifest_path:
            continue
        crate_dir = Path(manifest_path).parent
        for rel_file, text in scan_crate_notices(crate_dir):
            crate_notice_entries.append((name, version, rel_file, text))

    # Build THIRD_PARTY_NOTICES.md.
    out: list[str] = []
    out.append("# Third-Party Notices")
    out.append("")
    out.append(
        "This file lists third-party code, fonts, bundled helpers, and Rust crates "
        "shipped in Attune packages (macOS `.app`/DMG, Linux `x86_64` tarball, and "
        "Windows `x86_64` MSI) together with their licence notices."
    )
    out.append("")
    out.append(
        "Speech, diarization, and language models are downloaded on demand at run time "
        "and are not bundled inside Attune packages. Generated by "
        "`scripts/third-party-notices --write`."
    )
    out.append("")

    # 1. Hex section — verbatim from notices/hex.md.
    hex_text = normalize_text((root / "notices/hex.md").read_text(encoding="utf-8"))
    out.append(hex_text)
    out.append("")

    # 2. Vendored and bundled components.
    out.append("## Vendored and Bundled Components")
    out.append("")

    # 2a. transcribe.cpp and nested third-party libraries.
    out.append("### transcribe.cpp and Vendored Libraries")
    out.append("")
    out.append(f"- **Pinned revision:** `{transcribe_rev}` (`anomalyco/transcribe.cpp@{transcribe_rev[:12]}`)")
    out.append("")
    for comp in static_cfg["transcribe_cpp_components"]:
        out.append(f"#### {comp['name']}")
        out.append("")
        out.append(f"- **Project:** <{comp['project']}>")
        if "revision" in comp:
            out.append(f"- **Revision:** `{comp['revision']}`")
        out.append(f"- **Licence:** {comp['licence']}")
        out.append(f"- **Usage:** {comp['note']}")
        out.append("")
        out.append(fenced_block(read_text_file(root / comp["license_file"])))
        out.append("")

    # 2b. Rune and embedded fonts.
    out.append("### Rune")
    out.append("")
    out.append("- **Project:** <https://github.com/anomalyco/rune>")
    out.append(f"- **Revision:** `{rune_rev}` (`anomalyco/rune@{rune_rev[:12]}`)")
    out.append("- **Licence:** MIT")
    out.append("- **Shipped Rune crates:**")
    for (name, version), targets in sorted(shipped_rune_crates.items()):
        out.append(f"  - `{name} {version}`{format_targets(targets)}")
    out.append("")
    out.append(fenced_block(read_text_file(rune_root / "LICENSE")))
    out.append("")

    rune_manifests = [
        Path(pkg_by_key[key]["manifest_path"])
        for key in shipped_rune_crates
        if key in pkg_by_key
    ]
    for rel_path, extra_text in scan_rune_extra_licenses(rune_root, rune_manifests):
        out.append(f"#### Rune crate notice (`{rel_path}`)")
        out.append("")
        out.append(fenced_block(extra_text))
        out.append("")

    out.append("### Embedded Fonts")
    out.append("")
    for font in static_cfg["rune_fonts"]:
        out.append(f"#### {font['name']}")
        out.append("")
        out.append(f"- **Project:** <{font['project']}>")
        out.append(f"- **Licence:** {font['licence']}")
        out.append(f"- **Usage:** {font['note']}")
        out.append("")
        font_lic_path = rune_root / font["rune_relative_license"]
        out.append(fenced_block(read_text_file(font_lic_path)))
        out.append("")

    # 2c. Bundled llama-server (llama.cpp + vendored components).
    llama_pin = static_cfg["llama_cpp_pin"]
    out.append("### Bundled llama-server (llama.cpp)")
    out.append("")
    out.append(
        f"- **Pinned revision:** `{llama_pin['build']}` "
        f"(`ggml-org/llama.cpp@{llama_pin['commit'][:12]}`)"
    )
    out.append(
        f"- **Linux Vulkan-Headers:** `v{llama_pin['vk_headers_version']}` "
        f"(`KhronosGroup/Vulkan-Headers@{llama_pin['vk_headers_commit'][:12]}`)"
    )
    out.append("")
    for comp in static_cfg["llama_server_components"]:
        out.append(f"#### {comp['name']}")
        out.append("")
        out.append(f"- **Project:** <{comp['project']}>")
        out.append(f"- **Licence:** {comp['licence']}")
        out.append(f"- **Usage:** {comp['note']}")
        out.append("")
        out.append(fenced_block(read_text_file(root / comp["license_file"])))
        out.append("")

    # 3. Rust crates (from cargo-about).
    out.append("## Rust Crates")
    out.append("")
    out.append(
        f"The following {len(crate_info)} third-party Rust crates are linked into "
        "shipped `attune-app` binaries across macOS (`aarch64-apple-darwin`), Linux "
        "(`x86_64-unknown-linux-gnu`), and Windows (`x86_64-pc-windows-msvc`). "
        "Crates without a platform tag ship on all three targets. "
        "`rune*` and `transcribe-cpp*` crates are listed above under Vendored and Bundled Components."
    )
    out.append("")

    # 3a. MPL-2.0 source availability pointers.
    if mpl_crates:
        out.append("### MPL-2.0 Source Availability")
        out.append("")
        out.append(
            "The following crates are distributed under the Mozilla Public License 2.0 (MPL-2.0). "
            "Attune distributes them unmodified; their source code is available at the upstream "
            "repositories and crates.io links below:"
        )
        out.append("")
        for (name, version), c in sorted(mpl_crates.items()):
            repo = c.get("repository") or c.get("homepage")
            crates_io = f"https://crates.io/crates/{name}/{version}"
            if repo:
                out.append(f"- `{name} {version}`: <{repo}> (crates.io: <{crates_io}>)")
            else:
                out.append(f"- `{name} {version}`: <{crates_io}>")
        out.append("")

    # 3b. Crate NOTICE and COPYRIGHT files.
    if crate_notice_entries:
        out.append("### Crate NOTICE and COPYRIGHT Files")
        out.append("")
        out.append(
            "Additional `NOTICE` and `COPYRIGHT` files shipped inside the Rust crates above:"
        )
        out.append("")
        for name, version, rel_file, text in crate_notice_entries:
            out.append(f"#### `{name} {version}` (`{rel_file}`)")
            out.append("")
            out.append(fenced_block(text))
            out.append("")

    # 3c. Grouped crate licences.
    out.append("### Crate Licences")
    out.append("")
    sorted_groups = sorted(
        license_groups.items(),
        key=lambda item: (
            item[0][0],  # SPDX id
            sorted(item[1])[0],  # first crate (name, version)
            item[0][2],  # licence text tie-breaker
        ),
    )
    for (lid, lname, ltext), members in sorted_groups:
        out.append(f"#### {lname} (`{lid}`)")
        out.append("")
        for name, version in sorted(members):
            out.append(f"- `{name} {version}`{format_targets(crate_targets[(name, version)])}")
        out.append("")
        out.append(fenced_block(ltext))
        out.append("")

    return "\n".join(out).rstrip() + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate or verify THIRD_PARTY_NOTICES.md")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--write", action="store_true", help="Write THIRD_PARTY_NOTICES.md")
    group.add_argument("--check", action="store_true", help="Verify THIRD_PARTY_NOTICES.md is up to date")
    parser.add_argument("--cargo-about", required=True, help="Path to pinned cargo-about binary")
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    notices_path = root / "THIRD_PARTY_NOTICES.md"

    generated = generate(root, args.cargo_about)

    if args.write:
        notices_path.write_text(generated, encoding="utf-8", newline="\n")
        print(f"Wrote {notices_path.relative_to(root)} ({len(generated.splitlines())} lines, {len(generated.encode('utf-8'))} bytes)")
        return 0

    if not notices_path.is_file():
        print("THIRD_PARTY_NOTICES.md is missing; run scripts/third-party-notices --write", file=sys.stderr)
        return 1

    existing = notices_path.read_text(encoding="utf-8")
    if existing == generated:
        print("THIRD_PARTY_NOTICES.md is up to date.")
        return 0

    diff = list(
        difflib.unified_diff(
            existing.splitlines(keepends=True),
            generated.splitlines(keepends=True),
            fromfile="THIRD_PARTY_NOTICES.md (committed)",
            tofile="THIRD_PARTY_NOTICES.md (generated)",
            n=2,
        )
    )
    preview = "".join(diff[:80])
    print(
        "THIRD_PARTY_NOTICES.md is out of date; run scripts/third-party-notices --write\n"
        + preview,
        file=sys.stderr,
    )
    if len(diff) > 80:
        print(f"... ({len(diff) - 80} more diff lines truncated)", file=sys.stderr)
    return 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except RuntimeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
