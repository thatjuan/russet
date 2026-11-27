use std::collections::BTreeSet;
use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use russet_core::ondisk::OmapPhys;
use russet_core::ondisk::checkpoint::{CheckpointMap, CheckpointMapping, MAP_LAST};
use russet_core::ondisk::object::{OBJ_PHYSICAL, TYPE_CHECKPOINT_MAP};
use russet_core::ondisk::snapshot::TYPE_SPACEMAN;
use russet_core::ondisk::spaceman::{
    CI_COUNT_MASK, ChunkInfo, ChunkInfoBlock, TYPE_SPACEMAN_FREE_QUEUE, ZONES_LEN, ZONES_OFFSET,
};
use russet_core::ondisk::volume::FS_UNENCRYPTED;
use russet_core::{FileDevice, MemDevice, VolumeKey, WritableDevice, check, unlock};
use serde_json::Value;
use zerocopy::{FromBytes, IntoBytes};

use super::*;
use crate::device::tests::Rng;

const PLAIN: &[u8] = include_bytes!("../../../../fixtures/out/plain-ci.img.gz");
const SMALL: &[u8] = include_bytes!("../../../../fixtures/out/plain-cs.img.gz");
const MULTI: &[u8] = include_bytes!("../../../../fixtures/out/multi.img.gz");

fn fixture(compressed: &[u8]) -> (Arc<MemDevice>, Container) {
    let size = u32::from_le_bytes(*compressed.last_chunk::<4>().unwrap());
    let mut image = Vec::with_capacity(size as usize);
    GzDecoder::new(compressed).read_to_end(&mut image).unwrap();
    let device = Arc::new(MemDevice::new(image));
    let container = Container::open(device.clone()).unwrap();
    (device, container)
}

#[test]
fn allocations_skip_queued_fixed_and_already_reserved_blocks() {
    let (_, container) = fixture(PLAIN);
    for seed in [0x13, 0x210, 0x4a18, 0xa010] {
        let mut a = Allocator::load(&container).unwrap();
        let mut rng = Rng(seed);
        let mut taken = BTreeSet::new();
        assert!(!a.queued_main.is_empty());
        assert!(!a.pool.queue.entries.is_empty());
        for _ in 0..180 {
            let blocks = 1 + rng.below(12);
            let hint = (rng.below(3) != 0).then(|| rng.below(container.block_count()));
            let extent = a.alloc(blocks, hint).unwrap();
            for block in extent.range().unwrap() {
                assert!(!a.committed_bitmap().get(block));
                assert!(!a.queued_main.contains(block));
                assert!(!a.fixed.contains(block));
                assert!(taken.insert(block));
            }
            if rng.below(8) == 0 {
                a.free_later(extent).unwrap();
            }
        }
        assert_eq!(
            a.free_blocks(),
            container.space_manager().unwrap().devices[0]
                .free_count
                .get()
                - taken.len() as u64
        );
    }
}

