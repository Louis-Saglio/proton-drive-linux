//! Bounded memory: a 64 MiB file downloads without ever holding more than a few blocks.
//!
//! Measured in bytes of heap, not in resident memory: a counting global allocator
//! (`peak_alloc`) gives the live bytes and their peak, which is reset just before the download.
//! The resident set measured before (ticket 006) also counted what the system allocator keeps for
//! later and varied with the load of the machine (once 35 MiB for a 32 MiB bound); heap bytes do
//! not depend on either. Alone in its test binary, so that no other test allocates meanwhile; the
//! fake server, in the same process, already holds the encrypted file before the measure starts,
//! and its copy of the block it serves counts in the peak.

#![cfg(test)]

mod common;

use std::io::Write;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{BLOCK_SIZE, ContentOptions, FakeProton};
use pdrive_proton::account::{ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::drive::{DriveClient, list_folder, open_my_files};
use pdrive_proton::sandbox::Sandbox;

#[global_allocator]
static HEAP: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc;

const FILE_SIZE: usize = 64 * 1024 * 1024;

/// Counts what is written and keeps nothing.
struct Counter(u64);

impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_64_mib_file_downloads_holding_a_few_blocks_at_most() {
    let mut id = String::new();
    let (user, _) = alice_with_drive_and_key(|builder| {
        let root = builder.root();
        // Incompressible and different in every block.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let content: Vec<u8> = (0..FILE_SIZE)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect();
        id = builder
            .file_with_content(&root, "big.bin", &content, &ContentOptions::current())
            .unwrap();
    });
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();
    let my_files = open_my_files(&client, &account).unwrap();
    let file = list_folder(&client, &account, &my_files, my_files.root())
        .unwrap()
        .into_iter()
        .find(|child| child.node().link_id.as_str() == id)
        .unwrap();
    let drive = DriveClient::new(&client, &account, &my_files, Sandbox::Unrestricted);
    let mut counter = Counter(0);

    let before = HEAP.current_usage();
    HEAP.reset_peak_usage();
    let report = drive
        .download(file.node(), my_files.root(), &mut counter)
        .unwrap();
    let growth = HEAP.peak_usage().saturating_sub(before);

    assert_eq!(report.size, ByteCount::new(FILE_SIZE as u64));
    assert_eq!(counter.0, FILE_SIZE as u64);
    assert_eq!(report.blocks, FILE_SIZE / BLOCK_SIZE);
    eprintln!(
        "peak heap growth during the download: {} KiB",
        growth / 1024
    );
    // One block at a time on each side: the fake's copy of the block it serves, pdrive's
    // response buffer, the decryption's working buffer and the plaintext. Measured on
    // 2026-11-28: 20 801 KiB, the same on every run (about five blocks). Holding the file would
    // take 64 MiB at least; a few blocks is the design (ARCHITECTURE § 4.5).
    let bound = 6 * BLOCK_SIZE;
    assert!(
        growth < bound,
        "the download grew the heap by {growth} bytes at its peak (bound: {bound})"
    );
}
