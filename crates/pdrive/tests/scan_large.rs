//! A scan of 50 000 files (ticket 012): its duration and its heap, measured with a counting
//! global allocator (`peak_alloc`), alone in its test binary so that no other test allocates
//! meanwhile. The numbers are printed (`--nocapture`) and recorded in the ticket.

#![cfg(test)]

use std::time::Instant;

use pdrive::local::scan::{HashPolicy, scan};
use pdrive_engine::LocalEntryKind;

#[global_allocator]
static HEAP: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc;

const TOP_FOLDERS: usize = 10;
const SUBFOLDERS: usize = 25;
const FILES_PER_FOLDER: usize = 200;
const FILES: usize = TOP_FOLDERS * SUBFOLDERS * FILES_PER_FOLDER;

#[test]
fn fifty_thousand_files_are_scanned_in_bounded_time_and_memory() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let generated = Instant::now();
    for top in 0..TOP_FOLDERS {
        for sub in 0..SUBFOLDERS {
            let folder = root
                .join(format!("folder {top:02}"))
                .join(format!("subfolder {sub:02}"));
            std::fs::create_dir_all(&folder).unwrap();
            for file in 0..FILES_PER_FOLDER {
                std::fs::write(
                    folder.join(format!("document number {file:04}.txt")),
                    format!("{top} {sub} {file}"),
                )
                .unwrap();
            }
        }
    }
    let generated = generated.elapsed();

    HEAP.reset_peak_usage();
    let before = HEAP.current_usage();
    let started = Instant::now();
    let scanned = scan(root, &HashPolicy::default()).unwrap();
    let elapsed = started.elapsed();
    let peak = HEAP.peak_usage().saturating_sub(before);
    let kept = HEAP.current_usage().saturating_sub(before);

    let entries = scanned.observation.entries();
    assert_eq!(entries.len(), FILES + TOP_FOLDERS * (1 + SUBFOLDERS));
    assert_eq!(
        entries
            .iter()
            .filter(|entry| matches!(entry.kind, LocalEntryKind::File(_)))
            .count(),
        FILES
    );
    eprintln!(
        "generated {FILES} files in {generated:.2?}; scanned in {elapsed:.2?}; heap: peak {:.1} MiB, \
         observation {:.1} MiB ({} bytes per entry)",
        mib(peak),
        mib(kept),
        kept / entries.len()
    );
    // ARCHITECTURE § 5 budgets about 200 bytes per entry for the observation; the walk's own
    // bookkeeping comes on top while it runs.
    assert!(kept / entries.len() < 300, "{kept} bytes kept");
    assert!(peak < 48 * 1024 * 1024, "{peak} bytes at the peak");
    // The gate's debug build on a loaded machine: a generous bound, far above what is measured.
    assert!(elapsed.as_secs() < 10, "{elapsed:?}");
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a byte count shown in MiB with one decimal"
)]
fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}