#[test]
fn small_allocations_prefer_their_zone_and_a_commit_preserves_the_table() {
    let (device, old) = fixture(PLAIN);
    let initial = Allocator::load_with_floor(&old, 0).unwrap();
    let base = initial.main.free.find(24, Some(4096)).unwrap().start;
    let (address, mut sm) = old.space_manager_object().unwrap();
    // The record order is independent of the size it serves.
    let starts = [base, base + 1, base + 3, base + 6];
    for (index, (start, blocks)) in starts.into_iter().rev().zip([4u64, 3, 2, 1]).enumerate() {
        let at = ZONES_OFFSET + index * 136;
        sm[at..at + 8].copy_from_slice(&start.to_le_bytes());
        sm[at + 8..at + 16].copy_from_slice(&(start + blocks).to_le_bytes());
        sm[at + 128..at + 130].copy_from_slice(&(blocks as u16).to_le_bytes());
    }
    sm[ZONES_OFFSET + 16..ZONES_OFFSET + 24].copy_from_slice(&128u64.to_le_bytes());
    sm[ZONES_OFFSET + 24..ZONES_OFFSET + 32].copy_from_slice(&256u64.to_le_bytes());
    sm[ZONES_OFFSET + 130] = 6;
    sm[ZONES_OFFSET + 132] = 1;
    stamp(&mut sm).unwrap();
    device
        .write_at(address * u64::from(old.block_size()), &sm)
        .unwrap();

    let container = Container::open(device).unwrap();
    let mut allocator = Allocator::load_with_floor(&container, 0).unwrap();
    // A five-block request must avoid the zones even when all their bits are clear.
    assert_eq!(
        allocator.alloc_scattered(&[5], Some(base), |_| 0).unwrap(),
        [vec![Extent {
            start: base + 10,
            blocks: 5
        }]]
    );
    let first = allocator
        .alloc_scattered(&[1, 2], Some(base + 15), |_| 0)
        .unwrap();
    // The two-block zone is full, but the three- and four-block zones still have
    // room. A hint there must still fall back to general space.
    assert_eq!(allocator.alloc(2, Some(base + 3)).unwrap().start, base + 15);
    let last = allocator
        .alloc_scattered(&[3, 4], Some(base + 15), |_| 0)
        .unwrap();
    for (start, group) in starts.into_iter().zip(first.into_iter().chain(last)) {
        assert_eq!(group.len(), 1);
        assert_eq!(group[0].start, start);
    }
    let mut counts = allocator.committed_counts();
    counts.volume_blocks += 17;
    let sealed = allocator
        .seal(counts, container.superblock().next_oid.get())
        .unwrap();
    assert_eq!(
        sealed.ephemeral[0].bytes[ZONES_OFFSET..ZONES_OFFSET + ZONES_LEN],
        sm[ZONES_OFFSET..ZONES_OFFSET + ZONES_LEN]
    );
}

#[test]
fn hints_wrap_and_can_take_a_run_straddling_the_hint() {
    let mut runs = Runs::default();
    runs.insert(10..18).unwrap();
    runs.insert(21..23).unwrap();
    assert_eq!(runs.find(3, Some(12)), Some(12..15));
    assert_eq!(runs.find(7, Some(15)), Some(10..17));
    assert_eq!(runs.find(2, Some(21)), Some(21..23));
    assert_eq!(runs.find(2, Some(200)), Some(10..12));
    assert_eq!(runs.find(3, None), Some(10..13));
}

#[test]
fn the_floor_uses_clear_blocks_and_rejected_allocations_leave_counts_intact() {
    let (_, container) = fixture(SMALL);
    let free = container.space_manager().unwrap().devices[0]
        .free_count
        .get();
    let mut a = Allocator::load_with_floor(&container, free - 1).unwrap();
    let available = a.available();
    assert!(available > free);
    assert!(matches!(
        a.alloc(2, None),
        Err(Error::FreeSpaceFloor { .. })
    ));
    assert_eq!(a.available(), available);
    a.alloc(1, None).unwrap();
    assert_eq!(a.available(), available - 1);
    assert!(matches!(
        a.alloc(1, None),
        Err(Error::FreeSpaceFloor { .. })
    ));
}

#[test]
fn a_full_internal_pool_cannot_reuse_an_entry_at_f_plus_one() {
    let (_, container) = fixture(SMALL);
    let mut a = Allocator::load_with_floor(&container, 0).unwrap();
    let queue_count = a.pool.queue.block_count;
    let oldest = a.pool.queue.oldest();
    assert!(matches!(a.pool.take(oldest + 1), Err(Error::PoolExhausted)));
    assert_eq!(a.pool.queue.block_count, queue_count);
    a.pool.take(oldest + 2).unwrap();
    assert!(a.pool.queue.block_count < queue_count);
}

fn chunk_info_blocks(container: &Container) -> Vec<(u64, AlignedBuf)> {
    let (sm_at, bytes) = container.space_manager_object().unwrap();
    let sm = parse::<SpacemanHead>(&bytes, "test space manager", sm_at).unwrap();
    let [main, _] = &sm.devices;
    let start = main.addr_offset.get() as usize;
    (0..main.cib_count.get() as usize)
        .map(|index| {
            let at = start + index * size_of::<u64>();
            let address = u64::from_le_bytes(space::field(&bytes, at).unwrap());
            let cib = container.blocks().read_object(address, "test CIB").unwrap();
            (address, cib)
        })
        .collect()
}

