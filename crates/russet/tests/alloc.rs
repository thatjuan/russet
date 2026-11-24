//! Reading a file whose state is cached allocates nothing: every uncompressed file of a
//! plain and an encrypted fixture is read once to fill the caches and each thread's
//! buffers, then read again while a counting allocator watches.
#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use common::{fixture, manifest};
use russet_core::device::AlignedBuf;
use russet_core::{Container, FileDevice, InodeId, Volume, unlock};

/// Counts allocations made on threads that have `COUNTING` set.
struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call is passed on to the system allocator unchanged; the counters are
// const-initialised thread locals, which never allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.get() {
            ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        }
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` above, so from the system allocator.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Reads `id` from start to end in 1 MiB requests, as the FUSE server does.
fn read_all(volume: &Volume, id: InodeId, buf: &mut [u8]) {
    let mut offset = 0;
    loop {
        let n = volume.read(id, offset, buf).unwrap();
        if n == 0 {
            break;
        }
        offset += n as u64;
    }
}

fn allocations_on_second_read(name: &str) -> u64 {
    let m = manifest(name);
    let dev = FileDevice::open(fixture(name)).unwrap();
    let container = Arc::new(Container::open(Arc::new(dev)).unwrap());
    let key = m["volume"]["passphrase"].as_str().map(|p| {
        let sb = container.volume_superblock_at(0).unwrap();
        unlock(&container, &sb, p.as_bytes(), None).unwrap()
    });
    let info = common::first_volume(&container);
    let volume = Volume::open(container, &info, key, None).unwrap();
    let files: Vec<InodeId> = m["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "file" && e["decmpfs_type"].is_null())
        .map(|e| InodeId(e["inode"].as_u64().unwrap()))
        .collect();
    assert!(files.len() > 10, "{name}: too few files to tell");
    let mut buf = AlignedBuf::zeroed(1 << 20);
    for &id in &files {
        read_all(&volume, id, &mut buf);
    }
    ALLOCATIONS.set(0);
    COUNTING.set(true);
    for &id in &files {
        read_all(&volume, id, &mut buf);
    }
    COUNTING.set(false);
    ALLOCATIONS.get()
}

#[test]
fn cached_reads_allocate_nothing() {
    for name in ["plain-ci", "enc-new"] {
        assert_eq!(allocations_on_second_read(name), 0, "{name}");
    }
}
