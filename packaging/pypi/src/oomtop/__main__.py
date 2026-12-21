"""``python -m oomtop …`` runs the bundled binary (replaces this process; exit code passes through)."""

import os
import sys

from oomtop import find_oomtop_bin


def main() -> None:
    binary = find_oomtop_bin()
    if sys.platform == "win32":
        import subprocess

        raise SystemExit(subprocess.call([binary, *sys.argv[1:]]))
    os.execv(binary, [binary, *sys.argv[1:]])


if __name__ == "__main__":
    main()
