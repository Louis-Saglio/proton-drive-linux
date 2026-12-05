//! Names of conflict copies (`DEVELOPER_GUIDE` § Conflicts and conflicted-copy names).

#![cfg(test)]

use std::collections::HashSet;

use pdrive_engine::conflict_name::{
    ConflictLabel, ConflictTime, DeviceName, InvalidDeviceName, conflict_copy_name,
    is_conflict_copy_name, is_swap_name_of, swap_name,
};
use pdrive_engine::{NodeKind, NodeName};

fn label() -> ConflictLabel {
    ConflictLabel {
        device: DeviceName::new("laptop".to_owned()).unwrap(),
        time: ConflictTime::new(2026, 11, 28, 14, 30, 5).unwrap(),
    }
}

fn name(text: &str) -> NodeName {
    NodeName::new(text.to_owned()).unwrap()
}

fn copy(original: &str, kind: NodeKind, taken: &[&str]) -> String {
    let taken: HashSet<NodeName> = taken.iter().map(|text| name(text)).collect();
    conflict_copy_name(&name(original), kind, &label(), &taken)
        .unwrap()
        .as_str()
        .to_owned()
}

#[test]
fn keeps_the_extension_of_a_file() {
    assert_eq!(
        copy("rapport.pdf", NodeKind::File, &[]),
        "rapport (conflicted copy laptop 2026-11-28 143005).pdf"
    );
}

#[test]
fn only_the_last_extension_is_kept_apart() {
    assert_eq!(
        copy("archive.tar.gz", NodeKind::File, &[]),
        "archive.tar (conflicted copy laptop 2026-11-28 143005).gz"
    );
}

#[test]
fn a_file_without_extension_gets_the_marker_at_the_end() {
    assert_eq!(
        copy("Makefile", NodeKind::File, &[]),
        "Makefile (conflicted copy laptop 2026-11-28 143005)"
    );
}

#[test]
fn a_hidden_file_has_no_extension() {
    assert_eq!(
        copy(".bashrc", NodeKind::File, &[]),
        ".bashrc (conflicted copy laptop 2026-11-28 143005)"
    );
}

#[test]
fn a_trailing_dot_is_no_extension() {
    assert_eq!(
        copy("notes.", NodeKind::File, &[]),
        "notes. (conflicted copy laptop 2026-11-28 143005)"
    );
}

#[test]
fn a_folder_never_has_an_extension() {
    assert_eq!(
        copy("photos.2024", NodeKind::Folder, &[]),
        "photos.2024 (conflicted copy laptop 2026-11-28 143005)"
    );
}

#[test]
fn an_absurdly_long_extension_is_part_of_the_name() {
    let original = format!("a.{}", "x".repeat(80));
    assert_eq!(
        copy(&original, NodeKind::File, &[]),
        format!("{original} (conflicted copy laptop 2026-11-28 143005)")
    );
}

#[test]
fn a_taken_name_gets_a_number() {
    let first = "b (conflicted copy laptop 2026-11-28 143005).txt";
    let second = "b (conflicted copy laptop 2026-11-28 143005 2).txt";
    assert_eq!(copy("b.txt", NodeKind::File, &[first]), second);
    assert_eq!(
        copy("b.txt", NodeKind::File, &[first, second]),
        "b (conflicted copy laptop 2026-11-28 143005 3).txt"
    );
}

#[test]
fn a_long_name_is_cut_to_255_bytes_and_keeps_its_extension() {
    let original = format!("{}.txt", "n".repeat(251));
    let result = copy(&original, NodeKind::File, &[]);
    assert_eq!(result.len(), 255);
    assert!(result.ends_with(" (conflicted copy laptop 2026-11-28 143005).txt"));
    assert!(result.starts_with("nnnn"));
}

#[test]
fn a_long_multibyte_name_is_cut_at_a_character_boundary() {
    // 3-byte characters: the cut cannot fall on a byte boundary that splits one.
    let original = format!("{}.md", "€".repeat(84));
    let result = copy(&original, NodeKind::File, &[]);
    assert!(result.len() <= 255);
    assert!(result.ends_with(").md"));
    let stem = result.split(" (conflicted").next().unwrap();
    assert!(stem.chars().all(|character| character == '€'));
    assert!(255 - result.len() < 3, "as many characters as fit");
}

#[test]
fn a_long_name_with_a_number_still_fits() {
    let original = format!("{}.txt", "n".repeat(251));
    let first = copy(&original, NodeKind::File, &[]);
    let second = copy(&original, NodeKind::File, &[&first]);
    assert!(second.len() <= 255);
    assert!(second.ends_with(" 2).txt"));
}

#[test]
fn device_names_are_checked() {
    assert_eq!(
        DeviceName::new(String::new()),
        Err(InvalidDeviceName::Empty)
    );
    assert_eq!(
        DeviceName::new("a/b".to_owned()),
        Err(InvalidDeviceName::ForbiddenCharacter)
    );
    assert_eq!(
        DeviceName::new("a\nb".to_owned()),
        Err(InvalidDeviceName::ForbiddenCharacter)
    );
    assert_eq!(
        DeviceName::new("x".repeat(65)),
        Err(InvalidDeviceName::TooLong)
    );
    assert!(DeviceName::new("x".repeat(64)).is_ok());
}

