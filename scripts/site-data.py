"""Mango's files for the Fruit Basket site (projects.ethanaldrich.net/site/fruit-basket/mango/).

usage: python scripts/site-data.py [--out target/site/mango] [--no-build] [--compat-only]
       python scripts/site-data.py --self-test

Writes, like Peach's:
- mango-win-x64-nightly.zip    the player built from HEAD by scripts/pgo-build.sh (`--profile
                               dist` with the profile trained on our own programs, as release.yml),
                               packaged as release.yml packages Windows (mango-<commit>-windows-x64/)
- mango-win-x64-nightly.zip.sha256   `sha256sum --text` format
- NIGHTLY                      build (commit), date (UTC), platform, asset
- compat.txt                   title<TAB>serial<TAB>status<TAB>notes for the launcher

It never touches the site repo or deploys: copy the files into site/fruit-basket/mango/ (or hand
the zip to the site's publish-build.sh), then build, sign and deploy there.

compat.txt. Every title row of docs/COMPAT.md (its game code in the second column) has its status
and note in STATUS below; a row without one is an error, so every row is a decision. The status
words are the launcher's: playable, in-game, menus, boots, nothing. Nothing here is playable: no
game has been finished on Mango.
"""
import argparse, datetime, hashlib, os, re, shutil, subprocess, sys, zipfile

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RANK = {"nothing": 0, "boots": 1, "menus": 2, "in-game": 3, "playable": 4}
PACKAGE_FILES = ["README.md", "LICENSE", "NOTICE", "CHANGELOG.md"]

# game code -> (title, status, note), from docs/COMPAT.md: the furthest point reached.
STATUS = {
    "GALE01": ("Super Smash Bros. Melee", "in-game", "through 1-P Mode to a match; saves to the memory card; the AX microcode's sound"),
    "GZLE01": ("The Legend of Zelda: The Wind Waker", "menus", "the title screen and its music (the Zelda microcode)"),
    "GM8E01": ("Metroid Prime", "menus", "the title screen and its music"),
    "GPIE01": ("Pikmin", "boots", "its attract mode plays in the field, with sound"),
    "GLME01": ("Luigi's Mansion", "boots", "its opening's forest scene, with sound"),
    "GFZE01": ("F-Zero GX", "boots", "its logos; stops before its title"),
}


def compat_codes(path=None):
    """The game codes of docs/COMPAT.md's title rows: `| <title> | <6-character code> | ...`."""
    path = path or os.path.join(root, "docs", "COMPAT.md")
    with open(path, encoding="utf-8") as f:
        return re.findall(r"^\| [^|]+ \| ([A-Z0-9]{6}) \|", f.read(), re.M)


def compat_rows(codes=None, status=STATUS):
    if codes is None:
        codes = compat_codes()
    missing = [c for c in codes if c not in status]
    if missing:
        sys.exit(f"no STATUS entry for {', '.join(missing)}: add one in scripts/site-data.py")
    for code, (_, st, _) in status.items():
        if st not in RANK:
            sys.exit(f"{code}: unknown status {st!r}")
    rows = [(status[c][0], c, status[c][1], status[c][2]) for c in dict.fromkeys(codes)]
    return sorted(rows, key=lambda r: (-RANK[r[2]], r[0].lower()))


def self_test():
    """The ordering, that a COMPAT row without a STATUS entry is an error, and that every STATUS
    entry is a COMPAT row."""
    status = {"AAAE01": ("A Game", "boots", "logos"), "BBBE01": ("Better Game", "in-game", "a level")}
    assert compat_rows(["AAAE01", "BBBE01", "AAAE01"], status) == [
        ("Better Game", "BBBE01", "in-game", "a level"),
        ("A Game", "AAAE01", "boots", "logos"),
    ]
    try:
        compat_rows(["CCCE01"], status)
    except SystemExit as e:
        assert "no STATUS entry for CCCE01" in str(e)
    else:
        raise AssertionError("a COMPAT row without STATUS must be an error")
    real = compat_codes()
    assert len(real) >= 6, real
    compat_rows(real)  # every real COMPAT row has its entry
    assert set(STATUS) <= set(real), f"STATUS entries not in COMPAT: {set(STATUS) - set(real)}"
    print("site-data self-test: ok")


def git(*args):
    return subprocess.run(["git", *args], cwd=root, check=True, capture_output=True, text=True).stdout.strip()


def git_bash():
    """Git's own bash on Windows (a `bash` on PATH may be WSL's, which cannot run the Windows
    toolchain); elsewhere the PATH's."""
    if os.name == "nt":
        exe = subprocess.run(["git", "--exec-path"], capture_output=True, text=True, check=True).stdout.strip()
        for cand in (os.path.join(exe, "..", "..", "..", "bin", "bash.exe"), os.path.join(exe, "..", "..", "bin", "bash.exe")):
            if os.path.exists(cand):
                return os.path.normpath(cand)
        sys.exit("site-data: no Git Bash found (scripts/pgo-build.sh needs it)")
    return shutil.which("bash") or sys.exit("site-data: no bash")


def build_zip(out, commit, build):
    if build:
        subprocess.run([git_bash(), "scripts/pgo-build.sh"], cwd=root, check=True)
    exe = os.path.join(root, "target", "pgo-use", "dist", "mango.exe")
    if not os.path.exists(exe):
        sys.exit(f"no {exe}: run without --no-build")
    pkg = f"mango-{commit}-windows-x64"
    asset = os.path.join(out, "mango-win-x64-nightly.zip")
    with zipfile.ZipFile(asset, "w", zipfile.ZIP_DEFLATED) as z:
        for f in PACKAGE_FILES:
            z.write(os.path.join(root, f), f"{pkg}/{f}")
        z.write(exe, f"{pkg}/mango.exe")
    digest = hashlib.sha256(open(asset, "rb").read()).hexdigest()
    name = os.path.basename(asset)
    with open(asset + ".sha256", "w", newline="\n") as f:
        f.write(f"{digest}  {name}\n")
    date = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")
    with open(os.path.join(out, "NIGHTLY"), "w", newline="\n") as f:
        f.write(f"build\t{commit}\ndate\t{date}\nplatform\twindows-x64\nasset\t{name}\n")
    return name, digest


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", default=os.path.join(root, "target", "site", "mango"))
    ap.add_argument("--no-build", action="store_true", help="package the existing target/pgo-use/dist/mango.exe")
    ap.add_argument("--compat-only", action="store_true", help="write compat.txt only")
    ap.add_argument("--self-test", action="store_true", help="check the compat.txt rules, write nothing")
    a = ap.parse_args()
    if a.self_test:
        return self_test()
    os.makedirs(a.out, exist_ok=True)
    rows = compat_rows()
    with open(os.path.join(a.out, "compat.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.write("title\tserial\tstatus\tnotes\n")
        for title, code, status, note in rows:
            f.write(f"{title}\t{code}\t{status}\t{note}\n")
    counts = {s: sum(r[2] == s for r in rows) for s in RANK}
    print(f"compat.txt: {len(rows)} titles " + ", ".join(f"{s} {n}" for s, n in counts.items() if n))
    if a.compat_only:
        return
    if git("status", "--porcelain", "--untracked-files=no"):
        print("warning: the working tree has changes; the nightly is not exactly HEAD", file=sys.stderr)
    commit = git("rev-parse", "--short=7", "HEAD")
    name, digest = build_zip(a.out, commit, not a.no_build)
    print(f"{name}: build {commit}, sha256 {digest}")
    print(f"written to {a.out}")


if __name__ == "__main__":
    main()
