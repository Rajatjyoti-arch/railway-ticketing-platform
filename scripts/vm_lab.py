"""Build and run disposable Linux guests with QEMU user networking."""

import contextlib
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import time
from urllib.parse import urlsplit, urlunsplit


HOST = "10.0.2.2"

BOOT = """#!/bin/sh
set -eu
export PATH=/bin:/usr/bin LD_LIBRARY_PATH=/usr/lib LANG=C
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
mkdir -p /dev/shm
mount -t tmpfs tmpfs /dev/shm
insmod /e1000.ko
ip link set lo up
ip link set eth0 up
ip addr add 10.0.2.15/24 dev eth0
ip route add default via 10.0.2.2
for attempt in $(seq 1 50); do
    [ "$(cat /sys/class/net/eth0/carrier)" = 1 ] && break
    sleep 0.1
done
[ "$(cat /sys/class/net/eth0/carrier)" = 1 ]
"""


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def guest_url(url):
    """Address a loopback TCP service from a guest without changing credentials."""
    parsed = urlsplit(url)
    if parsed.hostname not in ("127.0.0.1", "localhost") or "host=" in parsed.query:
        raise ValueError("Guests require a loopback TCP URL with no socket override")
    credentials, marker, address = parsed.netloc.rpartition("@")
    netloc = credentials + marker + address.replace(parsed.hostname, HOST, 1)
    return urlunsplit(parsed._replace(netloc=netloc))


class Guest:
    def __init__(self, directory, name):
        self.name = name
        self.root = directory / name
        self.image = directory / (name + ".cpio")
        self.log = directory / (name + ".log")
        for path in ("bin", "dev/shm", "proc", "sys", "tmp", "etc", "usr/bin"):
            (self.root / path).mkdir(parents=True, exist_ok=True)
        self.put(Path(os.environ["RAIL_VM_BUSYBOX"]), "/bin/busybox")
        (self.root / "bin/sh").symlink_to("busybox")
        for link in ("lib", "lib64"):
            (self.root / link).symlink_to("usr/lib")
        (self.root / "etc/passwd").write_text("root:x:0:0:root:/root:/bin/sh\nrailway:x:1000:1000:railway:/tmp:/bin/sh\n")
        (self.root / "etc/group").write_text("root:x:0:\nrailway:x:1000:\n")
        module = subprocess.check_output(["modinfo", "-n", "e1000"], text=True).strip()
        if module.endswith(".zst"):
            with (self.root / "e1000.ko").open("wb") as output:
                subprocess.run(["zstd", "-dc", module], stdout=output, check=True)
        elif module.endswith(".ko"):
            self.put(Path(module), "/e1000.ko")
        else:
            raise ValueError("Expected the running kernel's e1000 module as .ko or .ko.zst")

    def put(self, source, target):
        path = self.root / target.lstrip("/")
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, path)
        path.chmod(source.stat().st_mode & 0o777)

    def program(self, source, target=None):
        """Copy a locally installed, trusted executable and its linked libraries."""
        self.put(source, target or "/usr/bin/" + source.name)
        result = subprocess.run(["ldd", source], text=True, capture_output=True)
        if "not a dynamic executable" in result.stderr or "statically linked" in result.stdout:
            return
        result.check_returncode()
        if "not found" in result.stdout:
            raise RuntimeError(f"Missing libraries for {source}: {result.stdout}")
        for line in result.stdout.splitlines():
            match = re.search(r"(?:=>\s+)?(/\S+)\s+\(", line)
            if match:
                library = Path(match[1])
                self.put(library, "/usr/lib/" + library.name)

    @contextlib.contextmanager
    def run(self, workload, *, forward="", memory=384, disk=None):
        init = self.root / "init"
        init.write_text(BOOT + "hostname " + self.name + "\n" + workload)
        init.chmod(0o755)
        files = b"\0".join(os.fsencode(str(p.relative_to(self.root))) for p in sorted(self.root.rglob("*"))) + b"\0"
        with self.image.open("wb") as image:
            subprocess.run(["cpio", "--null", "--quiet", "-o", "-H", "newc", "--owner=0:0"],
                           cwd=self.root, input=files, stdout=image, check=True)
        kernel = os.environ.get("RAIL_VM_KERNEL", f"/usr/lib/modules/{os.uname().release}/vmlinuz")
        accel = os.environ.get("RAIL_VM_ACCEL", "kvm")
        command = ["qemu-system-x86_64", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max",
                   "-m", str(memory), "-smp", "2", "-display", "none", "-monitor", "none",
                   "-serial", "stdio", "-no-reboot", "-kernel", kernel, "-initrd", str(self.image),
                   "-append", "console=ttyS0 rdinit=/init loglevel=3 net.ifnames=0 panic=1",
                   "-nic", "user,model=e1000" + forward]
        if disk is not None:
            command.extend(["-drive", f"file={disk},format=raw,if=virtio,cache=none"])
        with self.log.open("wb") as log:
            process = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT)
            try:
                yield process
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()

    def wait(self, process, ready, timeout=30):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and process.poll() is None:
            if ready():
                return
            time.sleep(.1)
        raise RuntimeError(f"{self.name} did not become ready:\n{self.log.read_text(errors='replace')[-3500:]}")
