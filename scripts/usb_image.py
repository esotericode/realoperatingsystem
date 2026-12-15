"""Build a GPT/FAT32 UEFI image in a new regular file, without device access."""
from pathlib import Path
import subprocess
import tempfile

TARGET = Path("target")
OUTPUT = TARGET / "realos-usb.img"
START = 2048
SECTORS = 128 * 2048
SIZE = SECTORS - 2 * START
ESP = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"


def build():
    source = (TARGET / "realos.img").resolve(strict=True)
    version = source.stem.removeprefix("RealOS-v")
    if source.stem == version:
        raise ValueError("Use make usb-image to build a numbered image")
    output = source.with_suffix(".raw")
    with tempfile.TemporaryDirectory(dir=TARGET) as staging:
        root = Path(staging)
        image = root / OUTPUT.name
        with image.open("xb") as out:
            out.truncate(SECTORS * 512)
        layout = f"label: gpt\n\nstart={START},size={SIZE},type={ESP},name=RealOS\n"
        subprocess.run(["sfdisk", "--no-reread", "--no-tell-kernel", image],
                       input=layout, text=True, check=True)
        subprocess.run(["sfdisk", "--verify", image], check=True)

        # Reuse the default image's exact kernel, verified EFI loader and notices.
        subprocess.run(["mcopy", "-s", "-i", source,
                        "::/EFI", "::/licenses", "::/realos.elf", root], check=True)
        volume = f"{image}@@{START * 512}"
        subprocess.run(["mformat", "-i", volume, "-F", "-T", str(SIZE),
                        "-H", str(START), "-v", "REALOS", "::"], check=True)
        subprocess.run(["mcopy", "-s", "-i", volume, root / "EFI", root / "licenses",
                        root / "realos.elf", "::/"], check=True)
        config = root / "limine.conf"
        config.write_text(Path("kernel/usb.conf").read_text().replace("@VERSION@", version))
        subprocess.run(["mcopy", "-i", volume, config, "::/limine.conf"], check=True)
        # Hard-link without clobbering any prior numbered USB image.
        output.hardlink_to(image)
        latest = root / "current"
        latest.symlink_to(output.name)
        latest.replace(OUTPUT)
    print(f"USB image     {output}")


if __name__ == "__main__":
    build()
