"""Offline check of release.py's download-folder lifetime (0025 spec 2 and 6). Network and Git are replaced by fakes:
    python -I scripts/test_release.py
The temporary folder holding the downloaded files exists while release() checks them and is gone once it ends, after a
success and after a failure raised once the folder exists; the failure still propagates, and a success still prints
commit B and the next steps. Only a temporary copy of the files release() writes is touched.
The leftover folders are read right after release() ends, before this check removes anything itself; --leak-control swaps
in a temporary folder that is never removed and must fail every path.
"""
import contextlib, hashlib, io, shutil, sys, tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release as rel  # noqa: E402

VERSION = rel.cargo_version()
A, B = "a" * 40, "b" * 40
EXE = b"synthetic exe bytes"


class Fake:
    """Stands in for run, find_draft, download and check; remembers every folder a download used."""

    def __init__(self, root, fail=None):
        self.root, self.fail, self.folders, self.committed = root, fail, [], False
        self.template = (root / rel.INSTALLER).read_bytes()

    def run(self, *args, cwd=None):
        if args[:2] == ("gh", "attestation"):
            assert self.folders[-1].exists(), "the folder is gone before the attestation check"
            if self.fail == "attestation":
                sys.exit("failed (1): gh attestation verify")
            return ""
        if args[:2] == ("git", "commit"):
            self.committed = True
            return ""
        fixed = {("git", "branch"): "main\n", ("git", "status"): "", ("git", "diff"): "\n".join(rel.RELEASES) + "\n"}
        if args[:2] in fixed:
            return fixed[args[:2]]
        return (B if self.committed and args[-1] == "HEAD" else A) + "\n"

    def find_draft(self, version):
        return {"id": 42}

    def download(self, draft, name, path):
        folder = Path(path).parent
        if folder not in self.folders:
            self.folders.append(folder)
        assert folder.is_dir() and not folder.is_relative_to(self.root), folder
        digest = hashlib.sha256(EXE).hexdigest()
        if self.fail == "download" and name == "install.ps1":
            sys.exit("cannot download install.ps1")
        data = {
            "membaton.exe": EXE,
            "membaton.exe.sha256": (digest + "\n").encode() if self.fail != "hash" else b"wrong\n",
            "install.ps1": self.template.replace(b"__VERSION__", VERSION.encode()).replace(b"__SHA256__", digest.encode()),
        }[name]
        Path(path).write_bytes(data)


class Leaky:
    """The leak control: a TemporaryDirectory that makes its folder and never removes it."""

    def __init__(self, prefix=None):
        self.prefix = prefix

    def __enter__(self):
        return tempfile.mkdtemp(prefix=self.prefix)

    def __exit__(self, *exc):
        return False


def scratch_root():
    """A copy of what release() reads and writes, so the real tree is never touched."""
    root = Path(tempfile.mkdtemp(prefix="release-check-"))
    for name in ("Cargo.toml", "src/daemon.rs", rel.INSTALLER):
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(rel.ROOT / name, root / name)
    for r in rel.RELEASES:
        (root / r).parent.mkdir(parents=True, exist_ok=True)
    return root


def release_with(fail):
    """Runs release() on fakes; returns (the folders it used, its output, the exception it raised or None, the folders still there when it ended)."""
    root = scratch_root()
    saved = {k: getattr(rel, k) for k in ("ROOT", "run", "find_draft", "download", "check")}
    fake = Fake(root, fail)
    rel.ROOT, rel.run, rel.find_draft, rel.download, rel.check = root, fake.run, fake.find_draft, fake.download, lambda: []
    out, raised = io.StringIO(), None
    try:
        try:
            with contextlib.redirect_stdout(out):
                rel.release(VERSION)
        except BaseException as e:  # noqa: BLE001 - SystemExit is the failure path under test
            raised = e
        left = [f for f in fake.folders if f.exists()]  # before this check removes anything itself
    finally:
        for k, v in saved.items():
            setattr(rel, k, v)
        shutil.rmtree(root, ignore_errors=True)
        for f in fake.folders:
            shutil.rmtree(f, ignore_errors=True)
    return fake.folders, out.getvalue(), raised, left


def problems(fail, text):
    """What is wrong with one path: success (fail None) or a failure raised once the folder exists."""
    folders, out, raised, left = release_with(fail)
    found = []
    if len(folders) != 1:
        found.append(f"{len(folders)} download folders, not one")
    if left:
        found.append("the folder outlived release()")
    if fail is None:
        if raised is not None:
            found.append(f"release() raised {raised!r}")
        if not ("Nothing was pushed. Your next steps:" in out and "git push origin main" in out and f"target_commitish={B}" in out):
            found.append("the next steps are not printed")
        if any(str(f) in out for f in folders) or "membaton-release-" in out:
            found.append("the final message names the folder")
    else:
        if not (isinstance(raised, SystemExit) and text in str(raised.code)):
            found.append(f"the failure did not propagate as SystemExit({text!r}): {raised!r}")
        if "next steps" in out:
            found.append("next steps printed after a failure")
    return found


def main(argv):
    if argv == ["--leak-control"]:
        tempfile.TemporaryDirectory = Leaky
    elif argv:
        print(__doc__)
        return 2
    bad = 0
    for fail, text in ((None, ""), ("download", "cannot download"), ("hash", "SHA-256"), ("attestation", "attestation")):
        found = problems(fail, text)
        bad += bool(found)
        print(f"{'FAIL' if found else 'ok  '} {fail or 'success'}: {'; '.join(found)}")
    print("release folder lifetime check: " + ("FAILED" if bad else "ok"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