fn chunk_infos(cib: &[u8]) -> &[ChunkInfo] {
    let (head, entries) = ChunkInfoBlock::ref_from_prefix(cib).unwrap();
    <[ChunkInfo]>::ref_from_prefix_with_elems(entries, head.chunk_info_count.get() as usize)
        .unwrap()
        .0
}

fn chunk_state(container: &Container) -> (u64, Vec<ChunkInfo>) {
    let [(address, bytes)]: [(u64, AlignedBuf); 1] =
        chunk_info_blocks(container).try_into().unwrap();
    (address, chunk_infos(&bytes).to_vec())
}

fn pool_ring(container: &Container) -> (u64, u16, u16, u16) {
    let (_, bytes) = container.space_manager_object().unwrap();
    let sm = parse::<SpacemanHead>(&bytes, "test space manager", 0).unwrap();
    let tail = parse::<SpacemanTail>(&bytes[SPACEMAN_TAIL_OFFSET..], "test space manager tail", 0)
        .unwrap();
    let slot =
        u16::from_le_bytes(space::field(&bytes, tail.ip_bitmap_offset.get() as usize).unwrap());
    (
        sm.ip_bm_base.get(),
        slot,
        tail.ip_bm_free_head.get(),
        tail.ip_bm_free_tail.get(),
    )
}

fn check_clean(container: &Container, keys: &[(usize, VolumeKey)]) {
    let report = check::full(container, keys);
    assert!(report.is_clean() && report.notes.is_empty(), "{report:#?}");
}

/// Exercise the allocator with real reachable blocks by moving the container's
/// object-map object and its root. Neither block is charged to a volume.
fn move_omap(
    container: &Container,
    a: &mut Allocator,
    hint: Option<u64>,
) -> (Extent, Vec<(u64, AlignedBuf)>) {
    let map_addr = container.superblock().omap_oid.get();
    let mut map = container
        .blocks()
        .read_object(map_addr, "test object map")
        .unwrap();
    let (phys, _) = OmapPhys::mut_from_prefix(&mut map).unwrap();
    let root_addr = phys.tree_oid.get();
    let mut root = container
        .blocks()
        .read_object(root_addr, "test object-map root")
        .unwrap();
    let extent = a.alloc(2, hint).unwrap();
    let new_map = extent.start;
    let new_root = new_map + 1;
    phys.header.oid = new_map.into();
    phys.header.xid = a.xid().into();
    phys.tree_oid = new_root.into();
    stamp(&mut map).unwrap();
    let (header, _) = ObjHeader::mut_from_prefix(&mut root).unwrap();
    header.oid = new_root.into();
    header.xid = a.xid().into();
    stamp(&mut root).unwrap();
    a.free_later(Extent {
        start: map_addr,
        blocks: 1,
    })
    .unwrap();
    a.free_later(Extent {
        start: root_addr,
        blocks: 1,
    })
    .unwrap();
    (extent, vec![(new_root, root), (new_map, map)])
}

