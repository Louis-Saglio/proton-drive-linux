//! The sandbox guard of the real-account tests (BRIEF, « Essais sur le vrai compte de Louis »;
//! ARCHITECTURE § 14): in test mode, pdrive may write in, and download from, one folder only,
//! `proton-drive-linux-tests/` at the root of "My files".
//!
//! The rules are pure functions over what the caller saw and what the server says; the
//! `DriveClient` (`drive.rs`) applies them before every write or download, in two steps:
//! - [`precheck_node`] and [`precheck_destination`], on the caller's own view of the nodes, before
//!   any request: the root, the test folder itself, its siblings are refused at once;
//! - [`check_ancestry`], on the chain of `ParentLinkID`s re-read from the server up to the root,
//!   before the write request: a node is inside the test folder because the server says its
//!   ancestors lead there, never because of a name.

use crate::ids::LinkId;

/// Name of the test folder, at the root of "My files". Used only to find it the first time and
/// to create it ([`crate::drive::create_test_folder`]); the guard itself knows it by ID.
pub const TEST_FOLDER_NAME: &str = "proton-drive-linux-tests";

/// Where a `DriveClient` may write and download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandbox {
    /// Everywhere in "My files" (normal use).
    Unrestricted,
    /// Only strictly inside this folder, which must be an active folder directly under the
    /// root of "My files" (the real-account tests).
    TestFolder(LinkId),
}

/// How a target must relate to the test folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// A node that is written to, trashed, restored or downloaded: strictly below the test
    /// folder (the folder itself is never renamed, moved or trashed by pdrive).
    Below,
    /// A folder that receives a node (creation, move): the test folder itself or below.
    BelowOrSelf,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrecheckNodeRefusal {
    #[error(
        "node {0} is not inside the test folder `{TEST_FOLDER_NAME}`; refused before sending \
         anything"
    )]
    Outside(LinkId),
    #[error("the root of \"My files\" is outside the test folder; refused before sending anything")]
    Root,
    #[error(
        "the test folder `{TEST_FOLDER_NAME}` itself is never renamed, moved, trashed or \
         restored by pdrive"
    )]
    TestFolderItself,
    #[error(
        "the sandbox's folder {0} is not an active folder directly under the root of \"My \
         files\"; nothing is written"
    )]
    TestFolderMisplaced(LinkId),
}

/// The caller's view of a node to write: its ID and the parent it was listed under.
pub(crate) fn precheck_node(
    sandbox: &Sandbox,
    root: &LinkId,
    node: &LinkId,
    parent: Option<&LinkId>,
) -> Result<(), PrecheckNodeRefusal> {
    let Sandbox::TestFolder(test_folder) = sandbox else {
        return Ok(());
    };
    if test_folder == root {
        return Err(PrecheckNodeRefusal::TestFolderMisplaced(
            test_folder.clone(),
        ));
    }
    if node == root || parent.is_none() {
        return Err(PrecheckNodeRefusal::Root);
    }
    if node == test_folder {
        return Err(PrecheckNodeRefusal::TestFolderItself);
    }
    // A child of the root that is not the test folder is one of its siblings: outside.
    if parent == Some(root) {
        return Err(PrecheckNodeRefusal::Outside(node.clone()));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrecheckDestinationRefusal {
    #[error("the root of \"My files\" is outside the test folder; refused before sending anything")]
    Root,
    #[error(
        "the sandbox's folder {0} is not an active folder directly under the root of \"My \
         files\"; nothing is written"
    )]
    TestFolderMisplaced(LinkId),
}

/// The caller's view of a folder that receives a node.
pub(crate) fn precheck_destination(
    sandbox: &Sandbox,
    root: &LinkId,
    folder: &LinkId,
) -> Result<(), PrecheckDestinationRefusal> {
    let Sandbox::TestFolder(test_folder) = sandbox else {
        return Ok(());
    };
    if test_folder == root {
        return Err(PrecheckDestinationRefusal::TestFolderMisplaced(
            test_folder.clone(),
        ));
    }
    if folder == root {
        return Err(PrecheckDestinationRefusal::Root);
    }
    Ok(())
}

