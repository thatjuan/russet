#!/bin/bash
# census-op.sh <op>: the guest's half of census.sh. Makes a fresh 40 MiB raw image, formats
# it with newfs_apfs, mounts it read-write and lays down the baseline below, unmounts and
# keeps a copy (before.img); then mounts it again, performs <op>, unmounts and keeps that
# (after.img). Both, and fsck_apfs output for each, go in ~/census/<op>/.
# docid-unlink-open also copies the committed checkpoint while the descriptor is open.
#
# The baseline, under the volume root:
#   .fseventsd/no_log   so that macOS keeps no event log on the volume
#   a/file              "hello\n", with attribute user.x = "v"
#   a/empty             no data
#   a/link -> file
#   a/dir/              empty
#   b/                  empty
#
# Every <op> acts on that baseline; `ops` lists them. Some add to it first: unlink-linked,
# the rename-link cases and rename-over-linked give a/file a second link, b/twin, which
# relink removes again; the large-attribute replacement and removal give a/file an 8 KiB
# user.large; write-cloned makes a/clone, a clone of a/file; the clone transitions make
# a/clone and, for the last-sharer cases, remove one name; each unlink of a special file
# makes that file, a/fifo, a/socket, a/chardev or a/blockdev; each compressed-* op makes
# a/inline and a/fork, compressed with the op's codec.
# The special-node link cases make the same nodes. Unlink and rename start with
# b/hardlink linked to the node; the last unlink starts after its original name went.
# enc-<op> performs <op> on a volume encrypted when created, with passphrase
# census-passphrase for the "disk" user, in place of the plain one newfs_apfs makes.
# Commands run through sudo, since the volume's root belongs to root.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

