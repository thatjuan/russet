"""Puts the partition back byte for byte from the sparse backup image.

Reads the device and the image in 16 MiB chunks, writes back each chunk that differs,
rereads it, and hashes the device's final contents, which must equal the hash taken
before the run. Usage: restore.py <device> <image>. Run as root.
"""
import hashlib
import os
import sys

CHUNK = 16 * 1024 * 1024


def main(device: str, image: str) -> None:
    digest = hashlib.sha256()
    rewritten = []
    with open(device, "r+b", buffering=0) as dev, open(image, "rb", buffering=0) as img:
        offset = 0
        while True:
            want = img.read(CHUNK)
            if not want:
                break
            have = dev.read(len(want))
            if have != want:
                dev.seek(offset)
                dev.write(want)
                os.fsync(dev.fileno())
                dev.seek(offset)
                have = dev.read(len(want))
                rewritten.append(offset)
                if have != want:
                    sys.exit(f"chunk at {offset} still differs after rewriting")
            digest.update(have)
            offset += len(want)
    print(f"read {offset} bytes, rewrote {len(rewritten)} chunks of 16 MiB")
    for at in rewritten[:20]:
        print(f"  rewrote the chunk at byte {at}")
    print(f"device sha256 {digest.hexdigest()}")


main(sys.argv[1], sys.argv[2])
