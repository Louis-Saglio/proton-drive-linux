//! Helpers shared by the binary's end-to-end tests: a **private** gnome-keyring (its own D-Bus
//! daemon, a configuration with no service to activate, its own keyring files in a temporary
//! home), so that `pdrive login` is tested without ever reaching the developer's keyring.

// Makes these helpers test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]
#![allow(dead_code, reason = "each test file uses its own subset")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A D-Bus session bus and a gnome-keyring of the test's own, in a temporary folder.
pub struct PrivateKeyring {
    root: tempfile::TempDir,
    pub address: String,
    bus: Child,
    keyring: Child,
}

impl PrivateKeyring {
    pub fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["home", "data", "config", "cache", "run"] {
            std::fs::create_dir(root.path().join(folder)).unwrap();
        }
        std::fs::set_permissions(
            root.path().join("run"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let socket = root.path().join("bus");
        let address = format!("unix:path={}", socket.display());
        // No <servicedir>: nothing can be activated on this bus, least of all the developer's
        // own keyring daemon.
        let config = format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
             \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n"
        );
        let config_path = root.path().join("bus.conf");
        std::fs::write(&config_path, config).unwrap();
        let bus = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config_path.display()))
            .args(["--nofork", "--nopidfile"])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon is needed by this test (package dbus)");
        wait_for(|| socket.exists(), "the private bus");
        let mut keyring = Command::new("gnome-keyring-daemon")
            .args(["--foreground", "--components=secrets", "--unlock"])
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("HOME", root.path().join("home"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .env("XDG_RUNTIME_DIR", root.path().join("run"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("gnome-keyring-daemon is needed by this test (package gnome-keyring)");
        // `--unlock` reads the login keyring's password until the end of input, and creates
        // the keyring with it.
        {
            let mut stdin = keyring.stdin.take().unwrap();
            stdin.write_all(b"private-test-keyring").unwrap();
        }
        let started = Self {
            root,
            address,
            bus,
            keyring,
        };
        wait_for(|| started.has_default_collection(), "the private keyring");
        started
    }

    pub fn busctl(&self, args: &[&str]) -> Output {
        Command::new("busctl")
            .arg(format!("--address={}", self.address))
            .args(args)
            .env_clear()
            .output()
            .unwrap()
    }

    pub fn has_default_collection(&self) -> bool {
        let output = self.busctl(&[
            "call",
            "org.freedesktop.secrets",
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "ReadAlias",
            "s",
            "default",
        ]);
        output.status.success() && text(&output.stdout).contains("/collection/")
    }

    /// The paths of the items pdrive made (`application = pdrive`), unlocked ones.
    pub fn pdrive_items(&self) -> Vec<String> {
        let output = self.busctl(&[
            "call",
            "org.freedesktop.secrets",
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "SearchItems",
            "a{ss}",
            "1",
            "application",
            "pdrive",
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
            .split('"')
            .filter(|part| part.starts_with("/org/freedesktop/secrets/collection/"))
            .map(str::to_owned)
            .collect()
    }

    /// The secret of the one pdrive item, as `secret-tool` reads it.
    pub fn pdrive_secret(&self) -> serde_json::Value {
        let output = Command::new("secret-tool")
            .args(["lookup", "application", "pdrive"])
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    pub fn files(&self) -> &Path {
        self.root.path()
    }
}

impl Drop for PrivateKeyring {
    fn drop(&mut self) {
        for child in [&mut self.keyring, &mut self.bus] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn wait_for(mut ready: impl FnMut() -> bool, what: &str) {
    let started = Instant::now();
    while !ready() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{what} did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found
}
