"""Release steps of 0003 spec section 1, run by the user. Pushes nothing.

python -I scripts/release.py --check
    Validates the plugin files offline and that the repository uses the SHA-1 object format (U50): both manifests name membaton at Cargo.toml's version, and both
    release.json files are equal and valid (the rules of src/release.rs, with Cargo.toml's version and the
    daemon API); scripts/installer.ps1 holds __VERSION__ and __SHA256__ exactly once each.
python -I scripts/release.py X.Y.Z
    On commit A (main, clean, the version set), after the release workflow made the draft v<X.Y.Z>: downloads
    the draft's membaton.exe, membaton.exe.sha256 and install.ps1 into a temporary folder (never runs them), checks
    the hash, that install.ps1 is the template with exactly the version and that hash filled in, and the build
    attestation (signer workflow, main and commit A), removes the folder when it ends (also on failure), then
    commits B on A changing only both release.json, and prints the user's next steps.
"""

import hashlib
import json
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "wotjr1649/membaton"
WORKFLOW = f"{REPO}/.github/workflows/release.yml"
SOURCE_REF = "refs/heads/main"
MAX_BYTES = 4096
MANIFESTS = {"plugin/claude": ".claude-plugin/plugin.json", "plugin/codex": ".codex-plugin/plugin.json"}
RELEASES = [f"{p}/release.json" for p in MANIFESTS]
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
SHA = re.compile(r"[0-9a-f]{64}")
INSTALLER = "scripts/installer.ps1"
PLACEHOLDERS = (b"__VERSION__", b"__SHA256__")


def url(version):
    return f"https://github.com/{REPO}/releases/download/v{version}/membaton.exe"


def cargo_version():
    return tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]


def daemon_api():
    m = re.search(r"^pub const API: u64 = ([0-9]+);", (ROOT / "src/daemon.rs").read_text(encoding="utf-8"), re.M)
    if not m:
        sys.exit("src/daemon.rs has no 'pub const API: u64'")
    return int(m.group(1))


def release_errors(data, version, api):
    """The causes src/release.rs rejects, plus a version or api other than this source's."""
    if len(data) > MAX_BYTES:
        return ["over 4 KB"]
    try:
        v = json.loads(data)
    except ValueError:
        return ["not valid JSON"]
    if not isinstance(v, dict):
        return ["not a JSON object"]
    errors = []
    if not (isinstance(v.get("version"), str) and VERSION.fullmatch(v["version"])):
        errors.append("invalid version")
    elif v["version"] != version:
        errors.append(f"version {v['version']} is not Cargo.toml's {version}")
    if not (type(v.get("api")) is int and v["api"] >= 1):
        errors.append("invalid api")
    elif v["api"] != api:
        errors.append(f"api {v['api']} is not the daemon's {api}")
    if not (isinstance(v.get("sha256"), str) and SHA.fullmatch(v["sha256"])):
        errors.append("invalid sha256")
    if v.get("url") != url(v.get("version")):
        errors.append("url not built from its version")
    return errors


def template_errors(template):
    """Each placeholder must appear exactly once in the installer template."""
    return [f"{INSTALLER}: {p.decode()} appears {template.count(p)} times, not once" for p in PLACEHOLDERS if template.count(p) != 1]


def installer_errors(asset, template, version, sha):
    """The asset must be the template with only its two placeholders replaced by the version and the exe's SHA-256."""
    errors = template_errors(template)
    if not errors and asset != template.replace(PLACEHOLDERS[0], version.encode()).replace(PLACEHOLDERS[1], sha.encode()):
        errors.append(f"install.ps1 is not {INSTALLER} with only version {version} and SHA-256 {sha} filled in")
    return errors


def object_format():
    return subprocess.run(["git", "rev-parse", "--show-object-format"], cwd=ROOT, capture_output=True, text=True).stdout.strip()


def check():
    """Error lines for the plugin files and the repository; empty when they pass."""
    version, api = cargo_version(), daemon_api()
    errors = []
    fmt = object_format()
    if fmt != "sha1":
        errors.append(f"the repository's object format is {fmt or 'unknown'}; both hosts' catalogs take only a 40-character commit sha (U50)")
    for plugin, manifest in MANIFESTS.items():
        try:
            m = json.loads((ROOT / plugin / manifest).read_text(encoding="utf-8"))
        except (OSError, ValueError) as e:
            errors.append(f"{plugin}/{manifest}: {e}")
            continue
        if m.get("name") != "membaton" or m.get("version") != version:
            errors.append(f"{plugin}/{manifest}: name {m.get('name')!r}, version {m.get('version')!r}; expected 'membaton', {version!r}")
    data = [(ROOT / r).read_bytes() for r in RELEASES]
    if data[0] != data[1]:
        errors.append("the two release.json files differ")
    for r, d in zip(RELEASES, data):
        errors += [f"{r}: {e}" for e in release_errors(d, version, api)]
    errors += template_errors((ROOT / INSTALLER).read_bytes())
    return errors


