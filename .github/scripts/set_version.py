"""Writes the version into every file that contains it.

python .github/scripts/set_version.py client 1.0.2
python .github/scripts/set_version.py server 1.0.2

The server version is what installed clients compare themselves with: as soon as
it is on main, users of an older client are told to update.
"""
import pathlib, re, sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
CLIENT = "LeagueBuilds_tauri_client/"
NUMBER = r"\d+\.\d+\.\d+"

# file, text before the version, how often it has to be there
FILES = {
    "client": [
        (CLIENT + "package.json", r'\A\{\s*"name": "[^"]+",\s*(?:"private": \w+,\s*)?"version": "', 1),
        (CLIENT + "package-lock.json", r'"name": "leaguebuilds[^"]*",\s*"version": "', 2),
        (CLIENT + "src-tauri/tauri.conf.json", r'"version": "', 1),
        (CLIENT + "src-tauri/Cargo.toml", r'\A\[package\]\s*name = "[^"]+"\s*version = "', 1),
        (CLIENT + "src-tauri/Cargo.lock", r'name = "leaguebuilds_tauri_client"\s*version = "', 1),
    ],
    "server": [("LeagueBuilds_server/src/version.py", r'version = "V', 1)],
}


def set_version(part, version):
    if not re.fullmatch(NUMBER, version):
        sys.exit(f"Invalid version '{version}', expected X.Y.Z")
    for name, before, count in FILES[part]:
        path = ROOT / name
        old = path.read_bytes().decode("utf-8")
        new, found = re.subn(f'({before}){NUMBER}(?=")', rf"\g<1>{version}", old)
        if found != count:
            sys.exit(f"{name}: found the version {found} times, expected {count}")
        path.write_bytes(new.encode("utf-8"))
        print(f"{name}: {version}")


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in FILES:
        sys.exit(__doc__)
    set_version(sys.argv[1], sys.argv[2])
