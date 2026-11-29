"""Compare the stable versions used for automatic package releases."""

import re


def stable_version(version):
    if re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", version):
        return tuple(map(int, version.split(".")))
    return None


def stable_version_bump(previous, current):
    candidate = stable_version(current)
    previous_core, prerelease, _ = previous.split("+", 1)[0].partition("-")
    base = stable_version(previous_core)
    if candidate is not None and base is not None:
        if candidate > base or (candidate == base and prerelease):
            return current
    return None
