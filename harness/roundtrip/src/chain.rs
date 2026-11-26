//! One chain: a template image taken through round trip after round trip, each round
//! starting from the image and model the last one left.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use russet_core::btree::{FixedSizes, Node};
use russet_core::catalog::{key_header, split_key};
use russet_core::ondisk::catalog::{FILE_EXTENT_LEN_MASK, TYPE_FILE_EXTENT};
use russet_core::ondisk::snapshot::SFQ_MAIN;
use russet_core::{Container, FileDevice, FileKind, Mapping, Volume, check};
use russet_model::content::splitmix64;
use russet_model::ops::{NodeKind, generate_from, generate_from_macos};
use russet_model::{Model, Op, Step};
use russet_write::alloc::Allocator;
use russet_write::device::Bitmap;
use serde_json::{Value, json};

use crate::compare::{allowed_path, differences};
use crate::vm::Vm;
use crate::writer::Writer;

/// What every round of a run shares.
pub struct Config {
    pub root: PathBuf,
    pub step: Step,
    pub linux_ops: usize,
    pub macos_ops: usize,
    /// The russet commit, recorded with every verdict.
    pub commit: String,
    /// The `russet` binary, for `russet verify`.
    pub russet: PathBuf,
    /// Which writer the Linux side uses: `russet` or `noop`.
    pub writer: String,
    pub release_session_blocks: bool,
}

/// Where a chain starts and what it does: enough to run it again exactly.
#[derive(Clone, Debug)]
pub struct Plan {
    pub release: String,
    pub template: String,
    pub chain: u64,
    pub seed: u64,
    /// The round whose expected manifest gets a planted fault, if any.
    pub plant: Option<u64>,
}

impl Plan {
    /// The seeds of round `k`: one for the Linux side, one for macOS.
    pub fn seeds(&self, k: u64) -> (u64, u64) {
        let base = splitmix64(self.seed ^ k.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        (splitmix64(base), splitmix64(base ^ 1))
    }
}

/// A chain under way.
pub struct Chain<'a> {
    cfg: &'a Config,
    plan: Plan,
    dir: PathBuf,
    image: PathBuf,
    model: Model,
    offset: u64,
    /// The model before the current round, for `restore`.
    saved_model: Option<Model>,
    /// The main free queue after the Linux side and after macOS, this round.
    queue: [Option<Queue>; 2],
    /// Allocated blocks whose bits each side's session cleared, this round: the Linux
    /// side's, then macOS's.
    cleared: [Option<u64>; 2],
    /// The xids of the writer's transactions in this chain, one range per round.
    written: Vec<RangeInclusive<u64>>,
    /// An encrypted template's passphrase, from its manifest, and the file `russet
    /// verify` reads it from.
    passphrase: Option<String>,
    secret: PathBuf,
    /// Files the writer created in this chain, for macOS to append to and rewrite.
    created: Vec<String>,
    /// This round's append and rewrite by macOS: the file, and whether its content was
    /// checked against the model.
    rewrite: Option<(String, bool)>,
    /// Whether `diskutil apfs listCryptoUsers` gave the same users before and after
    /// macOS's session, on an encrypted volume.
    crypto_users: Option<bool>,
}