/// A candidate image for the reader while the durable commit path is still pending.
fn place_candidate<D: WritableDevice + 'static>(
    device: &Arc<D>,
    old: &Container,
    xid: u64,
    omap: u64,
    sealed: &Sealed,
    ordinary: &[(u64, AlignedBuf)],
) -> Container {
    let bs = old.block_size() as usize;
    let write = |at, bytes: &[u8]| device.write_at(at * bs as u64, bytes).unwrap();
    for (at, bytes) in ordinary {
        write(*at, bytes);
    }
    for planned in &sealed.pool_writes {
        write(planned.block, &planned.bytes);
    }
    let mut nx = old.superblock().clone();
    let data_n = nx.xp_data_blocks.get();
    let data_start = nx.xp_data_next.get();
    let mut mappings = Vec::new();
    for staged in &sealed.ephemeral {
        let slot = (data_start + mappings.len() as u32) % data_n;
        let at = nx.xp_data_base.get() + u64::from(slot);
        write(at, &staged.bytes);
        mappings.push(CheckpointMapping {
            type_and_flags: staged.type_and_flags.into(),
            subtype: staged.subtype.into(),
            size: (bs as u32).into(),
            pad: 0.into(),
            fs_oid: 0.into(),
            oid: staged.oid.into(),
            paddr: at.into(),
        });
    }
    for m in old.checkpoint_mappings() {
        // The reaper and reap list are outside the allocator's ownership.
        if m.type_and_flags.get() & 0xffff == TYPE_SPACEMAN
            || m.subtype.get() == TYPE_SPACEMAN_FREE_QUEUE
        {
            continue;
        }
        let slot = (data_start + mappings.len() as u32) % data_n;
        let at = nx.xp_data_base.get() + u64::from(slot);
        let mut bytes = old
            .blocks()
            .read(m.paddr.get(), m.size.get() as usize, "test ephemeral")
            .unwrap();
        assert_eq!(bytes.len(), bs);
        let (h, _) = ObjHeader::mut_from_prefix(&mut bytes).unwrap();
        h.xid = xid.into();
        stamp(&mut bytes).unwrap();
        write(at, &bytes);
        let mut mapping = *m;
        mapping.paddr = at.into();
        mappings.push(mapping);
    }
    let data_len = mappings.len() as u32;
    let desc_n = nx.xp_desc_blocks.get();
    let map_idx = nx.xp_desc_next.get();
    let map_at = nx.xp_desc_base.get() + u64::from(map_idx);
    let sb_at = nx.xp_desc_base.get() + u64::from((map_idx + 1) % desc_n);
    let mut map = AlignedBuf::zeroed(bs);
    let mh = CheckpointMap {
        header: ObjHeader {
            checksum: 0.into(),
            oid: map_at.into(),
            xid: xid.into(),
            type_and_flags: (OBJ_PHYSICAL | TYPE_CHECKPOINT_MAP).into(),
            subtype: 0.into(),
        },
        flags: MAP_LAST.into(),
        count: data_len.into(),
    };
    map[..size_of::<CheckpointMap>()].copy_from_slice(mh.as_bytes());
    for (to, from) in map[size_of::<CheckpointMap>()..]
        .as_chunks_mut::<{ size_of::<CheckpointMapping>() }>()
        .0
        .iter_mut()
        .zip(mappings)
    {
        to.copy_from_slice(from.as_bytes());
    }
    stamp(&mut map).unwrap();
    nx.header.xid = xid.into();
    nx.next_xid = (xid + 1).into();
    nx.next_oid = sealed.next_oid.into();
    nx.omap_oid = omap.into();
    nx.xp_desc_index = map_idx.into();
    nx.xp_desc_len = 2.into();
    nx.xp_desc_next = ((map_idx + 2) % desc_n).into();
    nx.xp_data_index = data_start.into();
    nx.xp_data_len = data_len.into();
    nx.xp_data_next = ((data_start + data_len) % data_n).into();
    let mut sb = AlignedBuf::zeroed(bs);
    sb[..size_of_val(&nx)].copy_from_slice(nx.as_bytes());
    stamp(&mut sb).unwrap();
    write(map_at, &map);
    write(sb_at, &sb);
    let after = Container::open(device.clone()).unwrap();
    assert_eq!(after.xid(), xid);
    after
}

