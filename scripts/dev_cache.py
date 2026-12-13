"""One private compact build workspace per repository, across Git worktrees."""
import hashlib
import os
import subprocess
from pathlib import Path


def compact_workspace():
    common = subprocess.check_output(["git", "rev-parse", "--git-common-dir"]).rstrip(b"\n")
    key = hashlib.sha256(os.path.realpath(common)).hexdigest()[:16]
    return Path.home() / ".cache" / "roll-dev" / key / "compact"
