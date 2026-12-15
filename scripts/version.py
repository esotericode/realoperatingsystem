"""Reserve a fresh image number per kernel build in this checkout."""
import fcntl
from pathlib import Path
import tomllib

TARGET = Path("target")
# Fresh clones have no local counter. Keep the last shared build number
# here so they cannot silently reuse the name of a published image.
LAST_SHARED_BUILD = 23


def reserve():
    version = tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]
    # Keep the counter across cargo clean. Never reuse a numbered artifact,
    # including after the local counter has been removed or restored.
    with Path(".realos-build").open("a+") as counter:
        fcntl.flock(counter, fcntl.LOCK_EX)
        counter.seek(0)
        number = max(LAST_SHARED_BUILD, int(counter.read().strip() or 0))
        while True:
            number += 1
            label = f"{version}-b{number:04d}"
            if not any(TARGET.glob(f"RealOS-v{label}.*")):
                break
        counter.seek(0)
        counter.truncate()
        counter.write(f"{number}\n")
    return label


if __name__ == "__main__":
    print(reserve())
