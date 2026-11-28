//! Bounded memory: a 64 MiB file uploads without ever holding more than a few blocks.
//!
//! Measured in bytes of heap with a counting global allocator (`peak_alloc`), as for the
//! download (`download_memory.rs`): deterministic, whatever the load of the machine. Alone in its
//! test binary, so that no other test allocates meanwhile. The source generates its bytes as they
//! are read, and the fake server, in the same process, keeps only the hash of the blocks it
//! receives (`discard_uploaded_content`), so that neither holds the file; the fake's copy of the
//! block it is receiving still counts in the peak.

#![cfg(test)]

mod common;

use std::io::Read;

use common::{alice_with_drive_and_key, fast_policy, memory_client};
use fake_proton::FakeProton;
use pdrive_proton::account::{ByteCount, fetch_user_info, unlock_account_keys};
use pdrive_proton::drive::{ClientUid, DriveClient, NewName, UPLOAD_BLOCK_SIZE, open_my_files};
use pdrive_proton::sandbox::Sandbox;

#[global_allocator]
static HEAP: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc;

const FILE_SIZE: usize = 64 * 1024 * 1024;

/// `remaining` incompressible bytes, different in every block, made as they are read.
struct Generated {
    remaining: usize,
    state: u64,
}

impl Read for Generated {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let length = buffer.len().min(self.remaining);
        for byte in &mut buffer[..length] {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            *byte = self.state.to_le_bytes()[0];
        }
        self.remaining -= length;
        Ok(length)
    }
}

#[test]
fn a_64_mib_file_uploads_holding_a_few_blocks_at_most() {
    let (user, _) = alice_with_drive_and_key(|_| {});
    let fake = FakeProton::start(user).unwrap();
    fake.discard_uploaded_content();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let info = fetch_user_info(&client).unwrap();
    let account = unlock_account_keys(&client, &info.keys).unwrap();
    let my_files = open_my_files(&client, &account).unwrap();
    let drive = DriveClient::new(&client, &account, &my_files, Sandbox::Unrestricted);
    let mut source = Generated {
        remaining: FILE_SIZE,
        state: 0x2545_F491_4F6C_DD1D,
    };
    let client_uid = ClientUid::generate().unwrap();

    let before = HEAP.current_usage();
    HEAP.reset_peak_usage();
    let uploaded = drive
        .upload_new(
            my_files.root(),
            &NewName::new("big.bin".to_owned()).unwrap(),
            &mut source,
            ByteCount::new(FILE_SIZE as u64),
            None,
            &client_uid,
        )
        .unwrap();
    let growth = HEAP.peak_usage().saturating_sub(before);

    assert_eq!(uploaded.size, ByteCount::new(FILE_SIZE as u64));
    assert_eq!(uploaded.blocks, FILE_SIZE / UPLOAD_BLOCK_SIZE);
    eprintln!("peak heap growth during the upload: {} KiB", growth / 1024);
    // One block at a time: its plaintext, its encrypted copy framed for the storage, its
    // decryption while it is checked, and on the fake's side the request it receives. Measured
    // on 2026-11-28: 20 856 KiB, the same on every run (about five blocks).
    let bound = 6 * UPLOAD_BLOCK_SIZE;
    assert!(
        growth < bound,
        "the upload grew the heap by {growth} bytes at its peak (bound: {bound})"
    );
}
