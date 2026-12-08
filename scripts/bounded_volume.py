"""Linux-only private tmpfs helpers for storage recovery drills."""
import errno
import os
import subprocess
import sys


def enter_mount_namespace(script, args):
    """Run the drill as the same UID inside a private user and mount namespace."""
    if os.environ.get("RAIL_DRILL_MOUNT_CHILD") == "1":
        return False
    subprocess.run(
        ["unshare", "--user", "--map-current-user", "--keep-caps", "--mount",
         "--propagation", "private", sys.executable, script, *args],
        env=dict(os.environ, RAIL_DRILL_MOUNT_CHILD="1"), check=True,
    )
    return True


def mount_tmpfs(stack, path, size_mib):
    path.mkdir()
    subprocess.run(["mount", "-n", "-t", "tmpfs", "-o", f"size={size_mib}M,mode=0700",
                    "railway-test-storage", path], check=True)
    stack.callback(subprocess.run, ["umount", "-n", path], check=True)
    capacity = os.statvfs(path)
    assert path.stat().st_dev != path.parent.stat().st_dev
    assert capacity.f_blocks * capacity.f_frsize == size_mib * 1024 * 1024


def fill_tmpfs(path, size_mib):
    filler = path / "filler"
    block = bytes(1024 * 1024)
    with filler.open("wb", buffering=0) as handle:
        try:
            for _ in range(size_mib + 1):
                handle.write(block)
        except OSError as error:
            if error.errno != errno.ENOSPC:
                raise
        else:
            raise AssertionError("fixture write did not reach ENOSPC")
    return filler
