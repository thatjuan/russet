//! Restore only the bootstrap block of a regular APFS image.

use std::path::Path;
use std::sync::Arc;

use russet_core::device::{ALIGN, ReadWrite};
use russet_core::recovery::BlockZeroRecovery;
use russet_core::{BlockDevice, FileDevice, Result, WritableDevice};

pub fn block_zero(image: &Path, write: bool) -> Result<()> {
    let writer = write
        .then(|| FileDevice::<ReadWrite>::open_image_rw(image).map(Arc::new))
        .transpose()?;
    let device: Arc<dyn BlockDevice> = match &writer {
        Some(writer) => writer.clone(),
        None => Arc::new(FileDevice::open_image(image)?),
    };
    let Some(plan) = BlockZeroRecovery::plan(device)? else {
        println!("Block 0 already has a valid superblock.");
        return Ok(());
    };
    if !plan.offset.is_multiple_of(ALIGN as u64) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "APFS partition starts at byte {}, which is not 4 KiB-aligned",
                plan.offset
            ),
        )
        .into());
    }
    plan.check_replacement()?;
    let action = if let Some(writer) = writer {
        writer.write_at(plan.offset, &plan.replacement)?;
        writer.flush()?;
        "Repaired"
    } else {
        "Would repair"
    };
    println!(
        "{action} block 0 at byte {} from checkpoint block {} (xid {}).",
        plan.offset,
        plan.checkpoint_block,
        plan.xid()
    );
    Ok(())
}