/// One node of an ancestry, as the server just described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ancestor {
    pub(crate) link_id: LinkId,
    pub(crate) parent: Option<LinkId>,
    pub(crate) is_active_folder: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AncestryRefusal {
    #[error(
        "node {0} is not inside the test folder `{TEST_FOLDER_NAME}`; refused before sending \
         anything"
    )]
    Outside(LinkId),
    #[error("the root of \"My files\" is outside the test folder; refused before sending anything")]
    Root,
    #[error(
        "the test folder `{TEST_FOLDER_NAME}` itself is never renamed, moved, trashed or \
         restored by pdrive"
    )]
    TestFolderItself,
    #[error(
        "the sandbox's folder {0} is not an active folder directly under the root of \"My \
         files\"; nothing is written"
    )]
    TestFolderMisplaced(LinkId),
    #[error(
        "the ancestors of node {0} could not be followed up to the root of \"My files\" (missing, \
         looping or too deep); nothing is written"
    )]
    AncestryUnknown(LinkId),
}

/// `chain` is the target followed by its ancestors, as re-read from the server, ending with a
/// node without parent (or cut short: then the ancestry is unknown and nothing is allowed).
pub(crate) fn check_ancestry(
    sandbox: &Sandbox,
    root: &LinkId,
    chain: &[Ancestor],
    reach: Reach,
) -> Result<(), AncestryRefusal> {
    let Sandbox::TestFolder(test_folder) = sandbox else {
        return Ok(());
    };
    let Some(target) = chain.first() else {
        return Err(AncestryRefusal::AncestryUnknown(test_folder.clone()));
    };
    if test_folder == root {
        return Err(AncestryRefusal::TestFolderMisplaced(test_folder.clone()));
    }
    // Each link must name the next one as its parent, and the last one must have none.
    let linked = chain.windows(2).all(
        |pair| matches!(pair, [child, parent] if child.parent.as_ref() == Some(&parent.link_id)),
    );
    let ends_at_a_root = chain.last().is_some_and(|last| last.parent.is_none());
    if !linked || !ends_at_a_root {
        return Err(AncestryRefusal::AncestryUnknown(target.link_id.clone()));
    }
    let Some(position) = chain
        .iter()
        .position(|ancestor| &ancestor.link_id == test_folder)
    else {
        return Err(if &target.link_id == root {
            AncestryRefusal::Root
        } else {
            AncestryRefusal::Outside(target.link_id.clone())
        });
    };
    if position == 0 && reach == Reach::Below {
        return Err(AncestryRefusal::TestFolderItself);
    }
    // The test folder must be an active folder whose parent is the root of "My files", and
    // the root must be where the chain ends: a folder of the same ID elsewhere (another share
    // root, a device) would not be the sandbox.
    let folder_is_well_placed = match chain.get(position..) {
        Some([folder, last]) => {
            folder.is_active_folder && &last.link_id == root && last.parent.is_none()
        }
        _ => false,
    };
    if folder_is_well_placed {
        Ok(())
    } else {
        Err(AncestryRefusal::TestFolderMisplaced(test_folder.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> LinkId {
        LinkId::new(text.to_owned()).unwrap()
    }

    fn sandbox() -> Sandbox {
        Sandbox::TestFolder(id("tests"))
    }

    fn folder(link: &str, parent: Option<&str>) -> Ancestor {
        Ancestor {
            link_id: id(link),
            parent: parent.map(id),
            is_active_folder: true,
        }
    }

    /// `a` → `run` → `tests` → `root`.
    fn inside() -> Vec<Ancestor> {
        vec![
            folder("a", Some("run")),
            folder("run", Some("tests")),
            folder("tests", Some("root")),
            folder("root", None),
        ]
    }

    #[test]
    fn unrestricted_allows_everything() {
        let root = id("root");
        assert_eq!(
            precheck_node(&Sandbox::Unrestricted, &root, &root, None),
            Ok(())
        );
        assert_eq!(
            precheck_destination(&Sandbox::Unrestricted, &root, &root),
            Ok(())
        );
        assert_eq!(
            check_ancestry(&Sandbox::Unrestricted, &root, &[], Reach::Below),
            Ok(())
        );
    }

    #[test]
    fn prechecks_refuse_the_root_the_test_folder_and_its_siblings() {
        let root = id("root");
        let sandbox = sandbox();
        assert_eq!(
            precheck_node(&sandbox, &root, &root, None),
            Err(PrecheckNodeRefusal::Root)
        );
        assert_eq!(
            precheck_node(&sandbox, &root, &id("tests"), Some(&root)),
            Err(PrecheckNodeRefusal::TestFolderItself)
        );
        assert_eq!(
            precheck_node(&sandbox, &root, &id("secret"), Some(&root)),
            Err(PrecheckNodeRefusal::Outside(id("secret")))
        );
        assert_eq!(
            precheck_node(&sandbox, &root, &id("a"), Some(&id("run"))),
            Ok(())
        );
        assert_eq!(
            precheck_destination(&sandbox, &root, &root),
            Err(PrecheckDestinationRefusal::Root)
        );
        assert_eq!(precheck_destination(&sandbox, &root, &id("tests")), Ok(()));
        // The root can never be made the sandbox.
        let everything = Sandbox::TestFolder(root.clone());
        assert!(precheck_node(&everything, &root, &id("a"), Some(&id("run"))).is_err());
        assert!(precheck_destination(&everything, &root, &id("run")).is_err());
        assert!(check_ancestry(&everything, &root, &inside(), Reach::Below).is_err());
    }

    #[test]
    fn a_node_below_the_test_folder_is_inside() {
        let root = id("root");
        assert_eq!(
            check_ancestry(&sandbox(), &root, &inside(), Reach::Below),
            Ok(())
        );
        assert_eq!(
            check_ancestry(&sandbox(), &root, &inside()[2..], Reach::BelowOrSelf),
            Ok(())
        );
        assert_eq!(
            check_ancestry(&sandbox(), &root, &inside()[2..], Reach::Below),
            Err(AncestryRefusal::TestFolderItself)
        );
    }

    #[test]
    fn a_node_whose_ancestors_do_not_reach_the_test_folder_is_outside() {
        let root = id("root");
        let elsewhere = vec![
            folder("a", Some("Documents")),
            folder("Documents", Some("root")),
            folder("root", None),
        ];
        assert_eq!(
            check_ancestry(&sandbox(), &root, &elsewhere, Reach::Below),
            Err(AncestryRefusal::Outside(id("a")))
        );
        assert_eq!(
            check_ancestry(&sandbox(), &root, &elsewhere[2..], Reach::BelowOrSelf),
            Err(AncestryRefusal::Root)
        );
    }

    #[test]
    fn a_broken_or_unfinished_chain_allows_nothing() {
        let root = id("root");
        let mut cut = inside();
        cut.pop();
        assert_eq!(
            check_ancestry(&sandbox(), &root, &cut, Reach::Below),
            Err(AncestryRefusal::AncestryUnknown(id("a")))
        );
        let mut unlinked = inside();
        unlinked.remove(1);
        assert_eq!(
            check_ancestry(&sandbox(), &root, &unlinked, Reach::Below),
            Err(AncestryRefusal::AncestryUnknown(id("a")))
        );
        assert!(check_ancestry(&sandbox(), &root, &[], Reach::Below).is_err());
    }

    #[test]
    fn the_test_folder_must_be_active_and_right_under_the_root_of_my_files() {
        let root = id("root");
        let mut trashed = inside();
        trashed[2].is_active_folder = false;
        assert_eq!(
            check_ancestry(&sandbox(), &root, &trashed, Reach::Below),
            Err(AncestryRefusal::TestFolderMisplaced(id("tests")))
        );
        let deeper = vec![
            folder("a", Some("tests")),
            folder("tests", Some("Documents")),
            folder("Documents", Some("root")),
            folder("root", None),
        ];
        assert_eq!(
            check_ancestry(&sandbox(), &root, &deeper, Reach::Below),
            Err(AncestryRefusal::TestFolderMisplaced(id("tests")))
        );
        // Under another root without parent (a device, another share): not "My files".
        let other_root = vec![
            folder("a", Some("tests")),
            folder("tests", Some("device-root")),
            folder("device-root", None),
        ];
        assert_eq!(
            check_ancestry(&sandbox(), &root, &other_root, Reach::Below),
            Err(AncestryRefusal::TestFolderMisplaced(id("tests")))
        );
    }
}
