use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use russet_core::device::Blocks;
use russet_core::ondisk::object::{OBJ_STORAGE_MASK, TYPE_BTREE, TYPE_BTREE_NODE, TYPE_MASK};
use russet_core::ondisk::snapshot::SpacemanFreeQueue;
use russet_core::ondisk::spaceman::{FreeQueueKey, TYPE_SPACEMAN_FREE_QUEUE};
use russet_core::ondisk::{BtreeInfo, ObjHeader, parse};
use russet_core::{Container, MemDevice};
use zerocopy::IntoBytes;

use crate::btree::{AppendEdge, MutTree, NodeBuilder, NodeId, Storage, compare_free_queue_keys};

use super::ranges::Runs;
use super::{Ephemeral, Error, Extent, SessionAllocation, add, ephemeral, stamp};

pub(super) const OBJ_EPHEMERAL: u32 = 0x8000_0000;

/// A queue entry's key sorts by the freeing xid, then the first block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Freed {
    pub xid: u64,
    pub extent: Extent,
}

impl Freed {
    fn key(self) -> FreeQueueKey {
        FreeQueueKey {
            xid: self.xid.into(),
            paddr: self.extent.start.into(),
        }
    }
}

#[derive(Clone)]
pub(super) struct QueueSource {
    blocks: Blocks,
    mappings: BTreeMap<u64, u64>,
    xid: u64,
    max_oid: u64,
}

impl QueueSource {
    pub fn new(container: &Container) -> Result<Self, Error> {
        let mut mappings = BTreeMap::new();
        let mut max_oid = 0;
        for m in container.checkpoint_mappings() {
            let oid = m.oid.get();
            max_oid = max_oid.max(oid);
            if m.subtype.get() == TYPE_SPACEMAN_FREE_QUEUE {
                let kind = m.type_and_flags.get();
                if !matches!(kind & TYPE_MASK, TYPE_BTREE | TYPE_BTREE_NODE)
                    || kind & OBJ_STORAGE_MASK != OBJ_EPHEMERAL
                    || m.size.get() != container.block_size()
                    || mappings.insert(oid, m.paddr.get()).is_some()
                {
                    return Err(Error::Corrupt("free-queue checkpoint mapping"));
                }
            }
        }
        Ok(Self {
            blocks: container.blocks().clone(),
            mappings,
            xid: container.xid(),
            max_oid,
        })
    }

    pub fn load(&self, reference: SpacemanFreeQueue) -> Result<Queue, Error> {
        if reference.tree_node_limit.get() == 0 {
            return Err(Error::Unsupported("free queue has no node limit"));
        }
        let root = reference.tree_oid.get();
        let mut entries = VecDeque::new();
        let tree = if root != 0 {
            let tree = MutTree::load(&self.blocks, root, 16, compare_free_queue_keys, |oid| {
                self.mappings
                    .get(&oid)
                    .copied()
                    .ok_or(russet_core::Error::NotFound)
            })?;
            if tree.storage() != Storage::Ephemeral
                || tree.info().key_size.get() != 16
                || tree.info().val_size.get() != 8
                || tree.info().flags.get() & 4 == 0
                || tree.info().node_count.get() > u64::from(reference.tree_node_limit.get())
            {
                return Err(Error::Corrupt("free-queue tree shape or node limit"));
            }
            for record in tree.records()? {
                let key = parse::<FreeQueueKey>(&record.key, "free queue key", 0)?;
                let blocks = match record.value {
                    None => 1,
                    Some(value) => u64::from_le_bytes(
                        value
                            .try_into()
                            .map_err(|_| Error::Corrupt("free queue value"))?,
                    ),
                };
                let xid = key.xid.get();
                if xid == 0 || xid > self.xid || blocks == 0 {
                    return Err(Error::Corrupt("free queue entry age or length"));
                }
                entries.push_back(Freed {
                    xid,
                    extent: Extent {
                        start: key.paddr.get(),
                        blocks,
                    },
                });
            }
            Some(tree)
        } else {
            None
        };
        let block_count = reference.count.get();
        let q = Queue {
            reference,
            tree,
            entries,
            block_count,
        };
        q.blocks()?;
        if q.oldest() != reference.oldest_xid.get() {
            return Err(Error::Corrupt(
                "free queue oldest xid differs from its entries",
            ));
        }
        Ok(q)
    }

