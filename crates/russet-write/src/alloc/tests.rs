use std::collections::BTreeSet;
use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use russet_core::MemDevice;

use super::*;
use crate::device::tests::Rng;

const PLAIN: &[u8] = include_bytes!("../../../../fixtures/out/plain-ci.img.gz");
const SMALL: &[u8] = include_bytes!("../../../../fixtures/out/plain-cs.img.gz");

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