ops() {
	cat <<-OPS
		noop           mount and unmount, nothing else
		create         : > a/new
		mkdir          mkdir a/newdir
		symlink        ln -s file a/newlink
		write-1        1 byte at offset 0 of a/empty
		write-4k       4096 bytes at offset 0 of a/empty
		write-1m       1 MiB at offset 0 of a/empty
		truncate       truncate a/file to 2 bytes
		setxattr-small user.small = "s" on a/file (embedded)
		setxattr-large user.large = 8 KiB on a/file (a data stream)
		removexattr    remove user.x from a/file
		chmod          chmod 600 a/file
		utimens        touch -t 200001020304.05 a/file (atime and mtime)
		rename-within  mv a/file a/renamed
		rename-across  mv a/file b/file
		rename-over    mv a/file a/empty (replacing it)
		unlink         rm a/file
		unlink-linked  rm a/file, which has a second link, b/twin
		write-cloned   1 byte at offset 0 of a/clone, a clone of a/file
		write-clone-source  1 byte in the second block of a/file while a/clone exists
		write-last-sharer   write a/file after removing a/clone
		write-last-clone    write a/clone after removing a/file
		truncate-clone      shrink a/clone to 8,193 bytes
		truncate-clone-zero truncate a/clone to zero
		truncate-clone-grow grow a/clone to 16,401 bytes
		rmdir          rmdir a/dir
		link           ln a/file b/hardlink
		unlink-fifo    rm a/fifo, a FIFO
		unlink-socket  rm a/socket, a Unix-domain socket
		unlink-chardev rm a/chardev, a character device node 3, 2
		unlink-blockdev rm a/blockdev, a block device node 1, 5
		compressed-append-lzvn  append 1 byte to a/inline and a/fork, LZVN-compressed
		compressed-append-zlib  append 1 byte to a/inline and a/fork, zlib-compressed
		compressed-open-lzvn    open a/inline and a/fork for writing and close them
		compressed-truncate-same-lzvn  truncate a/inline and a/fork to their sizes
		compressed-truncate-zero-lzvn  truncate a/inline and a/fork to 0, LZVN
		compressed-truncate-zero-zlib  truncate a/inline and a/fork to 0, zlib
		rename-link-primary mv a/file a/moved, a/file having a second link, b/twin
		rename-link-other   mv b/twin b/moved, the second link of a/file
		rename-over-linked  mv a/empty b/twin, replacing the second link of a/file
		relink         ln a/file b/again, after b/twin was linked and removed
		setxattr-replace-large replace an 8 KiB user.large on a/file with 12 KiB
		setxattr-embedded-large replace the embedded user.x on a/file with 8 KiB
		removexattr-large remove an 8 KiB user.large from a/file
		mkfifo         mkfifo a/newfifo
		mknod-chardev  mknod a/newchar c 3 2, a character device node
		mknod-blockdev mknod a/newblock b 1 5, a block device node
		socket         bind a Unix-domain socket at a/newsocket
		docid-set      chflags UF_TRACKED a/file, which gives it a document id
		docid-rename-over    mv a/new a/file, replacing a/file, which has a document id
		docid-rename-source  mv a/file a/empty, a/file having a document id
		docid-rename-both    mv a/file a/empty, both having document ids
		docid-rename-both-linked  rename a/empty over a/file, both tracked and a/file linked at b/twin
		docid-rename-dir    rename tracked a/dir over untracked a/newdir
		docid-rename-dir-over  rename untracked a/newdir over tracked a/dir
		docid-rename-dir-within  rename tracked a/dir to unused a/renamed
		docid-rename-dir-both  rename tracked a/dir over tracked a/newdir
		docid-swap     renamex_np(a/new, a/file, RENAME_SWAP), a/file having a document id
		docid-replace  NSFileManager replaceItemAtURL a/file with a/new, a/file having a document id
		docid-rename-linked  mv a/new a/file, a/file having a document id and a second link, b/twin
		docid-rename-open    mv a/new a/file, a/file having a document id and held open
		docid-unlink   rm a/file, which has a document id
		docid-unlink-linked  unlink tracked a/file, which also has the name b/twin
		docid-unlink-open  unlink tracked a/file with an open descriptor, then close it
		docid-two      chflags UF_TRACKED a/empty, a/file having a document id already
		enc-create     : > a/new, on an encrypted volume
		enc-mkfifo     mkfifo a/newfifo, on an encrypted volume
		enc-mknod-chardev  mknod a/newchar c 3 2, on an encrypted volume
		enc-mknod-blockdev mknod a/newblock b 1 5, on an encrypted volume
		enc-socket     bind a Unix-domain socket at a/newsocket, on an encrypted volume
		enc-unlink-fifo rm a/fifo, a FIFO, on an encrypted volume
		enc-docid-set  chflags UF_TRACKED a/file, on an encrypted volume
		enc-docid-rename-over    mv a/new a/file, a/file having a document id, on an encrypted volume
		enc-docid-rename-linked  as docid-rename-linked, on an encrypted volume
		enc-docid-unlink rm a/file, which has a document id, on an encrypted volume
		enc-docid-rename-both-linked  as docid-rename-both-linked, on an encrypted volume
		enc-docid-rename-dir  as docid-rename-dir, on an encrypted volume
		enc-docid-rename-dir-over  as docid-rename-dir-over, on an encrypted volume
		enc-docid-rename-dir-within  as docid-rename-dir-within, on an encrypted volume
		enc-docid-rename-dir-both  as docid-rename-dir-both, on an encrypted volume
		enc-docid-unlink-linked  as docid-unlink-linked, on an encrypted volume
		enc-docid-unlink-open  as docid-unlink-open, on an encrypted volume
	OPS
	local prefix kind
	for prefix in "" enc-; do
		for kind in fifo socket chardev blockdev; do
			printf '%s\n' \
				"${prefix}link-$kind ln a/$kind b/hardlink" \
				"${prefix}unlink-linked-$kind rm a/$kind, leaving b/hardlink" \
				"${prefix}unlink-last-$kind rm b/hardlink, the last name of a/$kind" \
				"${prefix}rename-link-$kind mv a/$kind a/moved, leaving b/hardlink"
		done
	done
}

