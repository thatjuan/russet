//! The sized, concurrent caches of an open volume: decoded B-tree nodes, object-map
//! translations and per-file state (DESIGN.md "Caches").
//!
//! A mounted volume never changes, so entries are never invalidated, only evicted for
//! space. Each cache is a `quick_cache` cache sized by weight, with hit, miss and
//! eviction counters.

use std::fmt;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use quick_cache::sync::Cache as QuickCache;
use quick_cache::{DefaultHashBuilder, Lifecycle, OptionsBuilder, Weighter};

use crate::Result;
use crate::btree::Node;

/// Decoded nodes by physical block address, shared by every tree of a volume.
pub type NodeCache = Arc<Cache<u64, Arc<Node>>>;

/// A value's weight against its cache's capacity: bytes held, or 1 for a count.
pub trait Weight {
    fn weight(&self) -> u64;
}

/// How much each cache of a volume may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheSizes {
    /// Bytes of decoded nodes.
    pub node_bytes: u64,
    /// Object-map translations, counted.
    pub translations: u64,
    /// Bytes of per-file state: extent lists and compression indexes.
    pub file_bytes: u64,
}

impl CacheSizes {
    /// The `--cache-mb` default: 256 MiB of nodes and 64 MiB of file state.
    pub const DEFAULT_MB: u64 = 320;
    /// The smallest `--cache-mb` accepted.
    pub const MIN_MB: u64 = 16;
    /// Translations at the default size.
    const DEFAULT_TRANSLATIONS: u64 = 262_144;

    /// `mb` MiB split 4 to 1 between nodes and file state, with the translation count
    /// scaled from its default by `mb / DEFAULT_MB`. Below `MIN_MB` counts as `MIN_MB`.
    pub fn from_mb(mb: u64) -> CacheSizes {
        let mb = mb.max(Self::MIN_MB);
        let total = mb.saturating_mul(1 << 20);
        CacheSizes {
            node_bytes: (total / 5).saturating_mul(4),
            translations: Self::DEFAULT_TRANSLATIONS.saturating_mul(mb) / Self::DEFAULT_MB,
            file_bytes: total / 5,
        }
    }
}

impl Default for CacheSizes {
    fn default() -> Self {
        Self::from_mb(Self::DEFAULT_MB)
    }
}

/// A concurrent cache sized by weight. Two threads that miss on the same key do not
/// both load it: one loads and the other waits for its value.
pub struct Cache<K, V> {
    map: QuickCache<K, V, ByWeight, DefaultHashBuilder, CountEvictions>,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: Arc<AtomicU64>,
}

impl<K: Eq + Hash + Clone, V: Weight + Clone> Cache<K, V> {
    /// A cache of `capacity` in weight, expecting values of about `typical` weight each.
    /// `shards` caps the number of independently locked shards; a value heavier than
    /// one shard's share of the capacity is never kept.
    pub fn new(capacity: u64, typical: u64, shards: Option<usize>) -> Self {
        let evictions = Arc::new(AtomicU64::new(0));
        let mut options = OptionsBuilder::new();
        options
            .weight_capacity(capacity)
            .estimated_items_capacity(capacity.checked_div(typical).unwrap_or(1).max(1) as usize);
        if let Some(shards) = shards {
            options.shards(shards.max(1));
        }
        // Options only refuse a capacity of zero, which the `max(1)`s rule out.
        let map = match options.build() {
            Ok(options) => QuickCache::with_options(
                options,
                ByWeight,
                DefaultHashBuilder::default(),
                CountEvictions(Arc::clone(&evictions)),
            ),
            Err(_) => QuickCache::with(
                1,
                capacity.max(1),
                ByWeight,
                DefaultHashBuilder::default(),
                CountEvictions(Arc::clone(&evictions)),
            ),
        };
        Self {
            map,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions,
        }
    }

    /// The value under `key`, loaded with `load` on a miss. A failed load is not cached.
    pub fn get_or_load(&self, key: &K, load: impl FnOnce() -> Result<V>) -> Result<V> {
        let mut missed = false;
        let value = self.map.get_or_insert_with(key, || {
            missed = true;
            load()
        });
        let counter = if missed { &self.misses } else { &self.hits };
        counter.fetch_add(1, Relaxed);
        value
    }