    /// A queue without an on-disk root stays absent until it first receives a record.
    /// The staging root uses a temporary identity and gets a real OID at encoding.
    fn empty_tree(&self) -> Result<MutTree, Error> {
        let size = self.blocks.block_size();
        let info = BtreeInfo {
            flags: 0x0eu32.into(),
            node_size: size.into(),
            key_size: 16.into(),
            val_size: 8.into(),
            longest_key: 0.into(),
            longest_val: 0.into(),
            key_count: 0.into(),
            node_count: 1.into(),
        };
        let header = ObjHeader {
            checksum: 0.into(),
            oid: 1.into(),
            xid: self.xid.into(),
            type_and_flags: OBJ_EPHEMERAL.into(),
            subtype: TYPE_SPACEMAN_FREE_QUEUE.into(),
        };
        let mut bytes = NodeBuilder::new(&info, 16)?.build(header, 0, Some(&info), &[])?;
        stamp(&mut bytes)?;
        let blocks = Blocks::new(Arc::new(MemDevice::new(bytes.to_vec())), size);
        Ok(MutTree::load(
            &blocks,
            1,
            16,
            compare_free_queue_keys,
            |_| Ok(0),
        )?)
    }
}

#[derive(Clone)]
pub(super) struct Queue {
    pub reference: SpacemanFreeQueue,
    tree: Option<MutTree>,
    pub entries: VecDeque<Freed>,
    pub block_count: u64,
}

impl Queue {
    pub fn blocks(&self) -> Result<u64, Error> {
        let count = self
            .entries
            .iter()
            .map(|e| e.extent.blocks)
            .try_fold(0, add)?;
        if count != self.block_count {
            return Err(Error::Corrupt(
                "free queue block count differs from its entries",
            ));
        }
        Ok(count)
    }

    pub fn oldest(&self) -> u64 {
        self.entries.front().map_or(0, |e| e.xid)
    }

    pub fn runs(&self, container_blocks: u64) -> Result<Runs, Error> {
        let mut runs = Runs::default();
        for entry in &self.entries {
            runs.insert(
                entry
                    .extent
                    .range()
                    .filter(|r| r.end <= container_blocks)
                    .ok_or(Error::Corrupt("free queue extent outside the container"))?,
            )?;
        }
        Ok(runs)
    }

    pub fn append(&mut self, xid: u64, runs: &Runs, source: &QueueSource) -> Result<(), Error> {
        self.append_runs(xid, runs.iter(), source)
    }

    /// A record can be released only as a whole. Split a retirement where it
    /// crosses from the initial checkpoint's allocations into session allocations or
    /// retired data, the transaction's own beside the session's.
    pub fn append_main(
        &mut self,
        xid: u64,
        runs: &Runs,
        source: &QueueSource,
        session: Option<(&SessionAllocation, &Runs)>,
    ) -> Result<(), Error> {
        let Some((session, data)) = session else {
            return self.append(xid, runs, source);
        };
        self.append_runs(
            xid,
            session.split_retirements(runs, data).into_iter(),
            source,
        )
    }

    fn append_runs(
        &mut self,
        xid: u64,
        runs: impl Iterator<Item = Range<u64>>,
        source: &QueueSource,
    ) -> Result<(), Error> {
        let mut runs = runs.peekable();
        if runs.peek().is_none() {
            return Ok(());
        }
        if self.tree.is_none() {
            self.tree = Some(source.empty_tree()?);
        }
        let tree = self
            .tree
            .as_mut()
            .ok_or(Error::Corrupt("free queue without its tree"))?;
        for range in runs {
            let blocks = range.end.saturating_sub(range.start);
            let new = Freed {
                xid,
                extent: Extent {
                    start: range.start,
                    blocks,
                },
            };
            let count = add(self.block_count, blocks)?;
            tree.insert(
                new.key().as_bytes(),
                (blocks != 1).then(|| blocks.to_le_bytes().to_vec()),
            )?;
            self.entries.push_back(new);
            self.block_count = count;
        }
        Ok(())
    }