[[ $# -eq 1 ]] || { echo "usage: census-op.sh <op>, one of:" >&2; ops >&2; exit 2; }
name=$1
ops | awk '{ print $1 }' | grep -qx -- "$name" || { echo "census-op.sh: unknown op $name" >&2; ops >&2; exit 2; }
# The op itself, and the passphrase of an encrypted volume ("" for a plain one).
op=${name#enc-}
passphrase=""
[[ $op == "$name" ]] || passphrase=census-passphrase

# Random bytes for writes, so nothing compresses them.
bytes() { head -c "$1" /dev/urandom; }

perform() {
	local m=$1
	case $op in
	noop) ;;
	create) sudo sh -c ': > "$1/a/new"' _ "$m" ;;
	mkdir) sudo mkdir "$m/a/newdir" ;;
	symlink) sudo ln -s file "$m/a/newlink" ;;
	write-1) bytes 1 | sudo dd of="$m/a/empty" conv=notrunc status=none ;;
	write-4k) bytes 4096 | sudo dd of="$m/a/empty" conv=notrunc status=none ;;
	write-1m) bytes 1048576 | sudo dd of="$m/a/empty" bs=1048576 conv=notrunc status=none ;;
	truncate) sudo /usr/bin/python3 -c 'import os, sys; os.truncate(sys.argv[1], 2)' "$m/a/file" ;;
	setxattr-small) sudo xattr -w user.small s "$m/a/file" ;;
	setxattr-large) sudo xattr -wx user.large "$(bytes 8192 | xxd -p | tr -d '\n')" "$m/a/file" ;;
	removexattr) sudo xattr -d user.x "$m/a/file" ;;
	chmod) sudo chmod 600 "$m/a/file" ;;
	utimens) sudo env TZ=UTC touch -t 200001020304.05 "$m/a/file" ;;
	rename-within) sudo mv "$m/a/file" "$m/a/renamed" ;;
	rename-across) sudo mv "$m/a/file" "$m/b/file" ;;
	rename-over) sudo mv -f "$m/a/file" "$m/a/empty" ;;
	unlink | unlink-linked) sudo rm "$m/a/file" ;;
	write-cloned) bytes 1 | sudo dd of="$m/a/clone" conv=notrunc status=none ;;
	write-clone-source | write-last-sharer) printf Q | sudo dd of="$m/a/file" bs=1 seek=4097 conv=notrunc status=none ;;
	write-last-clone) printf Q | sudo dd of="$m/a/clone" bs=1 seek=4097 conv=notrunc status=none ;;
	truncate-clone | truncate-clone-zero | truncate-clone-grow)
		local size=8193
		case $op in
		truncate-clone-zero) size=0 ;;
		truncate-clone-grow) size=16401 ;;
		esac
		sudo /usr/bin/python3 -c 'import os, sys; os.truncate(sys.argv[1], int(sys.argv[2]))' "$m/a/clone" "$size" ;;
	rmdir) sudo rmdir "$m/a/dir" ;;
	link) sudo ln "$m/a/file" "$m/b/hardlink" ;;
	link-*) sudo ln "$m/a/${op#link-}" "$m/b/hardlink" ;;
	unlink-linked-*) sudo rm "$m/a/${op#unlink-linked-}" ;;
	unlink-last-*) sudo rm "$m/b/hardlink" ;;
	unlink-*) sudo rm "$m/a/${op#unlink-}" ;;
	compressed-*)
		sudo /usr/bin/python3 - "$op" "$m/a/inline" "$m/a/fork" <<-'PY'
			import os, sys
			op, paths = sys.argv[1], sys.argv[2:]
			for path in paths:
			    if op.startswith("compressed-append"):
			        with open(path, "ab") as f:
			            f.write(b"!")
			    elif op.startswith("compressed-open"):
			        os.close(os.open(path, os.O_RDWR))
			    elif op.startswith("compressed-truncate-same"):
			        os.truncate(path, os.stat(path).st_size)
			    elif op.startswith("compressed-truncate-zero"):
			        os.truncate(path, 0)
		PY
		;;
	rename-link-primary) sudo mv "$m/a/file" "$m/a/moved" ;;
	rename-link-other) sudo mv "$m/b/twin" "$m/b/moved" ;;
	rename-link-*) sudo mv "$m/a/${op#rename-link-}" "$m/a/moved" ;;
	rename-over-linked) sudo mv -f "$m/a/empty" "$m/b/twin" ;;
	relink) sudo ln "$m/a/file" "$m/b/again" ;;
	setxattr-replace-large) sudo xattr -wx user.large "$(bytes 12288 | xxd -p | tr -d '\n')" "$m/a/file" ;;
	setxattr-embedded-large) sudo xattr -wx user.x "$(bytes 8192 | xxd -p | tr -d '\n')" "$m/a/file" ;;
	removexattr-large) sudo xattr -d user.large "$m/a/file" ;;
	mkfifo) sudo mkfifo "$m/a/newfifo" ;;
	docid-set) tracked "$m/a/file" ;;
	docid-two) tracked "$m/a/empty" ;;
	docid-unlink | docid-unlink-linked) sudo rm "$m/a/file" ;;
	docid-unlink-open)
		# Clone the backing image at a committed checkpoint while the file is still open.
		sudo /usr/bin/python3 - "$m/a/file" "$image" "$out/open.img" <<-'PY'
			import fcntl, os, subprocess, sys
			path, image, copy = sys.argv[1:]
			with open(path, "rb") as file:
			    os.unlink(path)
			    assert file.read() == b"hello\n"
			    fcntl.fcntl(file, fcntl.F_FULLFSYNC)
			    subprocess.run(["cp", "-c", image, copy], check=True)
		PY
		;;
	docid-rename-over | docid-rename-linked) sudo mv -f "$m/a/new" "$m/a/file" ;;
	docid-rename-source | docid-rename-both) sudo mv -f "$m/a/file" "$m/a/empty" ;;
	docid-rename-both-linked) sudo mv -f "$m/a/empty" "$m/a/file" ;;
	docid-rename-dir | docid-rename-dir-over | docid-rename-dir-within | docid-rename-dir-both)
		local from=dir to=newdir
		case $op in
		docid-rename-dir-over) from=newdir to=dir ;;
		docid-rename-dir-within) to=renamed ;;
		esac
		# mv would move the source inside an existing directory instead.
		sudo /usr/bin/python3 -c 'import os, sys; os.rename(*sys.argv[1:])' "$m/a/$from" "$m/a/$to"
		;;
	docid-rename-open)
		# Holds a/file open across the rename, as an editor with the document open does.
		sudo /usr/bin/python3 -c 'import os, sys; fd = os.open(sys.argv[2], os.O_RDONLY); os.rename(sys.argv[1], sys.argv[2]); os.close(fd)' "$m/a/new" "$m/a/file"
		;;
	docid-swap)
		sudo /usr/bin/python3 -c 'import ctypes, sys; libc = ctypes.CDLL(None, use_errno=True); rc = libc.renamex_np(sys.argv[1].encode(), sys.argv[2].encode(), 2); sys.exit(ctypes.get_errno() if rc else 0)' "$m/a/new" "$m/a/file"
		;;
	docid-replace)
		sudo osascript -l JavaScript -e '
			ObjC.import("Foundation");
			function run(argv) {
				const url = (p) => $.NSURL.fileURLWithPath(p);
				const err = Ref();
				const ok = $.NSFileManager.defaultManager.replaceItemAtURLWithItemAtURLBackupItemNameOptionsResultingItemURLError(
					url(argv[0]), url(argv[1]), $(), 0, $(), err);
				if (!ok) throw new Error("replaceItemAtURL failed");
			}' "$m/a/file" "$m/a/new"
		;;
	mknod-chardev) sudo mknod "$m/a/newchar" c 3 2 ;;
	mknod-blockdev) sudo mknod "$m/a/newblock" b 1 5 ;;
	socket)
		sudo /usr/bin/python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$m/a/newsocket"
		;;
	esac
}

