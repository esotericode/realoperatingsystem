"""Select regular image files for the data disk and a read-only drive,
never a host device, and never the boot image as the writable data disk."""
import os
import sys
from pathlib import Path


def data_image(path, boot, create=False):
    # Absolute paths keep QEMU from treating a name as a protocol. A comma
    # starts another -drive option and the shell strips trailing newlines.
    path = path.resolve()
    if any(c in str(path) for c in ",\n\r"):
        raise ValueError("Choose a data image path without commas or line breaks")
    if create and not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as image:
            image.truncate(64 << 20)
    if not path.is_file() or path.stat().st_size % 4096:
        raise ValueError("The data disk must be a regular file sized in whole 4 KiB blocks")
    for image in (boot, Path("target/realos.img"), Path("target/realos-usb.img")):
        if image.exists() and path.samefile(image):
            raise ValueError("The boot image cannot be the writable data disk")
    return path


def drive_image(path, disk=None):
    """An image for RealOS to read. The launcher also has QEMU refuse
    writes to it, so attaching the boot or USB image itself is safe."""
    path = path.resolve()
    if any(c in str(path) for c in ",\n\r"):
        raise ValueError("Choose a drive image path without commas or line breaks")
    if not path.is_file() or path.stat().st_size == 0 or path.stat().st_size % 512:
        raise ValueError("The drive must be a regular file sized in whole 512-byte sectors")
    if disk and Path(disk).exists() and path.samefile(disk):
        raise ValueError("The data disk cannot also be the read-only drive")
    return path


if __name__ == "__main__":
    try:
        if sys.argv[1] == "--drive":
            print(drive_image(Path(sys.argv[2]), sys.argv[3] if len(sys.argv) > 3 else None))
        else:
            print(data_image(Path(sys.argv[1]), Path(sys.argv[2]),
                             os.environ.get("REALOS_CREATE_DISK") == "1"))
    except (OSError, ValueError) as error:
        kind = "Drive" if sys.argv[1] == "--drive" else "Data disk"
        sys.exit(f"{kind} unavailable: {error}")