    /// Removes the oldest eligible entries while their changed bitmaps fit.
    pub fn release_session(
        &mut self,
        xid: u64,
        session: &SessionAllocation,
        mut fits: impl FnMut(Range<u64>) -> bool,
    ) -> Result<Runs, Error> {
        let mut released = Runs::default();
        let mut kept = VecDeque::new();
        while let Some(entry) = self.entries.pop_front() {
            if xid.saturating_sub(entry.xid) < 2 {
                kept.push_back(entry);
                kept.append(&mut self.entries);
                break;
            }
            let range = entry
                .extent
                .range()
                .ok_or(Error::Corrupt("empty or overflowing main-queue extent"))?;
            if session.eligible(entry.xid, &range) {
                if !fits(range.clone()) {
                    kept.push_back(entry);
                    kept.append(&mut self.entries);
                    break;
                }
                self.remove(entry)?;
                released.insert(range)?;
            } else {
                kept.push_back(entry);
            }
        }
        self.entries = kept;
        Ok(released)
    }

    pub fn release_oldest(&mut self, xid: u64) -> Result<Extent, Error> {
        let oldest = *self.entries.front().ok_or(Error::PoolExhausted)?;
        if xid.checked_sub(oldest.xid).is_none_or(|age| age < 2) {
            return Err(Error::PoolExhausted);
        }
        self.remove(oldest)?;
        self.entries.pop_front();
        Ok(oldest.extent)
    }

    fn remove(&mut self, entry: Freed) -> Result<(), Error> {
        let count = self
            .block_count
            .checked_sub(entry.extent.blocks)
            .ok_or(Error::Corrupt("free queue block count"))?;
        let tree = self
            .tree
            .as_mut()
            .ok_or(Error::Corrupt("free queue without its tree"))?;
        tree.remove(entry.key().as_bytes())?;
        self.block_count = count;
        Ok(())
    }

    pub(super) fn nodes(&self) -> u64 {
        self.tree.as_ref().map_or(0, |t| t.info().node_count.get())
    }

    /// The queue's `AppendEdge`, from an empty root leaf when it has no tree yet: the
    /// tree an append makes.
    pub(super) fn append_edge(&self, source: &QueueSource) -> Result<AppendEdge, Error> {
        Ok(match &self.tree {
            Some(tree) => tree.append_edge()?,
            None => source.empty_tree()?.append_edge()?,
        })
    }

    pub(super) fn has_tree(&self) -> bool {
        self.tree.is_some()
    }

    pub fn check_main_limit(&self) -> Result<(), Error> {
        let limit = self.reference.tree_node_limit.get();
        let nodes = self.nodes();
        if add(nodes, 1)? >= u64::from(limit) {
            return Err(Error::MainQueueLimit { nodes, limit });
        }
        Ok(())
    }

    pub fn check_pool_limit(&self) -> Result<(), Error> {
        let limit = self.reference.tree_node_limit.get();
        let nodes = self.nodes();
        if nodes > u64::from(limit) {
            return Err(Error::PoolQueueLimit { nodes, limit });
        }
        Ok(())
    }

    pub fn removed_nodes(&self) -> impl Iterator<Item = u64> + '_ {
        self.tree
            .iter()
            .flat_map(|tree| tree.removed_nodes().map(|node| node.oid))
    }

    pub fn encode(
        &mut self,
        xid: u64,
        next_oid: &mut u64,
        source: &QueueSource,
    ) -> Result<Vec<Ephemeral>, Error> {
        let Some(tree) = &mut self.tree else {
            return Ok(Vec::new());
        };
        let new_root = self.reference.tree_oid.get() == 0;
        tree.rewrite_all_ephemeral()?;
        let mut ids = BTreeMap::new();
        let mut objects = Vec::new();
        for node in tree.changed_nodes() {
            let oid = match node.id() {
                NodeId::Existing(oid) if !(new_root && node.id() == tree.root()) => oid,
                _ => {
                    let oid = *next_oid;
                    if oid <= source.max_oid {
                        return Err(Error::Corrupt(
                            "new object identifier overlaps the checkpoint",
                        ));
                    }
                    *next_oid = add(oid, 1)?;
                    oid
                }
            };
            let bytes = node.encode(oid, xid, |id| {
                ids.get(&id)
                    .copied()
                    .ok_or(crate::btree::Error::InvalidNode(
                        "free queue child was not encoded",
                    ))
            })?;
            ids.insert(node.id(), oid);
            objects.push(ephemeral(bytes)?);
        }
        self.reference.tree_oid = ids
            .get(&tree.root())
            .copied()
            .ok_or(Error::Corrupt("free queue lacks an encoded root"))?
            .into();
        Ok(objects)
    }
}