impl<'a> Chain<'a> {
    /// Unpacks the template into `dir` and builds its model from the template's manifest.
    pub fn start(cfg: &'a Config, plan: Plan, dir: PathBuf) -> Result<Chain<'a>, String> {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let out = cfg.root.join("fixtures/out");
        let image = dir.join(format!("{}.img", plan.template));
        unpack(&out.join(format!("{}.img.gz", plan.template)), &image)?;
        let text = std::fs::read_to_string(out.join(format!("{}.manifest.json", plan.template)))
            .map_err(|e| e.to_string())?;
        let mut model = Model::from_manifest(&text, cfg.step).map_err(|e| e.to_string())?;
        let offset = model.header.container_offset;
        let passphrase = model.header.volume.passphrase.clone();
        capture_contents(&mut model, &image, passphrase.as_deref())?;
        let secret = dir.join("passphrase.txt");
        if let Some(p) = &passphrase {
            std::fs::write(&secret, format!("{p}\n")).map_err(|e| e.to_string())?;
        }
        Ok(Chain {
            cfg,
            plan,
            dir,
            image,
            model,
            offset,
            saved_model: None,
            queue: [None, None],
            cleared: [None, None],
            written: Vec::new(),
            passphrase,
            secret,
            created: Vec::new(),
            rewrite: None,
            crypto_users: None,
        })
    }

    /// Runs round `k` and returns its verdict line. A failed round leaves the chain in no
    /// known state; the caller ends it there.
    pub fn round(&mut self, k: u64, vm: &Vm, writer: &mut dyn Writer) -> Value {
        let started = Instant::now();
        self.save();
        let (linux_seed, macos_seed) = self.plan.seeds(k);
        let mut failures = Vec::new();
        let mut macos = Value::Null;
        self.queue = [None, None];
        self.cleared = [None, None];
        self.rewrite = None;
        self.crypto_users = None;
        let result = self.round_inner(
            k,
            vm,
            writer,
            linux_seed,
            macos_seed,
            &mut failures,
            &mut macos,
        );
        if let Err(e) = result {
            failures.push(e);
        }
        let failed = !failures.is_empty();
        json!({
            "release": self.plan.release,
            "vm": vm.name,
            "macos": macos,
            "commit": self.cfg.commit,
            "template": self.plan.template,
            "chain": self.plan.chain,
            "chain_seed": self.plan.seed,
            "round": k,
            "linux_seed": linux_seed,
            "macos_seed": macos_seed,
            "step": format!("{:?}", self.cfg.step),
            "linux_ops": self.cfg.linux_ops,
            "macos_ops": self.cfg.macos_ops,
            "plant": self.plan.plant,
            "writer": self.cfg.writer,
            "release_session_blocks": self.cfg.release_session_blocks,
            "queue_before_macos": self.queue[0].map(|q| q.blocks),
            "queue_after_macos": self.queue[1].map(|q| q.blocks),
            "russet_queued_before_macos": self.queue[0].map(|q| q.written),
            "russet_queued_after_macos": self.queue[1].map(|q| q.written),
            "pinned_before_macos": self.queue[0].map(|q| q.pinned),
            "releasing_before_macos": self.queue[0].map(|q| q.releasing),
            "cleared_by_linux": self.cleared[0],
            "cleared_by_macos": self.cleared[1],
            "space_after_round": space(&self.image, self.passphrase.as_deref()),
            "encrypted": self.passphrase.is_some(),
            "macos_rewrote": self.rewrite.as_ref().map(|(path, _)| path.clone()),
            "macos_rewrite_checked": self.rewrite.as_ref().map(|(_, checked)| *checked),
            "crypto_users_unchanged": self.crypto_users,
            "verdict": if failed { "fail" } else { "pass" },
            "failures": failures,
            "image": if failed { Value::from(self.image.to_string_lossy().into_owned()) } else { Value::Null },
            "seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn round_inner(
        &mut self,
        k: u64,
        vm: &Vm,
        writer: &mut dyn Writer,
        linux_seed: u64,
        macos_seed: u64,
        failures: &mut Vec<String>,
        macos: &mut Value,
    ) -> Result<(), String> {
        // 1. On Linux: the writer's operations, the checker, the expected manifest.
        let first = newest_xid(&self.image)?;
        let start = allocated(&self.image);
        let start_reusable = if self.cfg.release_session_blocks || self.cfg.step >= Step::C {
            let (_, queued) = queue_entries(&self.image).ok_or("cannot read the starting queue")?;
            let mut reusable = data_bitmap(&self.image, self.passphrase.as_deref())
                .ok_or("cannot map starting file data")?;
            for (_, block, len) in queued {
                reusable.set_range(block..block.saturating_add(len));
            }
            Some(reusable)
        } else {
            None
        };
        let mut ops = generate_from(&self.model, linux_seed, self.cfg.linux_ops);
        ops.retain(|op| !into_fseventsd(op));
        if vm.is_host() {
            ops.retain(|op| !hidden_from_the_walk(op));
            ops.iter_mut().for_each(keep_searchable);
        }
        let name = format!("{}-c{}-r{k}", self.plan.release, self.plan.chain);
        // `<name>.linux-ops.jsonl`: each operation and what the writer answered, for
        // replaying a failed round. A chain that passes removes it with the rest.
        let mut applied = String::new();
        for (op, result) in writer.apply(&self.image, &ops, self.passphrase.as_deref())? {
            if let (Op::Create { path, .. }, Ok(())) = (&op, &result) {
                self.created.push(path.clone());
            }
            let modelled = self.model.apply(&op);
            if modelled != result {
                failures.push(format!(
                    "linux {op}: the writer answered {result:?}, the model {modelled:?}"
                ));
            }
            let answer = match result {
                Ok(()) => json!(null),
                Err(e) => json!(format!("{e:?}")),
            };
            let mut line =
                serde_json::from_str::<Value>(&op.to_line()).map_err(|e| e.to_string())?;
            line["result"] = answer;
            applied.push_str(&format!("{line}\n"));
        }
        std::fs::write(self.dir.join(format!("{name}.linux-ops.jsonl")), applied)
            .map_err(|e| e.to_string())?;
        failures.extend(checker(
            &self.image,
            "before macOS",
            self.passphrase.as_deref(),
        ));
        let last = newest_xid(&self.image)?;
        if last > first {
            self.written.push(first + 1..=last);
        }
        let after_linux = allocated(&self.image);
        self.queue[0] = Queue::of(
            &self.image,
            &self.written,
            start
                .as_ref()
                .zip(start_reusable.as_ref())
                .map(|(s, d)| (first, s, d)),
        );
        self.cleared[0] = cleared(start.as_ref(), after_linux.as_ref());
        let mut expected: Value =
            serde_json::from_str(&self.model.to_manifest()).map_err(|e| e.to_string())?;
        if self.plan.plant == Some(k) {
            plant(&mut expected);
        }

        // 2. To the VM, with the macOS operations, generated as on any volume macOS writes.
        // They begin with an append to and an unaligned rewrite of a file the writer
        // made, which macOS must read through the writer's extents to do.
        let mut free = self.model.clone();
        free.set_step(Step::D);
        // macOS, mounting with owners, stores the ids a chown gives.
        free.set_stores_owner(true);
        let directed = self.rewrite_of(&free, macos_seed);
        for op in &directed {
            let _ = free.apply(op);
        }
        let mut mac_ops = directed.clone();
        mac_ops.extend(
            generate_from_macos(&free, macos_seed, self.cfg.macos_ops)
                .into_iter()
                .filter(|op| !into_fseventsd(op) && !beyond_macos_dev_t(op)),
        );
        // What the rewritten file must hold after macOS's later operations, which can reach
        // it through a case or normalisation alias or a directory above it, so the model
        // applies them rather than matching names.
        let rewritten = directed.first().and_then(Op::path).map(str::to_owned);
        let mut after = free.clone();
        for op in mac_ops.iter().skip(directed.len()) {
            let _ = after.apply(op);
        }
        // The node must still be there, under whatever name, with the same content.
        let promised = rewritten.as_ref().and_then(|p| {
            let sha = |m: &Model, p: &str| m.entries().into_iter().find(|e| e.path == p)?.sha256;
            let node = free.resolve(p).ok()?;
            let (now, _) = after.paths().into_iter().find(|(_, id)| *id == node)?;
            let content = sha(&free, p)?;
            (sha(&after, &now).as_ref() == Some(&content)).then_some(content)
        });
        let ops_file = self.dir.join(format!("{name}.ops.jsonl"));
        let lines: String = mac_ops.iter().map(|op| op.to_line() + "\n").collect();
        std::fs::write(&ops_file, lines).map_err(|e| e.to_string())?;
        let guest_image = vm.push(&self.image)?;
        let guest_ops = vm.push(&ops_file)?;

        // 3 and 4. In the VM.
        let offset = self.offset.to_string();
        let mut args = vec![
            "harness/roundtrip-guest.sh",
            &guest_image,
            &name,
            &offset,
            &guest_ops,
        ];
        if let Some(p) = &self.passphrase {
            args.push(p);
        }
        let ran = vm.run(&args);
        for suffix in [
            "fsck1.txt",
            "manifest1.json",
            "ops-results.txt",
            "fsck2.txt",
            "manifest2.json",
            "crypto1.txt",
            "crypto2.txt",
        ] {
            let _ = vm.pull(&format!("out/{name}.{suffix}"), &self.dir);
        }
        let pulled = vm.pull(&guest_image, &self.dir);
        let _ = vm.run(&["rm", "-f", &guest_image, &guest_ops]);
        ran.map_err(|e| format!("in the VM: {e}"))?;
        pulled?;
        let read = |suffix: &str| {
            std::fs::read_to_string(self.dir.join(format!("{name}.{suffix}")))
                .map_err(|e| e.to_string())
        };
        let first: Value =
            serde_json::from_str(&read("manifest1.json")?).map_err(|e| e.to_string())?;
        *macos = first["macos"].clone();
        for d in differences(&expected, &first) {
            failures.push(format!("macOS read: {d}"));
        }

        // The keys and their users are macOS's: the same before and after its session,
        // and after russet's, which wrote none of them.
        if self.passphrase.is_some() {
            let (before, after) = (read("crypto1.txt")?, read("crypto2.txt")?);
            let same = before == after && !before.trim().is_empty();
            if !same {
                failures.push(format!(
                    "the volume's crypto users changed: {before:?} before, {after:?} after"
                ));
            }
            self.crypto_users = Some(same);
        }
        // macOS's append and rewrite: both must succeed, and the file must then hold what
        // the model says, when nothing later changed it. macOS's walks find it by inode,
        // since its name can change in ways the model does not follow: macOS gives a
        // directory renamed to its own other spelling that spelling, where Linux keeps
        // the old one.
        if let Some(path) = rewritten {
            let results = read("ops-results.txt")?;
            let answers: Vec<&str> = results.lines().take(directed.len()).collect();
            if answers.iter().any(|a| *a != "ok") {
                failures.push(format!("macOS append or rewrite of {path}: {answers:?}"));
            }
            let walk = |file: &str| -> Result<Value, String> {
                serde_json::from_str(&read(file)?).map_err(|e| e.to_string())
            };
            let (first, second) = (walk("manifest1.json")?, walk("manifest2.json")?);
            let entry = |m: &Value, key: &str, want: &Value| {
                m["entries"]
                    .as_array()
                    .and_then(|e| e.iter().find(|e| &e[key] == want))
                    .cloned()
            };
            let inode =
                entry(&first, "path", &Value::from(path.as_str())).map(|e| e["inode"].clone());
            let found = inode
                .and_then(|i| entry(&second, "inode", &i))
                .and_then(|e| e["sha256"].as_str().map(str::to_owned));
            if let Some(want) = &promised
                && found.as_ref() != Some(want)
            {
                failures.push(format!(
                    "macOS's rewrite of {path} holds {found:?}, the model {want}"
                ));
            }
            self.rewrite = Some((path, promised.is_some()));
        }

        // 5. Back on Linux: russet reads what macOS wrote, and checks it.
        let second = self.dir.join(format!("{name}.manifest2.json"));
        let mut verify = Command::new(&self.cfg.russet);
        verify.args(["verify", "--manifest"]).arg(&second);
        if self.passphrase.is_some() {
            verify.arg("--passphrase-file").arg(&self.secret);
        }
        let verify = verify
            .arg(&self.image)
            .output()
            .map_err(|e| format!("russet verify: {e}"))?;
        // Differences under what the comparison allows are not differences: on main-mac as
        // a host the walk cannot list the .fseventsd that macOS keeps to root.
        let out = String::from_utf8_lossy(&verify.stdout);
        let lines: Vec<&str> = out.lines().collect();
        let differences: Vec<&str> = lines
            .split_last()
            .map_or(&[][..], |(_, rest)| rest)
            .iter()
            .copied()
            .filter(|l| !l.split(':').next().is_some_and(allowed_path))
            .collect();
        if !(verify.status.success() || verify.status.code() == Some(1) && differences.is_empty()) {
            let shown = if differences.is_empty() {
                lines.clone()
            } else {
                differences
            };
            failures.extend(shown.iter().take(20).map(|l| format!("russet verify: {l}")));
        }
        failures.extend(checker(
            &self.image,
            "after macOS",
            self.passphrase.as_deref(),
        ));
        self.queue[1] = Queue::of(&self.image, &self.written, None);
        self.cleared[1] = cleared(after_linux.as_ref(), allocated(&self.image).as_ref());
        self.model = Model::from_manifest(&read("manifest2.json")?, self.cfg.step)
            .map_err(|e| e.to_string())?;
        capture_contents(&mut self.model, &self.image, self.passphrase.as_deref())?;
        Ok(())
    }

    /// macOS's append to and unaligned rewrite of a regular file with data that the writer
    /// created in this chain, the newest first; none when there is no such file.
    fn rewrite_of(&self, model: &Model, seed: u64) -> Vec<Op> {
        let entries = model.entries();
        let Some(file) = self.created.iter().rev().find_map(|path| {
            entries
                .iter()
                .find(|e| &e.path == path && e.kind == "file" && e.size.unwrap_or(0) > 0)
        }) else {
            return Vec::new();
        };
        let size = file.size.unwrap_or(0);
        vec![
            Op::Write {
                path: file.path.clone(),
                offset: size,
                len: 5000,
                seed: splitmix64(seed ^ 2),
            },
            Op::Write {
                path: file.path.clone(),
                offset: 1,
                len: 4097,
                seed: splitmix64(seed ^ 3),
            },
        ]
    }

    /// Keeps a copy of the image and model as they are before a round, for `restore`.
    fn save(&mut self) {
        self.saved_model = Some(self.model.clone());
        let saved = self.image.with_extension("before.img");
        if !copy_sparse(&self.image, &saved) {
            let _ = std::fs::remove_file(&saved);
        }
    }

    /// Puts the image and model back as they were before the last round, so that it can
    /// run again after an interruption. Fails when there is nothing to put back.
    pub fn restore(&mut self) -> Result<(), String> {
        let saved = self.image.with_extension("before.img");
        let model = self.saved_model.take().ok_or("no saved model")?;
        std::fs::rename(&saved, &self.image)
            .map_err(|e| format!("restoring {}: {e}", self.image.display()))?;
        self.model = model;
        Ok(())
    }

    /// Removes the chain's files, once it has passed.
    pub fn clean(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The main free queue of an image's newest checkpoint. Read after the Linux side and
/// after macOS, it shows whether macOS releases or reuses the blocks russet queued.
#[derive(Clone, Copy)]
struct Queue {
    /// Blocks on the queue.
    blocks: u64,
    /// Blocks queued by the writer's transactions in this chain (`Chain::written`).
    written: u64,
    /// Blocks the session that began after xid `start.0` queued that its starting
    /// checkpoint's metadata held: allocated at mount, outside both the starting
    /// queue and all file extents. These stay queued until the session ends (#168).
    pinned: u64,
    /// The rest of what that session queued: blocks free or queued at mount and file
    /// data, eligible for release two transactions on (#109, #168).
    releasing: u64,
}

impl Queue {
    fn of(
        image: &Path,
        written: &[RangeInclusive<u64>],
        start: Option<(u64, &Bitmap, &Bitmap)>,
    ) -> Option<Queue> {
        let (blocks, entries) = queue_entries(image)?;
        let written = entries
            .iter()
            .filter(|(xid, _, _)| written.iter().any(|r| r.contains(xid)))
            .map(|(_, _, len)| len)
            .sum();
        let (mut pinned, mut releasing) = (0, 0);
        if let Some((xid, allocated, reusable)) = start {
            for &(_, paddr, len) in entries.iter().filter(|&&(x, _, _)| x > xid) {
                for block in paddr..paddr.saturating_add(len) {
                    if allocated.get(block) && !reusable.get(block) {
                        pinned += 1;
                    } else {
                        releasing += 1;
                    }
                }
            }
        }
        Some(Queue {
            blocks,
            written,
            pinned,
            releasing,
        })
    }
}

/// The allocation bitmap of `image`'s newest checkpoint, queued blocks set.
fn allocated(image: &Path) -> Option<Bitmap> {
    let container = Container::open(Arc::new(FileDevice::open(image).ok()?)).ok()?;
    let allocator = Allocator::load_with_floor(&container, 0).ok()?;
    Some(allocator.committed_bitmap().clone())
}

/// The blocks the file extents of `image`'s newest checkpoint map, attribute streams'
/// included: the data a session may release once it deletes it (#168).
fn data_bitmap(image: &Path, passphrase: Option<&str>) -> Option<Bitmap> {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(image).ok()?)).ok()?);
    let (_, sb) = container.volume_superblocks().ok()?.into_iter().next()?;
    let key = match passphrase {
        Some(p) => Some(russet_core::unlock(&container, &sb, p.as_bytes(), None).ok()?),
        None => None,
    };
    let info = container.volumes().ok()?.into_iter().next()?;
    let volume = Volume::open(Arc::clone(&container), &info, key, None).ok()?;
    let mut bitmap = Bitmap::new(container.block_count());
    let bs = u64::from(container.block_size());
    volume
        .catalog()
        .scan(&key_header(0, 0), |key, value, _| {
            // A file extent's value: its length and flags, then its first block.
            let word =
                |at: usize| Some(u64::from_le_bytes(value.get(at..at + 8)?.try_into().ok()?));
            if let (Some((_, TYPE_FILE_EXTENT, _)), Some(len), Some(start)) =
                (split_key(key), word(0), word(8))
            {
                let blocks = (len & FILE_EXTENT_LEN_MASK).div_ceil(bs);
                if start != 0 {
                    bitmap.set_range(start..start.saturating_add(blocks));
                }
            }
            Ok(true)
        })
        .ok()?;
    Some(bitmap)
}

/// The blocks allocated in `before` and free in `after`: those a session released.
fn cleared(before: Option<&Bitmap>, after: Option<&Bitmap>) -> Option<u64> {
    let (before, after) = (before?, after?);
    Some(
        (0..before.len())
            .filter(|&b| before.get(b) && !after.get(b))
            .count() as u64,
    )
}

/// From the overwrite step on, gives `model` the bytes of every regular file as `image`
/// holds them, read through the key when `passphrase` is given, so that it predicts the
/// whole content of a file the Linux side changes, as #87 compares it.
fn capture_contents(
    model: &mut Model,
    image: &Path,
    passphrase: Option<&str>,
) -> Result<(), String> {
    if model.step() < Step::Overwrite {
        return Ok(());
    }
    fn show(e: impl ToString) -> String {
        e.to_string()
    }
    let container =
        Arc::new(Container::open(Arc::new(FileDevice::open(image).map_err(show)?)).map_err(show)?);
    let (_, sb) = container
        .volume_superblocks()
        .map_err(show)?
        .into_iter()
        .next()
        .ok_or("no volume")?;
    let key = passphrase
        .map(|p| russet_core::unlock(&container, &sb, p.as_bytes(), None))
        .transpose()
        .map_err(show)?;
    let info = container
        .volumes()
        .map_err(show)?
        .into_iter()
        .next()
        .ok_or("no volume")?;
    let volume = Volume::open(Arc::clone(&container), &info, key, None).map_err(show)?;
    let mut seen = std::collections::BTreeSet::new();
    for (path, id) in model.paths() {
        let Some(node) = model.node(id) else {
            continue;
        };
        let (russet_model::Kind::File(content), Some(inode)) = (&node.kind, node.inode) else {
            continue;
        };
        // A file macOS's walk could not hash keeps a recorded base.
        if !seen.insert(id) || content.sha256().is_none() {
            continue;
        }
        let mut bytes = vec![0; usize::try_from(content.size()).map_err(|e| e.to_string())?];
        if volume
            .read(russet_core::InodeId(inode), 0, &mut bytes)
            .map_err(show)?
            != bytes.len()
        {
            return Err(format!("{path}: short read"));
        }
        model
            .capture_file_data(id, bytes.into())
            .map_err(|_| format!("{path}: the image's content differs from its manifest"))?;
    }
    Ok(())
}

/// The space counters of `image`'s newest checkpoint, for the soak (#75) to follow from
/// round to round: the main device's free blocks (with its queue), the internal pool's
/// queue, the space manager's reserve allocation count, the transaction id, the volume's
/// own allocation count, and the blocks its files' data streams map (`data_blocks`). The
/// volume is read through the key when `passphrase` is given.
fn space(image: &Path, passphrase: Option<&str>) -> Value {
    // The internal pool's free queue comes before the main device's.
    const SFQ_IP: usize = 0;
    let read = || -> Option<Value> {
        let container = Arc::new(Container::open(Arc::new(FileDevice::open(image).ok()?)).ok()?);
        let head = container.space_manager().ok()?;
        let (_, sb) = container.volume_superblocks().ok()?.into_iter().next()?;
        let key = match passphrase {
            Some(p) => Some(russet_core::unlock(&container, &sb, p.as_bytes(), None).ok()?),
            None => None,
        };
        let info = container.volumes().ok()?.into_iter().next()?;
        let volume = Volume::open(Arc::clone(&container), &info, key, None).ok()?;
        Some(serde_json::json!({
            "free_blocks": container.free_blocks().ok()?,
            "ip_queue": head.free_queues.get(SFQ_IP)?.count.get(),
            "reserve_alloc": head.fs_reserve_alloc_count.get(),
            "xid": container.xid(),
            "volume_alloc": volume.superblock().alloc_count.get(),
            "data_blocks": data_blocks(&volume, u64::from(container.block_size()))?,
        }))
    };
    read().unwrap_or(Value::Null)
}

/// The blocks mapped by the data streams of the regular files reachable from the root,
/// counted once per inode, holes left out. A clone's shared blocks count once for each
/// file, and a compressed file's resource fork is not counted.
fn data_blocks(volume: &Volume, block: u64) -> Option<u64> {
    let mut seen = std::collections::BTreeSet::new();
    let mut todo = vec![volume.root()];
    let mut total = 0u64;
    while let Some(dir) = todo.pop() {
        let mut entries = Vec::new();
        volume
            .read_dir(dir, None, &mut |e, _| {
                entries.push((e.id, e.kind));
                true
            })
            .ok()?;
        for (id, kind) in entries {
            if !seen.insert(id) {
                continue;
            }
            match kind {
                FileKind::Dir => todo.push(id),
                FileKind::File => {
                    let stream = volume.inode(id).ok()?.stream();
                    for m in volume.map(stream, 0, stream.size).ok()? {
                        if let Mapping::Data { len, .. } = m {
                            total = total.saturating_add(len.div_ceil(block));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Some(total)
}

/// A main-queue entry: the xid that freed it, its first block and its length in blocks.
pub type QueueEntry = (u64, u64, u64);

/// The main free queue of `image`'s newest checkpoint: its block count and its entries.
pub fn queue_entries(image: &Path) -> Option<(u64, Vec<QueueEntry>)> {
    let container = Container::open(Arc::new(FileDevice::open(image).ok()?)).ok()?;
    let head = container.space_manager().ok()?;
    let main = head.free_queues.get(SFQ_MAIN)?;
    // The tree is ephemeral: its nodes are found through the checkpoint's mappings.
    let place = |oid: u64| {
        container
            .checkpoint_mappings()
            .iter()
            .find(|m| m.oid.get() == oid)
            .map_or(oid, |m| m.paddr.get())
    };
    let word = |b: &[u8]| Some(u64::from_le_bytes(b.get(..8)?.try_into().ok()?));
    let sizes = FixedSizes { key: 16, val: 8 };
    let mut entries = Vec::new();
    let mut todo = vec![main.tree_oid.get()];
    while let Some(oid) = todo.pop().filter(|&oid| oid != 0) {
        let addr = place(oid);
        let bytes = container
            .blocks()
            .read(addr, container.block_size() as usize, "free queue")
            .ok()?;
        let node = Node::decode(addr, bytes, Some(sizes)).ok()?;
        for i in 0..node.len() {
            let (key, value) = (node.key(i)?, node.value(i)?);
            if node.level() > 0 {
                todo.push(word(value)?);
            } else {
                // A ghost, with no value, is one block.
                let len = if value.is_empty() { 1 } else { word(value)? };
                let paddr = word(key.get(8..)?)?;
                entries.push((word(key)?, paddr, len));
            }
        }
    }
    Some((main.count.get(), entries))
}

fn newest_xid(image: &Path) -> Result<u64, String> {
    let device = FileDevice::open(image).map_err(|e| e.to_string())?;
    Container::open(Arc::new(device))
        .map(|c| c.xid())
        .map_err(|e| e.to_string())
}

/// The full checker's findings on `image`, as failures; `passphrase` unlocks an
/// encrypted volume, which is then checked whole.
fn checker(image: &Path, when: &str, passphrase: Option<&str>) -> Vec<String> {
    let container = match FileDevice::open(image)
        .map_err(|e| e.to_string())
        .and_then(|d| Container::open(Arc::new(d)).map_err(|e| e.to_string()))
    {
        Ok(c) => c,
        Err(e) => return vec![format!("check {when}: {e}")],
    };
    let mut keys = Vec::new();
    if let Some(passphrase) = passphrase {
        match container
            .volume_superblocks()
            .map_err(|e| e.to_string())
            .and_then(|v| {
                let (index, sb) = v.into_iter().next().ok_or("no volume")?;
                let key = russet_core::unlock(&container, &sb, passphrase.as_bytes(), None)
                    .map_err(|e| e.to_string())?;
                Ok((index, key))
            }) {
            Ok(key) => keys.push(key),
            Err(e) => return vec![format!("check {when}: unlock: {e}")],
        }
    }
    let report = check::full(&container, &keys);
    report
        .findings
        .iter()
        .map(|f| format!("check {when}: {f}"))
        .collect()
}

/// Tells the model a file holds other content: the first file with a known hash, outside
/// what the comparison allows macOS to change (such as `.fseventsd`, which sorts first),
/// gets a different one. A round with this must fail.
fn plant(expected: &mut Value) {
    let chosen = |e: &Value| {
        e["type"] == "file"
            && e["sha256"].is_string()
            && !e["path"].as_str().is_some_and(allowed_path)
    };
    if let Some(entry) = expected["entries"]
        .as_array_mut()
        .and_then(|e| e.iter_mut().find(|e| chosen(e)))
    {
        entry["sha256"] = Value::from("0".repeat(64));
    }
}

/// Copies `from` to `to` keeping its holes; whether it worked.
fn copy_sparse(from: &Path, to: &Path) -> bool {
    let sparse = if cfg!(target_os = "linux") {
        "--sparse=always"
    } else {
        "-c"
    };
    Command::new("cp")
        .arg(sparse)
        .arg(from)
        .arg(to)
        .status()
        .is_ok_and(|s| s.success())
}

/// Gunzips `gz` into `out`, leaving zero-filled megabytes as holes.
pub fn unpack(gz: &Path, out: &Path) -> Result<(), String> {
    let mut input =
        flate2::read::GzDecoder::new(File::open(gz).map_err(|e| format!("{}: {e}", gz.display()))?);
    let mut file = File::create(out).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 20];
    let mut len = 0u64;
    loop {
        let mut filled = 0;
        while filled < buf.len() {
            match input.read(&mut buf[filled..]).map_err(|e| e.to_string())? {
                0 => break,
                n => filled += n,
            }
        }
        if filled == 0 {
            break;
        }
        let chunk = &buf[..filled];
        if chunk.iter().all(|&b| b == 0) {
            file.seek(SeekFrom::Current(filled as i64))
                .map_err(|e| e.to_string())?;
        } else {
            file.write_all(chunk).map_err(|e| e.to_string())?;
        }
        len += filled as u64;
    }
    file.set_len(len).map_err(|e| e.to_string())
}

/// Whether `op` names a path that macOS keeps to root, such as `.fseventsd` and what is
/// in it. On a host target the walk cannot list those, so the model rebuilt from its
/// manifest would forget what the Linux operations put there; there they are dropped.
fn hidden_from_the_walk(op: &Op) -> bool {
    let to = match op {
        Op::Rename { to, .. } | Op::Link { to, .. } => Some(to.as_str()),
        _ => None,
    };
    op.path().into_iter().chain(to).any(allowed_path)
}

/// Whether `op` renames something into `.fseventsd`, under any case. fseventsd reopens
/// its newest log there by name, and with a FIFO renamed over that log macOS's own
/// unmount waits forever (the step B gate met it on macOS 27, and a run of macOS alone
/// on the fixture shows it), so neither side's operations do this.
fn into_fseventsd(op: &Op) -> bool {
    matches!(op, Op::Rename { to, .. } if to.to_ascii_lowercase().starts_with(".fseventsd/"))
}

/// Whether `op` makes a device node whose number macOS's `dev_t`, an 8-bit major and a
/// 24-bit minor, cannot hold. The Linux side keeps such operations, which the mount must
/// refuse with EINVAL, as the model says. On macOS `makedev` wraps the number instead, so
/// `mknod` makes a device of another number, such as 0 for major 256, and macOS's own
/// `fsck_apfs -W` then warns of a zero device number: the stage 1 gate (#75) met it.
fn beyond_macos_dev_t(op: &Op) -> bool {
    matches!(op, Op::Mknod { kind: NodeKind::Chardev | NodeKind::Blockdev, major, minor, .. }
        if *major > 0xff || *minor > 0x00ff_ffff)
}

/// On a host target macOS's walk runs as the user, who cannot look inside a directory
/// left without u+rx (`apply-ops.py` skips such a chmod for the same reason). There the
/// Linux operations keep those bits in every mode they give, so a directory keeps them.
fn keep_searchable(op: &mut Op) {
    if let Op::Mkdir { mode, .. } | Op::Chmod { mode, .. } = op {
        *mode |= 0o500;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gate (#72) met a directory russet made in `.fseventsd`, which the walk on
    /// main-mac left out, so the next round's model said ENOENT where the writer, which
    /// found it, said EPERM.
    #[test]
    fn a_host_leaves_what_macos_keeps_to_root_alone() {
        let ops = [
            Op::Mkdir {
                path: ".fseventsd/x y".into(),
                mode: 0o755,
            },
            Op::Rename {
                from: "a".into(),
                to: ".fseventsd/a".into(),
            },
            Op::Rmdir {
                path: ".fseventsd".into(),
            },
            Op::Rename {
                from: "a".into(),
                to: "b".into(),
            },
            Op::Commit,
        ];
        let kept: Vec<_> = ops.iter().filter(|op| !hidden_from_the_walk(op)).collect();
        assert_eq!(kept, [&ops[3], &ops[4]]);
    }

    /// The step B gate (#74) met macOS's unmount hung on a FIFO renamed over a log.
    #[test]
    fn nothing_is_renamed_into_fseventsd() {
        let rename = |to: &str| Op::Rename {
            from: "special/fifo".into(),
            to: to.into(),
        };
        let ops = [
            rename(".fseventsd/00000000002f1968"),
            rename(".FSEventsD/x"),
            rename("fseventsd/x"),
            Op::Mkdir {
                path: ".fseventsd/x y".into(),
                mode: 0o755,
            },
        ];
        let kept: Vec<_> = ops.iter().filter(|op| !into_fseventsd(op)).collect();
        assert_eq!(kept, [&ops[2], &ops[3]]);
    }

    /// The stage 1 gate (#75) met a char device of major 256 that macOS made as 0.
    #[test]
    fn macos_is_given_no_device_number_its_dev_t_cannot_hold() {
        let node = |kind, major, minor| Op::Mknod {
            path: "n".into(),
            kind,
            mode: 0o666,
            major,
            minor,
        };
        let ops = [
            node(NodeKind::Chardev, 256, 0),
            node(NodeKind::Blockdev, 1, 0x0100_0000),
            node(NodeKind::Chardev, 255, 0x00ff_ffff),
            node(NodeKind::Fifo, 0, 0),
        ];
        let kept: Vec<_> = ops.iter().filter(|op| !beyond_macos_dev_t(op)).collect();
        assert_eq!(kept, [&ops[2], &ops[3]]);
    }

    /// The gate (#72) met a directory chmodded to 0600 by russet, which the walk on
    /// main-mac could list but not look inside.
    #[test]
    fn a_host_keeps_directories_searchable_and_leaves_other_ops_alone() {
        let mut ops = [
            Op::Mkdir {
                path: "d".into(),
                mode: 0o600,
            },
            Op::Chmod {
                path: "d".into(),
                mode: 0o000,
            },
            Op::Create {
                path: "f".into(),
                mode: 0o600,
            },
        ];
        ops.iter_mut().for_each(keep_searchable);
        assert_eq!(
            ops,
            [
                Op::Mkdir {
                    path: "d".into(),
                    mode: 0o700
                },
                Op::Chmod {
                    path: "d".into(),
                    mode: 0o500
                },
                Op::Create {
                    path: "f".into(),
                    mode: 0o600
                },
            ]
        );
    }

    fn template(name: &str) -> (Model, Value) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../fixtures/out/{name}.manifest.json"));
        let text = std::fs::read_to_string(path).unwrap();
        (
            Model::from_manifest(&text, Step::A).unwrap(),
            serde_json::from_str(&text).unwrap(),
        )
    }

    /// Round one compares the template's own model with what macOS reads of the
    /// untouched image, which is the template's manifest: nothing may differ, and a
    /// planted fault must.
    #[test]
    fn a_template_matches_itself_and_a_planted_fault_does_not() {
        for name in ["plain-ci", "plain-cs", "gpt"] {
            let (model, manifest) = template(name);
            let mut expected: Value = serde_json::from_str(&model.to_manifest()).unwrap();
            assert_eq!(
                differences(&expected, &manifest),
                Vec::<String>::new(),
                "{name}"
            );
            // As after a read-write mount: a file under .fseventsd, which sorts first.
            let mut event = expected["entries"][0].clone();
            event["path"] = Value::from(".fseventsd/0000000000000001");
            event["type"] = Value::from("file");
            event["sha256"] = Value::from("ab".repeat(32));
            expected["entries"].as_array_mut().unwrap().insert(0, event);
            plant(&mut expected);
            let found = differences(&expected, &manifest);
            assert!(
                found.len() == 1 && found[0].contains("sha256"),
                "{name}: {found:?}"
            );
        }
    }

    /// apply-ops.py regenerates write and attribute contents as the model does.
    #[test]
    fn the_guest_writes_the_bytes_the_model_expects() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../guest/apply-ops.py");
        let code = format!(
            "import runpy, sys; m = runpy.run_path({:?}); sys.stdout.write(m['data'](12345, 1000).hex() + m['data'](2**63 + 7, 13).hex())",
            script.to_string_lossy()
        );
        let out = Command::new("python3")
            .args(["-I", "-c", &code])
            .output()
            .unwrap();
        let mut want = russet_model::content::data(12345, 1000);
        want.extend(russet_model::content::data((1 << 63) + 7, 13));
        let want: String = want.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            want,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