#[test]
fn the_longest_device_name_and_extension_leave_room_for_the_name() {
    let label = ConflictLabel {
        device: DeviceName::new("d".repeat(64)).unwrap(),
        time: ConflictTime::new(9999, 12, 31, 23, 59, 59).unwrap(),
    };
    let extension = format!(".{}", "e".repeat(63));
    let original = name(&format!("{}{extension}", "s".repeat(255 - extension.len())));
    let result = conflict_copy_name(&original, NodeKind::File, &label, &HashSet::new()).unwrap();
    assert!(result.as_str().len() <= 255);
    assert!(result.as_str().starts_with(&"s".repeat(60)));
    assert!(result.as_str().ends_with(&extension));
}

#[test]
fn conflict_times_are_checked() {
    assert!(ConflictTime::new(2024, 2, 29, 0, 0, 0).is_ok());
    assert!(ConflictTime::new(2026, 2, 29, 0, 0, 0).is_err());
    assert!(ConflictTime::new(1900, 2, 29, 0, 0, 0).is_err());
    assert!(ConflictTime::new(2000, 2, 29, 0, 0, 0).is_ok());
    assert!(ConflictTime::new(2026, 4, 31, 0, 0, 0).is_err());
    assert!(ConflictTime::new(2026, 13, 1, 0, 0, 0).is_err());
    assert!(ConflictTime::new(2026, 1, 1, 24, 0, 0).is_err());
    assert!(ConflictTime::new(0, 1, 1, 0, 0, 0).is_err());
}

#[test]
fn swap_names_are_hidden_and_free() {
    let taken: HashSet<NodeName> = [name(".pdrive-swap-1-a")].into_iter().collect();
    assert_eq!(
        swap_name(&name("a"), &taken).unwrap().as_str(),
        ".pdrive-swap-2-a"
    );
    let long = name(&"z".repeat(255));
    assert_eq!(
        swap_name(&long, &HashSet::new()).unwrap().as_str().len(),
        255
    );
}

/// A row already parked for this name keeps its parking name: a new one every cycle would never
/// settle.
#[test]
fn parking_names_are_recognized_as_such() {
    let original = name("a");
    assert!(is_swap_name_of(&name(".pdrive-swap-1-a"), &original));
    assert!(is_swap_name_of(&name(".pdrive-swap-12-a"), &original));
    assert!(!is_swap_name_of(&name(".pdrive-swap-0-a"), &original));
    assert!(!is_swap_name_of(&name(".pdrive-swap-01-a"), &original));
    assert!(!is_swap_name_of(&name(".pdrive-swap-1-b"), &original));
    assert!(!is_swap_name_of(&name(".pdrive-swap--a"), &original));
    assert!(!is_swap_name_of(&name("a"), &original));
    let long = name(&"é".repeat(127));
    let parked = swap_name(&long, &HashSet::new()).unwrap();
    assert!(is_swap_name_of(&parked, &long));
}

/// A host name may hold parentheses: the copies this machine makes are still its copies.
#[test]
fn a_device_name_with_parentheses_still_makes_recognized_copies() {
    for device in ["laptop (work)", "a)b", "x) (conflicted copy y"] {
        let label = ConflictLabel {
            device: DeviceName::new(device.to_owned()).unwrap(),
            ..label()
        };
        let made =
            conflict_copy_name(&name("a.txt"), NodeKind::File, &label, &HashSet::new()).unwrap();
        assert!(is_conflict_copy_name(&made), "{made:?}");
    }
}

#[test]
fn the_names_it_gives_are_recognized_as_conflict_copies_and_only_those() {
    let mut taken: Vec<String> = Vec::new();
    for original in ["rapport.pdf", "notes", ".bashrc", "archive.tar.gz"] {
        for _ in 0..3 {
            let refs: Vec<&str> = taken.iter().map(String::as_str).collect();
            let made = copy(original, NodeKind::File, &refs);
            assert!(is_conflict_copy_name(&name(&made)), "{made}");
            taken.push(made);
        }
    }
    let spaced = ConflictLabel {
        device: DeviceName::new("alice's laptop".to_owned()).unwrap(),
        ..label()
    };
    let made =
        conflict_copy_name(&name("a.txt"), NodeKind::File, &spaced, &HashSet::new()).unwrap();
    assert!(is_conflict_copy_name(&made), "{made:?}");
    for plain in [
        "rapport.pdf",
        "rapport (copy).pdf",
        "rapport (conflicted copy).pdf",
        // Another tool's conflict name: no time.
        "demo (Thor's conflicted copy 2014-09-14).png",
        "x (conflicted copy laptop 2026-11-28 14300).txt",
        "x (conflicted copy 2026-11-28 143005).txt",
        "x (conflicted copy laptop 2026-11-28 143005",
    ] {
        assert!(!is_conflict_copy_name(&name(plain)), "{plain}");
    }
}