fn verified_move(
    device: &Arc<MemDevice>,
    container: &Container,
    hint: Option<u64>,
    keys: &[(usize, VolumeKey)],
) -> (Container, usize) {
    let mut a = Allocator::load_with_floor(container, 0).unwrap();
    let xid = a.xid();
    let next_oid = container.superblock().next_oid.get();
    let counts = a.committed_counts();
    let old_bitmap = a.committed_bitmap().clone();
    let queue = a.pool.queue.entries.clone();
    let old_free = a.free_blocks();
    let old_statfs = a.available();
    let (ring_base, current, head, _) = pool_ring(container);
    let (old_cib, chunks) = chunk_state(container);
    let (taken, writes) = move_omap(container, &mut a, hint);
    assert_eq!(a.available(), old_statfs);
    let sealed = a.seal(counts, next_oid).unwrap();
    assert_eq!(sealed.free_blocks, old_free - taken.blocks);
    for block in 0..container.block_count() {
        assert_eq!(
            sealed.bitmap.get(block),
            old_bitmap.get(block) || taken.range().unwrap().contains(&block)
        );
    }
    let mut released = 0;
    for planned in &sealed.pool_writes {
        assert_ne!(planned.block, old_cib);
        assert!(!chunks.iter().any(|c| c.bitmap_addr.get() == planned.block));
        if let Some(e) = queue
            .iter()
            .find(|e| e.extent.range().unwrap().contains(&planned.block))
        {
            assert!(e.xid + 2 <= xid, "reused {e:?} at xid {xid}");
            released += 1;
        }
    }
    assert_eq!(
        sealed.pool_writes.last().unwrap().block,
        ring_base + u64::from(head)
    );
    let candidate = place_candidate(device, container, xid, taken.start, &sealed, &writes);
    let reloaded = Allocator::load_with_floor(&candidate, 0).unwrap();
    assert_eq!(*reloaded.committed_bitmap(), sealed.bitmap.clone().build());
    assert_eq!(reloaded.free_blocks(), sealed.free_blocks);
    assert_eq!(candidate.free_blocks().unwrap(), old_statfs);
    let (_, new_current, _, new_tail) = pool_ring(&candidate);
    assert_eq!((new_current, new_tail), (head, current));
    check_clean(&candidate, keys);
    (candidate, released)
}

#[test]
fn plain_ci_seals_and_the_reader_agrees_with_the_new_bits() {
    let (device, container) = fixture(PLAIN);
    verified_move(&device, &container, None, &[]);
}

#[test]
fn multi_allocates_across_chunks_and_leaves_untouched_entries_intact() {
    let (device, container) = fixture(MULTI);
    let per_chunk = u64::from(container.space_manager().unwrap().blocks_per_chunk.get());
    let (_, before) = chunk_state(&container);
    assert_eq!(before[1].bitmap_addr.get(), 0);
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/out/multi.enc.manifest.json"
    ))
    .unwrap();
    let phrase = manifest["volume"]["passphrase"]
        .as_str()
        .unwrap()
        .as_bytes();
    let keys: Vec<_> = container
        .volume_superblocks()
        .unwrap()
        .into_iter()
        .filter(|(_, sb)| sb.fs_flags.get() & FS_UNENCRYPTED == 0)
        .map(|(index, sb)| (index, unlock(&container, &sb, phrase, None).unwrap()))
        .collect();
    assert_eq!(keys.len(), 1);
    let (candidate, _) = verified_move(&device, &container, Some(per_chunk - 1), &keys);
    assert_eq!(candidate.superblock().omap_oid.get(), per_chunk - 1);
    let (_, after) = chunk_state(&candidate);
    assert_ne!(before[0].bitmap_addr, after[0].bitmap_addr);
    assert_ne!(after[1].bitmap_addr.get(), 0);
    assert_eq!(before[2..].as_bytes(), after[2..].as_bytes());
}

#[test]
fn fifty_checkpoints_on_40_mib_keep_the_identity_without_early_pool_reuse() {
    let (device, mut container) = fixture(SMALL);
    let mut reused = 0;
    for _ in 0..50 {
        let (next, blocks) = verified_move(&device, &container, None, &[]);
        container = next;
        reused += blocks;
    }
    assert_eq!(reused, 100);
}

fn retire_isolated_blocks(a: &mut Allocator) {
    let extents: Vec<_> = (5000..5420)
        .step_by(2)
        .map(|hint| a.alloc(1, Some(hint)).unwrap())
        .collect();
    for e in extents {
        a.free_later(e).unwrap();
    }
}

#[test]
fn a_main_queue_split_gets_new_ephemeral_ids_and_all_nodes_open() {
    let (device, container) = fixture(PLAIN);
    let mut a = Allocator::load_with_floor(&container, 0).unwrap();
    let next_oid = container.superblock().next_oid.get();
    let (xid, counts) = (a.xid(), a.committed_counts());
    retire_isolated_blocks(&mut a);
    let sealed = a.seal(counts, next_oid).unwrap();
    assert_eq!(sealed.next_oid, next_oid + 2);
    let after = place_candidate(
        &device,
        &container,
        xid,
        container.superblock().omap_oid.get(),
        &sealed,
        &[],
    );
    let read = Allocator::load_with_floor(&after, 0).unwrap();
    assert_eq!(read.main_queue.reference.count.get(), 222);
    check_clean(&after, &[]);
}