    /// Half of one shard's capacity: a value this heavy or lighter is always kept.
    pub fn largest_value(&self) -> u64 {
        self.map.shard_capacity() / 2
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Relaxed),
            misses: self.misses.load(Relaxed),
            evictions: self.evictions.load(Relaxed),
            len: self.map.len() as u64,
            weight: self.map.weight(),
            capacity: self.map.capacity(),
        }
    }
}

/// The node budget of an object map opened once for a few lookups, such as the
/// container's.
pub const SMALL_NODE_BYTES: u64 = 1 << 20;

/// A new node cache of `bytes`.
pub fn node_cache(bytes: u64) -> NodeCache {
    Arc::new(Cache::new(bytes, 4096, None))
}

/// One cache's counters. A miss is a load; a value too heavy to keep counts as evicted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    /// Entries held now.
    pub len: u64,
    pub weight: u64,
    pub capacity: u64,
}

impl fmt::Display for CacheStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} hits, {} misses, {} evictions, {} entries weighing {} of {}",
            self.hits, self.misses, self.evictions, self.len, self.weight, self.capacity
        )
    }
}

/// The counters of a volume's three caches, as `Volume::cache_stats` reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeCacheStats {
    pub nodes: CacheStats,
    pub translations: CacheStats,
    pub files: CacheStats,
}

impl fmt::Display for VolumeCacheStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "nodes: {}; translations: {}; files: {}",
            self.nodes, self.translations, self.files
        )
    }
}

#[derive(Clone)]
struct ByWeight;

impl<K, V: Weight> Weighter<K, V> for ByWeight {
    fn weight(&self, _: &K, value: &V) -> u64 {
        // A zero weight would make the entry impossible to evict.
        value.weight().max(1)
    }
}

#[derive(Clone)]
struct CountEvictions(Arc<AtomicU64>);

impl<K, V> Lifecycle<K, V> for CountEvictions {
    type RequestState = ();

    fn on_evict(&self, _: &mut (), _: K, _: V) {
        self.0.fetch_add(1, Relaxed);
    }
}

impl Weight for Arc<Node> {
    fn weight(&self) -> u64 {
        self.size() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[derive(Clone)]
    struct Bytes(u64);
    impl Weight for Bytes {
        fn weight(&self) -> u64 {
            self.0
        }
    }

    #[test]
    fn the_budget_splits_four_to_one() {
        let sizes = CacheSizes::default();
        assert_eq!(sizes.node_bytes, 256 << 20);
        assert_eq!(sizes.file_bytes, 64 << 20);
        assert_eq!(sizes.translations, 262_144);
        assert_eq!(CacheSizes::from_mb(1), CacheSizes::from_mb(16));
        assert_eq!(CacheSizes::from_mb(16).translations, 13_107);
    }

    #[test]
    fn concurrent_misses_load_once_and_failures_are_not_kept() {
        let cache: Cache<u64, Bytes> = Cache::new(1 << 20, 100, None);
        let loads = AtomicU64::new(0);
        let barrier = Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    barrier.wait();
                    cache
                        .get_or_load(&1, || {
                            loads.fetch_add(1, Relaxed);
                            std::thread::sleep(std::time::Duration::from_millis(50));
                            Ok(Bytes(100))
                        })
                        .unwrap();
                });
            }
        });
        assert_eq!(loads.load(Relaxed), 1);
        assert_eq!((cache.stats().hits, cache.stats().misses), (7, 1));

        let failed = cache.get_or_load(&2, || Err(crate::Error::NotFound));
        assert!(failed.is_err());
        let loaded = cache.get_or_load(&2, || Ok(Bytes(1))).unwrap();
        assert_eq!(loaded.0, 1);
    }

    #[test]
    fn evictions_are_counted() {
        let cache: Cache<u64, Bytes> = Cache::new(1000, 100, Some(1));
        for key in 0..100 {
            cache.get_or_load(&key, || Ok(Bytes(100))).unwrap();
        }
        let stats = cache.stats();
        assert!(stats.weight <= 1000 && stats.evictions >= 90, "{stats}");
    }
}