# compressed <mount point> <lzvn|zlib>: a/inline, 3 KiB of text whose compressed form fits
# in com.apple.decmpfs, and a/fork, 200 KiB of text compressed into a resource fork, made
# with `aa extract -afsc` as the compressed fixture's are.
compressed() {
	local tmp
	tmp=$(mktemp -d)
	/usr/bin/python3 - "$tmp/src" <<-'PY'
		import os, sys
		os.makedirs(sys.argv[1])
		words = [b"apfs", b"census", b"compressed", b"inline", b"fork", b"text", b"russet", b"block"]
		for name, size in (("inline", 3072), ("fork", 204800)):
		    out, i = bytearray(), 0
		    while len(out) < size:
		        out += words[(i * 7 + i // 5) % len(words)] + (b"\n" if i % 11 == 10 else b" ")
		        i += 1
		    open(os.path.join(sys.argv[1], name), "wb").write(out[:size])
	PY
	aa archive -d "$tmp/src" -o "$tmp/src.aar"
	sudo aa extract -i "$tmp/src.aar" -d "$1/a" -afsc "$2" -afsc-all
	rm -rf "$tmp"
}

# tracked <path>: set UF_TRACKED (0x40), which makes APFS assign a document id.
tracked() {
	sudo /usr/bin/python3 -c 'import os, sys; p = sys.argv[1]; os.chflags(p, os.stat(p).st_flags | 0x40)' "$1"
}

baseline() {
	local m=$1
	sudo sh -c '
		cd "$1"
		mkdir -p .fseventsd a/dir b
		: > .fseventsd/no_log
		printf "hello\n" > a/file
		: > a/empty
		ln -s file a/link
		xattr -w user.x v a/file' _ "$m"
	case $op in
	unlink-linked | rename-link-primary | rename-link-other | rename-over-linked) sudo ln "$m/a/file" "$m/b/twin" ;;
	relink) sudo ln "$m/a/file" "$m/b/twin" && sudo rm "$m/b/twin" ;;
	setxattr-replace-large | removexattr-large)
		sudo xattr -wx user.large "$(bytes 8192 | xxd -p | tr -d '\n')" "$m/a/file" ;;
	write-cloned) sudo cp -c "$m/a/file" "$m/a/clone" ;;
	compressed-*) compressed "$m" "${op##*-}" ;;
	docid-rename-over | docid-swap | docid-replace | docid-rename-linked | docid-rename-open)
		tracked "$m/a/file"
		sudo sh -c 'printf "new\n" > "$1/a/new"' _ "$m"
		if [[ $op == docid-rename-linked ]]; then sudo ln "$m/a/file" "$m/b/twin"; fi
		;;
	docid-rename-source | docid-unlink | docid-unlink-open | docid-two) tracked "$m/a/file" ;;
	docid-rename-both) tracked "$m/a/file" && tracked "$m/a/empty" ;;
	docid-rename-both-linked | docid-unlink-linked)
		tracked "$m/a/file"
		sudo ln "$m/a/file" "$m/b/twin"
		if [[ $op == docid-rename-both-linked ]]; then tracked "$m/a/empty"; fi
		;;
	docid-rename-dir | docid-rename-dir-over | docid-rename-dir-within | docid-rename-dir-both)
		tracked "$m/a/dir"
		if [[ $op != docid-rename-dir-within ]]; then sudo mkdir "$m/a/newdir"; fi
		if [[ $op == docid-rename-dir-both ]]; then tracked "$m/a/newdir"; fi
		;;
	write-clone-source | write-last-sharer | write-last-clone | truncate-clone | truncate-clone-zero | truncate-clone-grow)
		bytes 12401 | sudo dd of="$m/a/file" bs=4096 status=none
		sudo cp -c "$m/a/file" "$m/a/clone"
		case $op in
		write-last-sharer) sudo rm "$m/a/clone" ;;
		write-last-clone) sudo rm "$m/a/file" ;;
		esac ;;
	esac
	case $op in
	unlink-* | link-* | rename-link-*) ;;
	*) return 0 ;;
	esac
	local kind=${op##*-}
	case $kind in
	fifo) sudo mkfifo "$m/a/fifo" ;;
	socket)
		sudo /usr/bin/python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$m/a/socket"
		;;
	chardev) sudo mknod "$m/a/chardev" c 3 2 ;;
	blockdev) sudo mknod "$m/a/blockdev" b 1 5 ;;
	*) return 0 ;;
	esac
	case $op in
	unlink-linked-* | unlink-last-* | rename-link-*) sudo ln "$m/a/$kind" "$m/b/hardlink" ;;
	esac
	if [[ $op == unlink-last-* ]]; then sudo rm "$m/a/$kind"; fi
}