#[test]
fn the_pending_main_queue_bound_is_enforced_before_allocation_and_seal() {
    let (_, container) = fixture(SMALL);
    let mut a = Allocator::load_with_floor(&container, 0).unwrap();
    retire_isolated_blocks(&mut a);
    // A queue leaf holds at most 144 entries, its table's capacity, as macOS's do.
    assert!(matches!(
        a.alloc(1, None),
        Err(Error::MainQueueLimit {
            nodes: 3..,
            limit: 3
        })
    ));
    let counts = a.committed_counts();
    assert!(matches!(
        a.seal(counts, container.superblock().next_oid.get()),
        Err(Error::MainQueueLimit {
            nodes: 3..,
            limit: 3
        })
    ));
}

#[test]
fn sealing_refuses_candidate_accounting_that_does_not_match_the_bitmap() {
    let (_, container) = fixture(PLAIN);
    let mut a = Allocator::load_with_floor(&container, 0).unwrap();
    a.alloc(1, None).unwrap();
    let unchanged = a.committed_counts();
    assert!(matches!(
        a.seal(unchanged, container.superblock().next_oid.get()),
        Err(Error::Accounting { .. })
    ));
}

#[test]
fn an_absent_queue_gets_an_object_id_when_its_first_extent_is_queued() {
    let (_, container) = fixture(PLAIN);
    let a = Allocator::load_with_floor(&container, 0).unwrap();
    let mut reference = a.main_queue.reference;
    reference.tree_oid = 0.into();
    reference.count = 0.into();
    reference.oldest_xid = 0.into();
    let mut queue = a.queue_source.load(reference).unwrap();
    let xid = a.xid();
    let mut oid = container.superblock().next_oid.get();
    let first = oid;
    assert!(
        queue
            .encode(xid, &mut oid, &a.queue_source)
            .unwrap()
            .is_empty()
    );
    assert_eq!(oid, first);

    let mut retired = Runs::default();
    retired.insert(900..901).unwrap();
    queue.append(xid, &retired, &a.queue_source).unwrap();
    let encoded = queue.encode(xid, &mut oid, &a.queue_source).unwrap();
    assert_eq!(oid, first + 1);
    assert_eq!(queue.reference.tree_oid.get(), first);
    let [object]: [Ephemeral; 1] = encoded.try_into().unwrap();
    let node = russet_core::btree::Node::decode(0, object.bytes, None).unwrap();
    assert_eq!(node.header().unwrap().oid.get(), first);
    assert_eq!(node.value(0), Some([].as_slice()));
}

#[test]
fn sealing_without_new_main_blocks_keeps_the_cib_and_bitmaps() {
    let (device, container) = fixture(PLAIN);
    let a = Allocator::load(&container).unwrap();
    let (xid, counts) = (a.xid(), a.committed_counts());
    let (addr, chunks) = chunk_state(&container);
    let (base, old_slot, head, _) = pool_ring(&container);
    let sealed = a
        .seal(counts, container.superblock().next_oid.get())
        .unwrap();
    let [planned] = sealed.pool_writes.as_slice() else {
        panic!("only the bitmap ring is written")
    };
    assert_eq!(planned.block, base + u64::from(head));
    let after = place_candidate(
        &device,
        &container,
        xid,
        container.superblock().omap_oid.get(),
        &sealed,
        &[],
    );
    let (cib, infos) = chunk_state(&after);
    assert_eq!(cib, addr);
    assert_eq!(infos.as_bytes(), chunks.as_bytes());
    let (_, current, _, tail) = pool_ring(&after);
    assert_eq!((current, tail), (head, old_slot));
    check_clean(&after, &[]);
}