def run(*args, cwd=ROOT):
    r = subprocess.run(args, cwd=cwd, capture_output=True, text=True, encoding="utf-8")
    if r.returncode != 0:
        sys.exit(f"failed ({r.returncode}): {' '.join(args)}\n{r.stdout}{r.stderr}")
    return r.stdout


def find_draft(version):
    """The one draft release named v<version>, found through the API (drafts are listed only to writers;
    gh's lookup by tag does not reach a draft, which has no tag yet)."""
    pages = json.loads(run("gh", "api", f"repos/{REPO}/releases", "--paginate", "--slurp"))
    drafts = [r for page in pages for r in page if r.get("draft") and r.get("tag_name") == f"v{version}"]
    if len(drafts) != 1:
        sys.exit(f"expected one draft release v{version}, found {len(drafts)}; run the release workflow on commit A")
    return drafts[0]


def download(draft, name, path):
    """One asset of the draft by its id, written as the bytes the API returns (never run)."""
    ids = [a["id"] for a in draft.get("assets", []) if a.get("name") == name]
    if len(ids) != 1:
        sys.exit(f"the draft has {len(ids)} assets named {name}")
    with open(path, "wb") as f:
        r = subprocess.run(["gh", "api", f"repos/{REPO}/releases/assets/{ids[0]}", "-H", "Accept: application/octet-stream"], cwd=ROOT, stdout=f, stderr=subprocess.PIPE)
    if r.returncode != 0:
        sys.exit(f"cannot download {name}: {r.stderr.decode(errors='replace')}")


def release(version):
    if not VERSION.fullmatch(version) or version != cargo_version():
        sys.exit(f"{version} is not Cargo.toml's version {cargo_version()}; commit A sets it")
    errors = check()
    if errors:
        sys.exit("\n".join(errors))
    if run("git", "branch", "--show-current").strip() != "main":
        sys.exit("run it on main, at commit A")
    if run("git", "status", "--porcelain", "--untracked-files=no").strip():
        sys.exit("tracked files have changes; commit B must change only both release.json")
    a = run("git", "rev-parse", "HEAD").strip()

    draft = find_draft(version)
    with tempfile.TemporaryDirectory(prefix="membaton-release-") as tmp:
        folder = Path(tmp)
        for name in ("membaton.exe", "membaton.exe.sha256", "install.ps1"):
            download(draft, name, folder / name)
        exe, line = folder / "membaton.exe", (folder / "membaton.exe.sha256").read_bytes()
        digest = hashlib.sha256(exe.read_bytes()).hexdigest()
        if line != (digest + "\n").encode():
            sys.exit("membaton.exe.sha256 is not the exe's SHA-256 as 64 lowercase hex and a newline")
        errors = installer_errors((folder / "install.ps1").read_bytes(), (ROOT / INSTALLER).read_bytes(), version, digest)
        if errors:
            sys.exit("\n".join(errors))
        run("gh", "attestation", "verify", str(exe), "-R", REPO, "--signer-workflow", WORKFLOW, "--source-ref", SOURCE_REF, "--source-digest", a)

    data = (json.dumps({"version": version, "api": daemon_api(), "url": url(version), "sha256": digest}, indent=2) + "\n").encode()
    if release_errors(data, version, daemon_api()):
        sys.exit("the new release.json does not validate")
    for r in RELEASES:
        (ROOT / r).write_bytes(data)
    run("git", "commit", "-q", "-m", f"Release v{version}: release.json", "--", *RELEASES)
    changed = sorted(run("git", "diff", "--name-only", a, "HEAD").split())
    if changed != sorted(RELEASES) or run("git", "rev-parse", "HEAD~1").strip() != a:
        sys.exit(f"commit B is not A plus both release.json: {changed}")
    b = run("git", "rev-parse", "HEAD").strip()
    if not re.fullmatch(r"[0-9a-f]{40}", b):
        sys.exit(f"commit B {b} is not 40 lowercase hex; the catalogs cannot name it")
    print(f"Commit B {b} on A {a}; the downloaded files were checked and removed. Nothing was pushed. Your next steps:")
    print("  git push origin main")
    print(f"  gh api -X PATCH repos/{REPO}/releases/{draft['id']} -f tag_name=v{version} -f target_commitish={b} -F draft=false")
    for plugin, catalog in (("plugin/claude", ".claude-plugin/marketplace.json"), ("plugin/codex", ".agents/plugins/marketplace.json")):
        src = {"source": "git-subdir", "url": f"https://github.com/{REPO}.git", "path": plugin, "ref": f"v{version}", "sha": b}
        print(f"  wotjr1649/marketplace {catalog}, the membaton entry's source: {json.dumps(src)}")
    print("  then push the marketplace repository")


def main(argv):
    if argv == ["--check"]:
        errors = check()
        print("\n".join(errors) if errors else "plugin files ok")
        return 1 if errors else 0
    if len(argv) == 1 and not argv[0].startswith("-"):
        release(argv[0])
        return 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