out=$HOME/census/$name
rm -rf "$out"
mkdir -p "$out"
image=$out/image.img
trap '"$here/detach.sh" "$image"' EXIT

# A sparse raw file, formatted whole, so the container starts at byte 0.
truncate -s 40m "$image" 2>/dev/null || mkfile -n 40m "$image"
disk=$(hdiutil attach -nobrowse -nomount -imagekey diskimage-class=CRawDiskImage "$image" 2> >(grep -v 'is deprecated' >&2) | awk 'NR == 1 { print $1 }')
sudo newfs_apfs -v Census "$disk" >/dev/null
"$here/detach.sh" "$image"
if [[ -n $passphrase ]]; then
	# Replace the plain volume with one encrypted when created, as the fixtures' enc-new is.
	container=$("$here/attach.sh" "$image")
	sudo diskutil apfs deleteVolume "${container}s1" >/dev/null
	sudo diskutil apfs addVolume "$container" APFS Census -passphrase "$passphrase" -nomount >/dev/null
	"$here/detach.sh" "$image"
fi

# unlock <volume>: unlock an encrypted volume without mounting it. macOS keeps the
# passphrase addVolume was given and unlocks the volume itself on attach, which is no error.
unlock() {
	local err
	err=$(diskutil apfs unlockVolume "$1" -user disk -passphrase "$passphrase" -nomount 2>&1 >/dev/null) ||
		grep -q "is not locked" <<<"$err" || { echo "$err" >&2; return 1; }
}

# check <name>: run fsck_apfs on a captured checkpoint without mounting it.
check() {
	local container checkpoint="$out/$1.img"
	container=$("$here/attach.sh" "$checkpoint")
	[[ -z $passphrase ]] || unlock "${container}s1"
	local status=0
	"$here/fsck.sh" "$container" >"$out/$1.fsck.txt" 2>&1 || status=$?
	"$here/detach.sh" "$checkpoint"
	if [[ $status != 0 ]]; then
		cat "$out/$1.fsck.txt" >&2
		return "$status"
	fi
}

# step <name> <function>: mount, run the function on the mount point, unmount, keep a copy.
step() {
	local container mnt
	container=$("$here/attach.sh" "$image")
	[[ -z $passphrase ]] || unlock "${container}s1"
	mnt=$("$here/mount.sh" -w "${container}s1")
	"$2" "$mnt"
	sync
	"$here/detach.sh" "$image"
	cp -c "$image" "$out/$1.img"
	check "$1"
}
step before baseline
step after perform
if [[ $op == docid-unlink-open ]]; then check open; fi
rm "$image"
echo "$out"
