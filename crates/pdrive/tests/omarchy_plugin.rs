//! The Omarchy bar's widget (`packaging/omarchy-plugin/`, ticket 023a): its manifest, its
//! catalogues, its texts, and the widget itself, loaded off screen by Quickshell and driven
//! through a fake pdrive.
//!
//! The last two tests need Quickshell (`qs`) and the Omarchy shell tree
//! (`/usr/share/omarchy/shell`), both part of Omarchy: they are ignored by default, and
//! `./gate.sh` runs them where Omarchy is installed. The widget's test never touches the
//! screen or the session: `QT_QPA_PLATFORM=offscreen`, an environment of its own (no
//! `WAYLAND_DISPLAY`, a home, runtime and state folders in a temporary folder), and fakes of
//! pdrive and xdg-open that only write their arguments down.

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use pdrive::ipc::{ProblemView, StatusState, StatusView};
use serde_json::Value;

const ID: &str = "louis-saglio.pdrive";
const SHELL_TREE: &str = "/usr/share/omarchy/shell";

fn packaging() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/omarchy-plugin")
}

fn plugin() -> PathBuf {
    packaging().join(ID)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Every file under `folder`, relative to it, sorted; a link fails the test (the plugin is
/// installed by linking its folder: a link inside could point anywhere).
fn files(folder: &Path) -> Vec<String> {
    fn walk(root: &Path, folder: &Path, into: &mut Vec<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            assert!(
                !kind.is_symlink(),
                "a link in the plugin: {:?}",
                entry.path()
            );
            if kind.is_dir() {
                walk(root, &entry.path(), into);
            } else {
                into.push(
                    entry
                        .path()
                        .strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, folder, &mut found);
    found.sort();
    found
}

/// The quoted strings of `source` that start with `prefix` and go on with letters only.
fn literals(source: &str, prefix: &str) -> BTreeSet<String> {
    let quoted = format!("\"{prefix}");
    source
        .match_indices(&quoted)
        .filter_map(|(at, _)| {
            let rest = &source[at + 1..];
            let end = rest.find('"')?;
            let key = &rest[..end];
            key[prefix.len()..]
                .chars()
                .all(|c| c.is_ascii_alphabetic())
                .then(|| key.to_owned())
        })
        .filter(|key| key.len() > prefix.len())
        .collect()
}

#[test]
fn the_manifest_reads_and_points_at_the_widget() {
    let manifest = json(&plugin().join("manifest.json"));
    assert_eq!(manifest["schemaVersion"], 1);
    assert_eq!(manifest["id"], ID);
    let version = manifest["version"].as_str().unwrap();
    assert!(
        version.split('.').count() == 3
            && version
                .split('.')
                .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())),
        "{version}"
    );
    assert_eq!(manifest["kinds"], serde_json::json!(["bar-widget"]));
    let entry = manifest["entryPoints"]["barWidget"].as_str().unwrap();
    assert!(plugin().join(entry).is_file(), "{entry}");
    let widget = &manifest["barWidget"];
    assert_eq!(widget["allowMultiple"], false);
    assert_eq!(widget["defaultSection"], "right");
    // The one setting: the program, `pdrive` from PATH by default, as Panel.qml reads it.
    assert_eq!(
        widget["defaults"],
        serde_json::json!({ "binary": "pdrive" })
    );
    let schema = widget["schema"].as_array().unwrap();
    assert_eq!(schema.len(), 1);
    assert_eq!(schema[0]["key"], "binary");
    assert_eq!(schema[0]["type"], "string");
    assert_eq!(schema[0]["defaultValue"], "pdrive");
    assert!(read(&plugin().join(entry)).contains("setting(\"binary\", \"pdrive\")"));
    // Nothing else is installed with it.
    assert_eq!(
        files(&plugin()),
        [
            "Model.js",
            "Panel.qml",
            "i18n/en.json",
            "i18n/fr.json",
            "manifest.json"
        ]
    );
}

#[test]
fn every_string_the_widget_uses_is_in_english_and_in_french() {
    let panel = read(&plugin().join("Panel.qml"));
    let model = read(&plugin().join("Model.js"));
    let english = json(&plugin().join("i18n/en.json"));
    let french = json(&plugin().join("i18n/fr.json"));
    let english = english.as_object().unwrap();
    let french = french.as_object().unwrap();

    // Plural or not, as the code asks for them: `strings.tn` and the headlines that count
    // (`count:` other than -1 in Model.js) are plural.
    let mut used: BTreeMap<String, bool> = BTreeMap::new();
    for (key, plural) in literals(&panel, "panel.")
        .into_iter()
        .map(|key| {
            let plural = panel.contains(&format!("strings.tn(\"{key}\""));
            (key, plural)
        })
        .chain(literals(&model, "status.").into_iter().map(|key| {
            let counted = model
                .lines()
                .filter(|line| line.contains(&format!("key: \"{key}\"")))
                .all(|line| !line.contains("count: -1"));
            (key, counted)
        }))
    {
        used.insert(key, plural);
    }
    // `strings.t("action." + action)`: every action Model.js offers.
    for action in literals(&model, "")
        .into_iter()
        .filter(|name| model.contains(&format!("list.push(\"{name}\")")))
    {
        used.insert(format!("action.{action}"), false);
    }
    assert!(used.len() > 20, "{used:?}");
    assert!(used.contains_key("action.openFolder"), "{used:?}");
    assert_eq!(used.get("status.syncing"), Some(&true));
    assert_eq!(used.get("status.upToDate"), Some(&false));

    let keys = |catalogue: &serde_json::Map<String, Value>| -> BTreeSet<String> {
        catalogue.keys().cloned().collect()
    };
    assert_eq!(keys(english), keys(french), "the same keys in both");
    assert_eq!(
        keys(english),
        used.keys().cloned().collect::<BTreeSet<_>>(),
        "every key used, and only those"
    );
    let placeholders = |text: &str| text.matches("%1").count();
    for (key, plural) in &used {
        for (language, catalogue) in [("en", english), ("fr", french)] {
            let value = &catalogue[key];
            let forms: Vec<&str> = if *plural {
                let forms = value.as_object().unwrap_or_else(|| {
                    panic!("{language} {key}: plural forms expected, got {value}")
                });
                assert!(
                    forms.contains_key("one") && forms.contains_key("other"),
                    "{language} {key}"
                );
                forms.values().map(|form| form.as_str().unwrap()).collect()
            } else {
                vec![
                    value
                        .as_str()
                        .unwrap_or_else(|| panic!("{language} {key}: a string expected")),
                ]
            };
            for form in forms {
                assert!(!form.trim().is_empty(), "{language} {key}");
                // A count, and the program's path when it is missing, go in as `%1`; the other
                // strings are whole.
                let wanted = usize::from(*plural || key == "status.missing");
                assert_eq!(placeholders(form), wanted, "{language} {key}: {form}");
            }
        }
    }
}

/// The QML block that starts at `at` (`Name {`), up to its closing brace.
fn block_at(source: &str, at: usize) -> &str {
    let mut depth = 0_usize;
    for (offset, character) in source[at..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[at..=at + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced block at {at}")
}

/// The blocks of `Text { … }` in QML source, each with its braces.
fn text_blocks(source: &str) -> Vec<&str> {
    source
        .match_indices("Text {")
        .filter(|(at, _)| {
            source[..*at]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
        })
        .map(|(at, _)| block_at(source, at))
        .collect()
}

#[test]
fn every_text_of_the_widget_is_plain_text_and_no_command_goes_through_a_shell() {
    let panel = read(&plugin().join("Panel.qml"));
    let blocks = text_blocks(&panel);
    assert!(blocks.len() >= 9, "{}", blocks.len());
    for block in blocks {
        assert!(
            block.contains("textFormat: Text.PlainText"),
            "a Text without Text.PlainText:\n{block}"
        );
    }
    for source in [panel.as_str(), &read(&plugin().join("Model.js"))] {
        for forbidden in [
            "RichText",
            "StyledText",
            "MarkdownText",
            "bar.run(",
            "\"sh\"",
            "\"bash\"",
            "\"-c\"",
            "Qt.openUrlExternally",
        ] {
            assert!(!source.contains(forbidden), "{forbidden}");
        }
    }
    // The only commands: the one followed, and an action's argument list from Model.js.
    assert_eq!(panel.matches("execDetached(").count(), 1);
    assert!(panel.contains("Quickshell.execDetached(argv)"));
    assert!(panel.contains("var argv = Model.command(binary, action, status)"));
}

#[test]
fn the_widget_knows_every_state_of_the_daemon() {
    let model = read(&plugin().join("Model.js"));
    let start = model.find("var STATES = [").unwrap();
    let end = start + model[start..].find(']').unwrap();
    let listed: Vec<String> = model[start..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    let states: Vec<String> = StatusState::ALL
        .into_iter()
        .map(|state| {
            serde_json::to_value(state)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(listed, states);
}

/// The properties and functions a QML file declares at any depth: `(kind, name)`, kind being
/// `property` (with its qualifiers) or `function`.
fn members(source: &str) -> BTreeSet<(String, String)> {
    source
        .lines()
        .map(str::trim)
        .filter_map(|line| {
            if let Some(rest) = line.strip_prefix("function ") {
                let name = rest.split('(').next()?;
                return Some(("function".to_owned(), name.to_owned()));
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            let at = words.iter().position(|word| *word == "property")?;
            let qualifiers = words[..at].join(" ");
            let name = words.get(at + 2)?.trim_end_matches(':');
            Some((
                format!("{qualifiers} property").trim().to_owned(),
                name.to_owned(),
            ))
        })
        .collect()
}

#[test]
#[ignore = "needs Omarchy (Quickshell and /usr/share/omarchy/shell): run by ./gate.sh where it is installed"]
fn the_panel_double_keeps_the_real_panels_contract() {
    let double = read(&packaging().join("tests/KeyboardPanel.qml"));
    let real = read(&Path::new(SHELL_TREE).join("Ui/KeyboardPanel.qml"));
    let real_members = members(&real);
    let double_members = members(&double);
    assert!(double_members.len() >= 15, "{double_members:?}");
    for member in &double_members {
        assert!(
            real_members.contains(member),
            "the double has {member:?}, the real KeyboardPanel does not: {real_members:?}"
        );
    }
    // And everything Panel.qml gives the panel or reads from it is in the double.
    let panel = read(&plugin().join("Panel.qml"));
    let block = block_at(&panel, panel.find("KeyboardPanel {").unwrap());
    let names: BTreeSet<&str> = double_members
        .iter()
        .map(|(_, name)| name.as_str())
        .collect();
    // The bindings directly inside `KeyboardPanel { … }`, not those of its content.
    let mut depth = 0_usize;
    let mut set = Vec::new();
    for line in block.lines().map(str::trim) {
        if depth == 1
            && let Some((name, _)) = line.split_once(':')
            && !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric())
            && name != "id"
        {
            set.push(name);
        }
        depth += line.matches('{').count();
        depth -= line.matches('}').count();
    }
    assert!(set.len() >= 8, "{set:?}");
    for name in set {
        assert!(
            names.contains(name),
            "Panel.qml sets {name}, not in the double"
        );
    }
    for used in [
        "loadedContent",
        "loadedContentHeight",
        "fittedContentWidth",
        "fittedContentHeight",
    ] {
        assert!(panel.contains(&format!("panel.{used}")), "{used}");
        assert!(names.contains(used), "{used}");
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn script(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// An environment of its own: nothing of the user's session (display, D-Bus, Hyprland).
fn isolated(command: &mut Command, home: &Path, bin: &Path) {
    command
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/local/bin:/usr/bin:/bin", bin.display()),
        )
        .env("HOME", home.join("home"))
        .env("XDG_RUNTIME_DIR", home.join("runtime"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("LANG", "C.UTF-8")
        .env("QT_QPA_PLATFORM", "offscreen");
}

/// The first line the real `pdrive status --json --follow` prints with no daemon.
fn real_first_line(home: &Path, bin: &Path) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pdrive"));
    command.args(["status", "--json", "--follow"]);
    isolated(&mut command, home, bin);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    line.trim_end().to_owned()
}

#[test]
#[ignore = "needs Omarchy (Quickshell and /usr/share/omarchy/shell): run by ./gate.sh where it is installed"]
fn the_widget_loads_off_screen_and_follows_pdrive() {
    let shell = Path::new(SHELL_TREE);
    assert!(
        shell.join("Commons").is_dir() && shell.join("Ui").is_dir(),
        "this test needs the Omarchy shell tree at {SHELL_TREE} (Omarchy installs it)"
    );
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    for folder in ["home", "runtime", "config", "state", "cache", "data", "bin"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::set_permissions(home.join("runtime"), fs::Permissions::from_mode(0o700)).unwrap();
    let bin = home.join("bin");

    // The shell tree as the installed plugin sees it: Commons and Ui beside it.
    let config = home.join("config/shell");
    copy_tree(&shell.join("Commons"), &config.join("Commons"));
    copy_tree(&shell.join("Ui"), &config.join("Ui"));
    // Off screen, a layer-shell window cannot exist: the panel is its windowless double (see
    // `the_panel_double_keeps_the_real_panels_contract`).
    fs::copy(
        packaging().join("tests/KeyboardPanel.qml"),
        config.join("Ui/KeyboardPanel.qml"),
    )
    .unwrap();
    copy_tree(&plugin(), &config.join("plugin"));
    for file in ["harness.qml", "model-checks.js"] {
        fs::copy(packaging().join("tests").join(file), config.join(file)).unwrap();
    }

    // What the fake pdrive prints: the real pdrive's first line, lines to reject, then statuses
    // as the daemon serializes them, with names and a folder chosen to hurt if ever read as
    // markup or as shell.
    let hostile_name = "R&D/<b>plan</b> & <i>notes</i>.txt";
    let hostile_root = format!("{}/Proton Drive $(touch pwned); rm -rf ~", home.display());
    let line = |view: &StatusView| serde_json::to_string(view).unwrap();
    let up_to_date = StatusView {
        state: StatusState::UpToDate,
        text: "Up to date".to_owned(),
        local_root: Some(hostile_root.clone()),
        ..StatusView::not_running()
    };
    let attention = StatusView {
        state: StatusState::Attention,
        text: "Needs attention: <b>signed out</b> & R&D".to_owned(),
        reason: Some("<b>signed out</b> & R&D".to_owned()),
        ..up_to_date.clone()
    };
    let syncing = StatusView {
        state: StatusState::Syncing,
        text: "Syncing 12 files".to_owned(),
        syncing: 12,
        problems: (0..12)
            .map(|index| ProblemView {
                path: Some(format!("R&D <b>{index}</b>.txt")),
                problem: format!("R&D <b>{index}</b>.txt: unsyncable (why)"),
            })
            .collect(),
        in_progress: std::iter::once(hostile_name.to_owned())
            .chain((1..10).map(|index| format!("R&D/<b>file {index}</b>.txt")))
            .collect(),
        ..up_to_date.clone()
    };
    let real = real_first_line(home, &bin);
    let lines = [
        real.clone(),
        "not json <b>bold</b>".to_owned(),
        line(&up_to_date).replace("up_to_date", "bogus"),
        line(&up_to_date),
        line(&attention),
        line(&syncing),
    ];
    fs::write(home.join("lines"), lines.join("\n") + "\n").unwrap();

    let log = home.join("log");
    fs::write(&log, "").unwrap();
    // Its first run ends a second after its statuses; the next ones stay.
    script(
        &bin.join("pdrive"),
        "#!/bin/sh\n\
         printf 'pdrive %s\\n' \"$*\" >> \"$PDRIVE_TEST_LOG\"\n\
         if [ \"$*\" = 'status --json --follow' ]; then\n\
         \x20 cat \"$PDRIVE_TEST_LINES\"\n\
         \x20 runs=$(grep -c -x 'pdrive status --json --follow' \"$PDRIVE_TEST_LOG\")\n\
         \x20 if [ \"$runs\" -eq 1 ]; then sleep 1; exit 0; fi\n\
         \x20 exec sleep 30 2>/dev/null\n\
         fi\n",
    );
    script(
        &bin.join("xdg-open"),
        "#!/bin/sh\n\
         if [ \"$#\" -ne 1 ]; then\n\
         \x20 printf 'xdg-open with %s arguments\\n' \"$#\" >> \"$PDRIVE_TEST_LOG\"; exit 1\n\
         fi\n\
         printf 'xdg-open %s\\n' \"$1\" >> \"$PDRIVE_TEST_LOG\"\n",
    );

    let output = home.join("qs.out");
    let mut command = Command::new("qs");
    command.arg("-p").arg(config.join("harness.qml"));
    isolated(&mut command, home, &bin);
    command
        .env("PDRIVE_TEST_FAKE", bin.join("pdrive"))
        .env("PDRIVE_TEST_MISSING", home.join("nowhere/pdrive"))
        .env("PDRIVE_TEST_LOG", &log)
        .env("PDRIVE_TEST_LINES", home.join("lines"))
        .env("PDRIVE_TEST_REAL_LINE", &real)
        .env("PDRIVE_TEST_HOSTILE_NAME", hostile_name)
        .env("PDRIVE_TEST_HOSTILE_ROOT", &hostile_root);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(fs::File::create(&output).unwrap())
        .stderr(fs::File::create(home.join("qs.err")).unwrap())
        .spawn()
        .unwrap_or_else(|error| {
            panic!("this test needs Quickshell's `qs` (Omarchy installs it): {error}")
        });
    let started = Instant::now();
    let finished = loop {
        if child.try_wait().unwrap().is_some() {
            break true;
        }
        if started.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let shown = read(&output) + &read(&home.join("qs.err"));
    let harness: Vec<&str> = shown
        .lines()
        .filter(|line| line.contains("HARNESS-"))
        .collect();
    assert!(finished, "Quickshell did not finish:\n{shown}");
    assert!(
        harness.iter().any(|line| line.ends_with("HARNESS-DONE ok")),
        "{}\n\n{shown}",
        harness.join("\n")
    );
    assert!(
        !harness.iter().any(|line| line.contains("HARNESS-FAIL")),
        "{shown}"
    );
    // Loaded without a QML error or warning (Quickshell logs them as WARN or ERROR), but the two
    // this test causes: no Hyprland to talk to, and the missing pdrive of its first phase.
    let missing = format!(
        "Command: QList(\"{}\"",
        home.join("nowhere/pdrive").display()
    );
    let complaints: Vec<&str> = shown
        .lines()
        .filter(|line| line.contains("WARN") || line.contains("ERROR"))
        .filter(|line| !line.contains("$HYPRLAND_INSTANCE_SIGNATURE is unset"))
        .filter(|line| !(line.contains("Process failed to start") && line.contains(&missing)))
        .collect();
    assert!(complaints.is_empty(), "{}", complaints.join("\n"));
    // Nothing was ever run through a shell.
    assert!(!home.join("pwned").exists());
    assert!(!Path::new("pwned").exists());
}