#[test]
#[ignore = "requires a disposable macOS-formatted sparse image at RUSSET_MULTI_CIB_IMAGE"]
fn commits_rewrite_only_the_chunk_info_blocks_they_touch() {
    let image = std::env::var_os("RUSSET_MULTI_CIB_IMAGE").unwrap();
    let device = Arc::new(FileDevice::open_rw(image).unwrap());
    let mut container = Container::open(device.clone()).unwrap();
    check_clean(&container, &[]);
    let blocks = chunk_info_blocks(&container);
    assert!(blocks.len() > 1);
    let boundary = chunk_infos(&blocks.last().unwrap().1)[0].addr.get();

    // Move the container object map and its root first within one chunk, then
    // across the last CIB boundary. The second move touches two chunk bitmaps.
    for (hint, expected) in [(boundary + 2, 1), (boundary - 1, 2)] {
        let old = chunk_info_blocks(&container);
        let mut allocator = Allocator::load(&container).unwrap();
        let xid = allocator.xid();
        let (extent, objects) = move_omap(&container, &mut allocator, Some(hint));
        assert_eq!(extent.start, hint);
        let counts = allocator.committed_counts();
        let sealed = allocator
            .seal(counts, container.superblock().next_oid.get())
            .unwrap();
        // Exactly one CIB and one bitmap per affected chunk, plus the pool ring.
        assert_eq!(sealed.pool_writes.len(), 2 * expected + 1);
        container = place_candidate(&device, &container, xid, extent.start, &sealed, &objects);
        let new = chunk_info_blocks(&container);
        assert_eq!(old.len(), new.len());
        let mut changed_cibs = 0;
        let mut changed_bitmaps = 0;
        let written = extent.range().unwrap();
        for ((old_addr, old_bytes), (new_addr, new_bytes)) in old.iter().zip(&new) {
            let mut changed = false;
            for (old, new) in chunk_infos(old_bytes).iter().zip(chunk_infos(new_bytes)) {
                let start = old.addr.get();
                let end = start + u64::from(old.block_count.get() & CI_COUNT_MASK);
                let added = end
                    .min(written.end)
                    .saturating_sub(start.max(written.start));
                if added == 0 {
                    assert_eq!(old.as_bytes(), new.as_bytes());
                    continue;
                }
                changed = true;
                changed_bitmaps += 1;
                assert_ne!(old.bitmap_addr, new.bitmap_addr);
                assert_eq!(new.xid.get(), xid);
                assert_eq!(
                    u64::from(
                        (old.free_count.get() & CI_COUNT_MASK)
                            - (new.free_count.get() & CI_COUNT_MASK)
                    ),
                    added,
                );
            }
            if changed {
                changed_cibs += 1;
                assert_ne!(old_addr, new_addr);
                let (header, _) = ChunkInfoBlock::ref_from_prefix(new_bytes).unwrap();
                assert_eq!(header.header.xid.get(), xid);
            } else {
                assert_eq!(old_addr, new_addr);
                assert_eq!(&**old_bytes, &**new_bytes);
            }
        }
        assert_eq!((changed_cibs, changed_bitmaps), (expected, expected));
        check_clean(&container, &[]);
        eprintln!(
            "xid {xid}: rewrote {changed_cibs} chunk-info blocks and {changed_bitmaps} bitmaps"
        );
    }

    // Leave the candidate as a cleanly unmounted image for the macOS acceptance run.
    let nx = container.superblock();
    let slot = (nx.xp_desc_index.get() + nx.xp_desc_len.get() - 1) % nx.xp_desc_blocks.get();
    let address = nx.xp_desc_base.get() + u64::from(slot);
    let block = container
        .blocks()
        .read_object(address, "test block 0")
        .unwrap();
    device.write_at(0, &block).unwrap();
    device.flush().unwrap();
}

/// The key counts of the committed main free queue's leaves, in key order.
fn main_queue_leaves(container: &Container) -> Vec<usize> {
    use russet_core::btree::{FixedSizes, Node};
    use russet_core::ondisk::snapshot::SFQ_MAIN;
    let head = container.space_manager().unwrap();
    let root = head.free_queues[SFQ_MAIN].tree_oid.get();
    let resolve = |oid: u64| {
        container
            .checkpoint_mappings()
            .iter()
            .find(|m| m.oid.get() == oid)
            .map_or(oid, |m| m.paddr.get())
    };
    let load = |oid: u64| {
        let addr = resolve(oid);
        let bytes = container.blocks().read_object(addr, "queue node").unwrap();
        Node::decode(addr, bytes, Some(FixedSizes { key: 16, val: 8 })).unwrap()
    };
    let mut leaves = Vec::new();
    let mut stack = vec![load(root)];
    while let Some(node) = stack.pop() {
        if node.is_leaf() {
            leaves.push(node.len());
        } else {
            for i in (0..node.len()).rev() {
                stack.push(load(node.child(i).unwrap()));
            }
        }
    }
    leaves
}

