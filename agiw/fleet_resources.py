"""Use checkout manifests when available and package data in an install."""

from pathlib import Path


def pilot_data(path: Path) -> Path:
    root = path.parent.parent
    for candidate in (path, root / "bundle_nisi.py", root / "pyproject.toml"):
        try:
            candidate.lstat()
        except FileNotFoundError:
            continue
        except OSError:
            # Let the reader report an inaccessible checkout.
            return path
        return path
    return Path(__file__).with_name(path.name)
