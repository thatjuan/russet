#!/bin/bash
# Test data: src-a repeats the 2026-11-27 tree; src-b is about 20 GiB of mixed files.
set -eu
cd ~/rc3; rm -rf src-a src-b
mkdir -p src-a/small src-a/nested/a/b/c src-a/large
for i in $(seq 1 3000); do d=src-a/small; [ $((i%4)) = 0 ] && d=src-a/nested/a/b/c; head -c $(( (RANDOM % 64 + 1) * 1024 + RANDOM % 1000 )) /dev/urandom > $d/f$i.bin; done
for i in 1 2 3 4 5 6 7 8; do echo text file $i > src-a/note-$i.txt; done
head -c 1073741824 /dev/urandom > src-a/large/one-gib.bin
head -c 1073741824 /dev/urandom > src-a/large/one-gib-b.bin
head -c 3221225472 /dev/urandom > src-a/large/three-gib.bin
head -c 104857600 /dev/urandom > src-a/large/hundred-mib.bin
mkdir -p src-b/docs src-b/media src-b/big
for d in $(seq 1 40); do mkdir -p src-b/docs/d$d; for i in $(seq 1 250); do head -c $(( (RANDOM % 256 + 1) * 1024 )) /dev/urandom > src-b/docs/d$d/f$i.dat; done; done
for i in $(seq 1 200); do head -c $(( (RANDOM % 64 + 1) * 1048576 )) /dev/urandom > src-b/media/m$i.bin; done
head -c 4294967296 /dev/urandom > src-b/big/four-gib.bin
head -c 2147483648 /dev/urandom > src-b/big/two-gib.bin
(cd src-a && find . -type f -print0 | sort -z | xargs -0 sha256sum) > logs/src-a.sha256
(cd src-b && find . -type f -print0 | sort -z | xargs -0 sha256sum) > logs/src-b.sha256
du -sh src-a src-b; find src-a -type f | wc -l; find src-b -type f | wc -l