#[test]
fn a_main_queue_that_grows_at_its_end_keeps_its_leaves_full() {
    // 500 isolated one-block retirements, ghosts all, appended to a one-leaf queue in one
    // commit. Like macOS's, every leaf but the newest ends up full. Split at their
    // midpoints, they would take six nodes, past plain-ci's limit.
    let (device, container) = fixture(PLAIN);
    let mut a = Allocator::load_with_floor(&container, 0).unwrap();
    let next_oid = container.superblock().next_oid.get();
    let (xid, counts) = (a.xid(), a.committed_counts());
    let extents: Vec<_> = (5000..6000)
        .step_by(2)
        .map(|hint| a.alloc(1, Some(hint)).unwrap())
        .collect();
    for e in extents {
        a.free_later(e).unwrap();
    }
    let sealed = a.seal(counts, next_oid).unwrap();
    let after = place_candidate(
        &device,
        &container,
        xid,
        container.superblock().omap_oid.get(),
        &sealed,
        &[],
    );
    check_clean(&after, &[]);
    let leaves = main_queue_leaves(&after);
    let (newest, full) = leaves.split_last().unwrap();
    assert!(full.len() >= 2, "{leaves:?}");
    // The first leaf was there before; the rest were filled by the appends.
    assert!(full.iter().skip(1).all(|&n| n >= 190), "{leaves:?}");
    assert!(*newest >= 1);
}

/// `queue_room`'s exact answer as the allocator found it before #176: the largest
/// `extra` whose rehearsal on a copy of the queue stays a node below its limit.
fn queue_room_by_search(a: &Allocator) -> Option<u64> {
    let fits = |extra: u64| {
        let (nodes, limit) = a.project_main_queue(extra).unwrap();
        nodes + 1 < u64::from(limit)
    };
    if !fits(0) {
        return None;
    }
    let (mut lo, mut hi) = (0u64, QUEUE_LEAF_FLOOR);
    while fits(hi) {
        lo = hi;
        hi *= 2;
    }
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(lo)
}

#[test]
fn the_exact_queue_room_matches_a_rehearsal_on_a_copy() {
    // Retirements of every shape, from none to past the limit: isolated blocks (ghosts),
    // isolated two-block runs (entries with values), and the two mixed, on plain-ci's
    // queue (limit 6) and on multi's (limit 139).
    for (image, stride, len, counts) in [
        (PLAIN, 2, 1, &[0u64, 1, 150, 300, 420, 600, 800][..]),
        (PLAIN, 3, 2, &[50, 200, 280, 400][..]),
        (PLAIN, 0, 0, &[100, 350][..]),
        (MULTI, 2, 1, &[0, 5000][..]),
        (MULTI, 3, 2, &[4000][..]),
    ] {
        for &count in counts {
            let (_, container) = fixture(image);
            let mut a = Allocator::load_with_floor(&container, 0).unwrap();
            let mut hint = 5000;
            for i in 0..count {
                // stride 0 mixes the two shapes.
                let (stride, len) = match (stride, i % 3) {
                    (0, 0) => (3, 2),
                    (0, _) => (2, 1),
                    _ => (stride, len),
                };
                // The allocator refuses once the retirements reach the bound.
                let Ok(e) = a.alloc(len, Some(hint)) else {
                    break;
                };
                a.free_later(e).unwrap();
                hint += stride;
            }
            let limit = u64::from(a.main_queue.reference.tree_node_limit.get());
            let (nodes, _) = a.project_main_queue(0).unwrap();
            let edge = a.pending_edge().unwrap().map_or(0, |e| e.nodes());
            assert_eq!(edge, nodes, "nodes after {count} retirements of {len}");
            assert_eq!(
                a.exact_queue_room(limit).unwrap(),
                queue_room_by_search(&a),
                "room after {count} retirements of {len}"
            );
        }
    }
}
