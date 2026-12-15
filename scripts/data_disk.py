"""Select a regular data image, never a host device or the boot image."""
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


if __name__ == "__main__":
    try:
        print(data_image(Path(sys.argv[1]), Path(sys.argv[2]),
                         os.environ.get("REALOS_CREATE_DISK") == "1"))
    except (OSError, ValueError) as error:
        sys.exit(f"Data disk unavailable: {error}")
