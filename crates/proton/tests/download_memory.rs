//! Bounded memory: a 64 MiB file downloads without ever holding more than a couple of blocks.
//!
//! Measured on the process itself: the peak resident set (`VmHWM`) is reset just before the
//! download (`/proc/self/clear_refs`, Linux ≥ 4.0) and read after it. A counting allocator would
//! need `unsafe`, which the workspace forbids. Alone in its test binary, so that no other test
//! allocates meanwhile; the fake server, in the same process, already holds the encrypted file
//! before the measure starts, and serves one block at a time.

#![cfg(test)]

mod common;

use std::io::Write;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::{BLOCK_SIZE, ContentOptions, FakeProton};
use pdrive_proton::account::{ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::drive::{DriveClient, list_folder, open_my_files};
use pdrive_proton::sandbox::Sandbox;

const FILE_SIZE: usize = 64 * 1024 * 1024;

/// `VmRSS` or `VmHWM` of this process, in bytes.
fn memory(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with(field)).unwrap();
    let kib: u64 = line
        .trim_start_matches(field)
        .trim_start_matches(':')
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .unwrap();
    kib * 1024
}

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

    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = memory("VmRSS");
    let report = drive
        .download(file.node(), my_files.root(), &mut counter)
        .unwrap();
    let peak = memory("VmHWM");

    assert_eq!(report.size, ByteCount::new(FILE_SIZE as u64));
    assert_eq!(counter.0, FILE_SIZE as u64);
    assert_eq!(report.blocks, FILE_SIZE / BLOCK_SIZE);
    let growth = peak.saturating_sub(before);
    eprintln!("peak growth during the download: {} KiB", growth / 1024);
    // One block in flight on each side: its encrypted copy in the fake's answer and in pdrive's
    // buffer, its plaintext, the decryption's own buffers, and what the allocator of each
    // thread keeps for the next block. Measured on 2026-11-28: about 25 MiB, the same for files
    // of 16, 64 and 160 MiB. Holding the file would take 64 MiB at least.
    let bound = 8 * BLOCK_SIZE as u64;
    assert!(
        growth < bound,
        "the download grew the process by {growth} bytes (bound: {bound})"
    );
}
